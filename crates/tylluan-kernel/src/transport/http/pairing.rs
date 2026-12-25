//! Emparejamiento del panel por codigo de un solo uso (U-TOKEN-EMPAREJAMIENTO, clase A).
//!
//! Problema: con `dev_mode = false` el panel necesita el token maestro, y
//! pegarlo a mano obliga a abrir `.tylluan-token` (un secreto) cada vez que
//! se pierde la sesion. Solucion: el kernel genera un CODIGO corto y efimero
//! que solo se imprime en su consola visible; canjearlo por la cookie de
//! operador equivale a haber pegado el token, sin que el token pase por el
//! navegador ni por el portapapeles.
//!
//! Garantias (cada una tiene su prueba y su mutacion):
//! - 8 caracteres de un alfabeto de 32 sin ambiguos (sin 0/O/1/I): 40 bits.
//! - Solo se guarda su hash SHA-256 en memoria; el texto claro solo existe en
//!   el `println!` de la consola local. NUNCA pasa por `tracing` ni se escribe
//!   a disco (el test `el_codigo_no_aparece_en_ninguna_macro_de_log` lo vigila).
//! - Caduca a los 5 minutos y se consume al primer canje acertado: comprobar,
//!   consumir y decidir ocurren bajo el MISMO candado (dos canjes simultaneos
//!   del mismo codigo no pueden ganar los dos).
//! - 5 fallos invalidan el codigo; el candidato nuevo sale tras un enfriamiento
//!   de segundos, y el codigo nuevo solo sale por la consola.
//! - Solo existe si el kernel esta cerrado de verdad: `dev_mode = false`,
//!   token maestro presente y `[security.panel_session] enabled = true`.
//!
//! La sesion que se emite es la MISMA que la del login con token maestro
//! (`panel_session::start_operator_session`): cookie HttpOnly, CSRF, TTL.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use tower_sessions::Session;

use crate::security::guard::ExecutionGuard;
use crate::transport::http::{HttpState, panel_session};

/// Longitud del codigo (8 caracteres de un alfabeto de 32 = 40 bits).
pub const CODE_LEN: usize = 8;
/// Vida del codigo desde que se imprime.
pub const CODE_TTL: Duration = Duration::from_secs(300);
/// Fallos admitidos antes de invalidarlo.
pub const MAX_FAILURES: u8 = 5;
/// Tras invalidarlo por fuerza bruta sale otro casi al momento (lo que tarda en
/// girar la tarea de renovacion). Un enfriamiento largo no frena mas la fuerza
/// bruta (la cota la pone el rate limit por IP) y deja a cualquiera que alcance
/// el puerto bloquear el emparejamiento del operador legitimo (decision del TL
/// tras la comparativa con la revision de deep2, 20-dic).
pub const LOCK_COOLDOWN: Duration = Duration::from_secs(5);
/// Sin I, O, 0 ni 1: el operador lo lee de la consola y lo teclea.
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// En que punto de su vida esta el codigo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// No hay emparejamiento (modo dev, sin token o panel_session apagado).
    Inactive,
    /// Hay un codigo vigente esperando.
    Pending,
    /// Se canjeo con exito (un solo uso).
    Used,
    /// Caduco sin canjearse.
    Expired,
    /// Se invalido por demasiados fallos.
    Locked,
}

/// Resultado de un intento de canje.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redeem {
    /// Codigo correcto: consumido, hay que emitir la sesion.
    Accepted,
    /// Incorrecto, usado, caducado o inexistente: respuesta generica.
    Invalid,
    /// Invalidado por fuerza bruta: 429.
    Locked,
}

struct Slot {
    /// SHA-256 del codigo normalizado, en hex. El claro no se guarda.
    digest: String,
    deadline: Instant,
    failures: u8,
}

#[derive(Default)]
struct Inner {
    armed: bool,
    slot: Option<Slot>,
    /// Por que no hay `slot` y cuando paso.
    ended: Option<(Phase, Instant)>,
}

/// Estado del emparejamiento; vive dentro de `HttpState`. `Default` = inactivo.
#[derive(Default)]
pub struct PairingState {
    inner: Mutex<Inner>,
}

/// Quita separadores y pasa a mayusculas: «abcd-efgh» == «ABCDEFGH».
pub fn normalize(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn digest_of(code: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(normalize(code).as_bytes());
    format!("{:x}", hasher.finalize())
}

fn generate_code() -> String {
    // 32 simbolos: `& 31` es uniforme (sin sesgo de modulo).
    (0..CODE_LEN)
        .map(|_| ALPHABET[(rand::random::<u8>() & 31) as usize] as char)
        .collect()
}

impl PairingState {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Un panic de otro hilo no debe dejar el panel sin forma de entrar.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn issue(inner: &mut Inner, now: Instant) -> String {
        let code = generate_code();
        inner.slot = Some(Slot {
            digest: digest_of(&code),
            deadline: now + CODE_TTL,
            failures: 0,
        });
        inner.ended = None;
        code
    }

    /// Activa el emparejamiento y devuelve el primer codigo (para imprimirlo).
    pub fn arm(&self, now: Instant) -> String {
        let mut inner = self.lock();
        inner.armed = true;
        Self::issue(&mut inner, now)
    }

    /// Intenta canjear. Comprobar + consumir + contar fallos es un solo paso
    /// bajo el candado: no hay ventana entre «es correcto» y «ya esta usado».
    pub fn redeem(&self, raw: &str, now: Instant) -> Redeem {
        let mut inner = self.lock();
        if !inner.armed {
            return Redeem::Invalid;
        }
        let Some(mut slot) = inner.slot.take() else {
            return match inner.ended {
                Some((Phase::Locked, _)) => Redeem::Locked,
                _ => Redeem::Invalid,
            };
        };
        if now >= slot.deadline {
            inner.ended = Some((Phase::Expired, now));
            return Redeem::Invalid;
        }
        if ExecutionGuard::secure_compare(&digest_of(raw), &slot.digest) {
            inner.ended = Some((Phase::Used, now));
            return Redeem::Accepted;
        }
        slot.failures = slot.failures.saturating_add(1);
        if slot.failures >= MAX_FAILURES {
            inner.ended = Some((Phase::Locked, now));
            return Redeem::Locked;
        }
        inner.slot = Some(slot);
        Redeem::Invalid
    }

    /// Fase actual, sin modificar nada.
    pub fn phase(&self, now: Instant) -> Phase {
        let inner = self.lock();
        if !inner.armed {
            return Phase::Inactive;
        }
        match (&inner.slot, inner.ended) {
            (Some(slot), _) if now < slot.deadline => Phase::Pending,
            (Some(_), _) => Phase::Expired,
            (None, Some((phase, _))) => phase,
            (None, None) => Phase::Inactive,
        }
    }

    /// Segundos que le quedan al codigo vigente.
    pub fn secs_left(&self, now: Instant) -> Option<u64> {
        let inner = self.lock();
        inner
            .slot
            .as_ref()
            .filter(|s| now < s.deadline)
            .map(|s| s.deadline.duration_since(now).as_secs())
    }

    /// Codigo nuevo si toca: el vigente caduco, o pasado el enfriamiento de un
    /// bloqueo. NUNCA tras un canje acertado (un dispositivo emparejado no
    /// regala codigos nuevos por la consola sin que el operador lo pida).
    pub fn rotate_if_due(&self, now: Instant) -> Option<String> {
        let mut inner = self.lock();
        if !inner.armed {
            return None;
        }
        let due = match (&inner.slot, inner.ended) {
            (Some(slot), _) => now >= slot.deadline,
            (None, Some((Phase::Expired, _))) => true,
            (None, Some((Phase::Locked, at))) => now.duration_since(at) >= LOCK_COOLDOWN,
            _ => false,
        };
        due.then(|| Self::issue(&mut inner, now))
    }

    /// El canje acerto pero no se pudo emitir la sesion (fallo interno): el
    /// codigo se quemo sin dar nada. Se marca caducado para que rote uno nuevo.
    pub fn reopen_after_failure(&self, now: Instant) {
        let mut inner = self.lock();
        if matches!(inner.ended, Some((Phase::Used, _))) {
            inner.ended = Some((Phase::Expired, now));
        }
    }
}

/// Imprime el codigo en la consola del kernel. `println!` a proposito: es la
/// unica salida que no es un fichero de log ni pasa por `tracing`.
pub fn announce(code: &str, port: u16) {
    let grouped = format!("{}-{}", &code[..4], &code[4..]);
    println!();
    println!("  ============ EMPAREJAMIENTO DEL PANEL ============");
    println!("  Codigo:  {grouped}   (caduca en 5 min, un solo uso)");
    println!("  Abre:    http://127.0.0.1:{port}/empareja.html#empareja={code}");
    println!("  ==================================================");
    println!();
}

/// Arma el emparejamiento si el kernel esta cerrado de verdad y lanza la
/// tarea que renueva el codigo cuando caduca o termina un bloqueo.
pub async fn arm_if_applicable(
    state: &Arc<HttpState>,
    port: u16,
    cancel: tokio_util::sync::CancellationToken,
) {
    if !pairing_applicable(state).await {
        return;
    }
    announce(&state.pairing.arm(Instant::now()), port);
    let state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tick.tick() => {
                    if let Some(code) = state.pairing.rotate_if_due(Instant::now()) {
                        announce(&code, port);
                    }
                }
            }
        }
    });
}

/// `dev_mode = false`, token maestro presente y `panel_session` encendido.
async fn pairing_applicable(state: &HttpState) -> bool {
    if state.dev_mode == Some(true) {
        return false;
    }
    if !state.auth_token.as_deref().is_some_and(|t| !t.is_empty()) {
        return false;
    }
    state.config.read().await.security.panel_session.enabled
}

#[derive(serde::Deserialize)]
pub struct PairRequest {
    pub code: String,
}

/// `POST /api/v1/panel/session/pair` (publica con auth propia: el codigo del
/// cuerpo, con rate limit por IP). Mismas respuestas que `login`: 200 + cookie
/// HttpOnly + token CSRF. Fallo generico y sin detalle: no dice si el codigo
/// existio, caduco o ya se uso.
pub async fn pair_handler(
    State(state): State<Arc<HttpState>>,
    session: Session,
    Json(body): Json<PairRequest>,
) -> Response {
    let (enabled, ttl_hours, absolute_ttl_hours) = {
        let config = state.config.read().await;
        (
            config.security.panel_session.enabled,
            config.security.panel_session.ttl_hours_clamped(),
            config.security.panel_session.absolute_ttl_hours_clamped(),
        )
    };
    if !enabled {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "panel_session_disabled",
                "message": "El panel por cookie esta apagado por el operador ([security.panel_session] enabled = false en tylluan.toml)."
            })),
        )
            .into_response();
    }
    if state.dev_mode == Some(true) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "dev_mode",
                "message": "Modo desarrollo local: el panel no necesita emparejarse."
            })),
        )
            .into_response();
    }
    if !state.auth_token.as_deref().is_some_and(|t| !t.is_empty()) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "no_master_token",
                "message": "Este kernel no tiene token maestro configurado: no hay emparejamiento."
            })),
        )
            .into_response();
    }
    match state.pairing.redeem(&body.code, Instant::now()) {
        Redeem::Accepted => {
            let response = panel_session::start_operator_session(&session, ttl_hours, absolute_ttl_hours).await;
            if !response.status().is_success() {
                state.pairing.reopen_after_failure(Instant::now());
            } else {
                tracing::info!("panel session: emparejamiento aceptado");
            }
            response
        }
        Redeem::Invalid => {
            tracing::warn!("panel session: emparejamiento rechazado (codigo no valido)");
            (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({
                    "error": "invalid_code",
                    "message": "Codigo incorrecto, usado o caducado. Mira el codigo vigente en la consola del kernel."
                })),
            )
                .into_response()
        }
        Redeem::Locked => {
            tracing::warn!("panel session: emparejamiento bloqueado por demasiados intentos");
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": "too_many_attempts",
                    "message": "Demasiados intentos: el codigo se invalido. Saldra otro por la consola del kernel.",
                    "retry_after_secs": LOCK_COOLDOWN.as_secs()
                })),
            )
                .into_response()
        }
    }
}

/// `GET /api/v1/panel/session/pair/status` (publica): en que estado esta el
/// emparejamiento, para que la landing sepa que mostrar. No devuelve nada
/// del codigo.
pub async fn status_handler(State(state): State<Arc<HttpState>>) -> Response {
    let now = Instant::now();
    let (state_name, secs) = if state.dev_mode == Some(true) {
        ("dev_mode", None)
    } else if !pairing_applicable(&state).await {
        ("disabled", None)
    } else {
        match state.pairing.phase(now) {
            Phase::Pending => ("pending", state.pairing.secs_left(now)),
            Phase::Used => ("used", None),
            Phase::Expired => ("expired", None),
            Phase::Locked => ("locked", None),
            Phase::Inactive => ("disabled", None),
        }
    };
    Json(serde_json::json!({ "state": state_name, "expires_in_secs": secs })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed() -> (PairingState, String, Instant) {
        let state = PairingState::default();
        let now = Instant::now();
        let code = state.arm(now);
        (state, code, now)
    }

    fn wrong(code: &str) -> String {
        // Otro codigo valido del alfabeto, garantizado distinto.
        let mut chars: Vec<char> = code.chars().collect();
        chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
        chars.into_iter().collect()
    }

    #[test]
    fn el_codigo_tiene_8_caracteres_sin_ambiguos() {
        for _ in 0..2000 {
            let code = generate_code();
            assert_eq!(code.len(), CODE_LEN);
            assert!(
                code.bytes().all(|b| ALPHABET.contains(&b)),
                "fuera del alfabeto: {code}"
            );
            assert!(!code.contains(['0', 'O', '1', 'I']), "ambiguo: {code}");
        }
    }

    #[test]
    fn un_codigo_correcto_se_acepta_una_sola_vez() {
        let (state, code, now) = armed();
        assert_eq!(state.redeem(&code, now), Redeem::Accepted);
        assert_eq!(state.redeem(&code, now), Redeem::Invalid, "segundo uso");
        assert_eq!(state.phase(now), Phase::Used);
    }

    #[test]
    fn un_codigo_ajeno_no_da_sesion_y_no_gasta_el_bueno() {
        let (state, code, now) = armed();
        assert_eq!(state.redeem(&wrong(&code), now), Redeem::Invalid);
        assert_eq!(state.redeem("ZZZZZZZZ", now), Redeem::Invalid);
        assert_eq!(state.redeem(&code, now), Redeem::Accepted, "el bueno sigue vivo");
    }

    #[test]
    fn el_quinto_fallo_invalida_y_ni_el_bueno_entra() {
        let (state, code, now) = armed();
        for i in 1..MAX_FAILURES {
            assert_eq!(state.redeem(&wrong(&code), now), Redeem::Invalid, "fallo {i}");
        }
        assert_eq!(state.redeem(&wrong(&code), now), Redeem::Locked, "quinto fallo");
        assert_eq!(
            state.redeem(&code, now),
            Redeem::Locked,
            "tras el bloqueo ni el codigo correcto entra"
        );
        assert_eq!(state.phase(now), Phase::Locked);
    }

    #[test]
    fn un_codigo_caducado_no_da_sesion() {
        let (state, code, now) = armed();
        let tarde = now + CODE_TTL;
        assert_eq!(state.redeem(&code, tarde), Redeem::Invalid);
        assert_eq!(state.phase(tarde), Phase::Expired);
    }

    #[test]
    fn justo_antes_de_caducar_aun_vale() {
        let (state, code, now) = armed();
        assert_eq!(
            state.redeem(&code, now + CODE_TTL - Duration::from_secs(1)),
            Redeem::Accepted
        );
    }

    #[test]
    fn sin_armar_nada_entra() {
        let state = PairingState::default();
        assert_eq!(state.redeem("ABCDEFGH", Instant::now()), Redeem::Invalid);
        assert_eq!(state.phase(Instant::now()), Phase::Inactive);
    }

    #[test]
    fn tolera_minusculas_y_separadores_al_teclear() {
        let (state, code, now) = armed();
        let tecleado = format!("{}-{}", &code[..4], &code[4..]).to_lowercase();
        assert_eq!(state.redeem(&format!("  {tecleado} "), now), Redeem::Accepted);
    }

    #[test]
    fn un_prefijo_o_un_sufijo_del_codigo_no_vale() {
        let (state, code, now) = armed();
        assert_eq!(state.redeem(&code[..7], now), Redeem::Invalid);
        assert_eq!(state.redeem(&format!("{code}A"), now), Redeem::Invalid);
        assert_eq!(state.redeem("", now), Redeem::Invalid);
    }

    #[test]
    fn canjes_simultaneos_del_mismo_codigo_solo_dejan_pasar_a_uno() {
        let state = Arc::new(PairingState::default());
        let now = Instant::now();
        let code = state.arm(now);
        let handles: Vec<_> = (0..64)
            .map(|_| {
                let (s, c) = (state.clone(), code.clone());
                std::thread::spawn(move || s.redeem(&c, now))
            })
            .collect();
        let aceptados = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|r| *r == Redeem::Accepted)
            .count();
        assert_eq!(aceptados, 1, "el codigo es de un solo uso incluso en carrera");
    }

    #[test]
    fn no_rota_antes_de_caducar_ni_tras_un_canje() {
        let (state, code, now) = armed();
        assert!(state.rotate_if_due(now + Duration::from_secs(10)).is_none());
        assert_eq!(state.redeem(&code, now), Redeem::Accepted);
        assert!(
            state.rotate_if_due(now + CODE_TTL * 3).is_none(),
            "emparejado: no salen codigos nuevos solos"
        );
    }

    #[test]
    fn rota_al_caducar_y_el_codigo_viejo_deja_de_valer() {
        let (state, viejo, now) = armed();
        let tarde = now + CODE_TTL + Duration::from_secs(1);
        let nuevo = state.rotate_if_due(tarde).expect("toca rotar");
        assert_ne!(nuevo, viejo);
        assert_eq!(state.redeem(&viejo, tarde), Redeem::Invalid);
        assert_eq!(state.redeem(&nuevo, tarde), Redeem::Accepted);
    }

    #[test]
    fn tras_un_bloqueo_no_rota_hasta_pasado_el_enfriamiento() {
        let (state, code, now) = armed();
        for _ in 0..MAX_FAILURES {
            state.redeem(&wrong(&code), now);
        }
        assert!(state.rotate_if_due(now + Duration::from_secs(1)).is_none());
        let nuevo = state
            .rotate_if_due(now + LOCK_COOLDOWN)
            .expect("pasado el enfriamiento");
        assert_eq!(state.redeem(&nuevo, now + LOCK_COOLDOWN), Redeem::Accepted);
    }

    #[test]
    fn si_no_se_pudo_emitir_la_sesion_el_codigo_rota() {
        let (state, code, now) = armed();
        assert_eq!(state.redeem(&code, now), Redeem::Accepted);
        state.reopen_after_failure(now);
        assert!(state.rotate_if_due(now).is_some(), "no deja al operador fuera");
    }

    #[test]
    fn el_estado_guarda_el_hash_y_no_el_claro() {
        let (state, code, _) = armed();
        let inner = state.lock();
        let digest = &inner.slot.as_ref().expect("armado").digest;
        assert_ne!(digest, &code);
        assert_eq!(digest.len(), 64, "sha256 en hex");
        assert!(!digest.contains(&code));
    }

    #[test]
    fn la_landing_cumple_el_contrato_con_el_kernel() {
        // `dashboard/public/empareja.html` es lo que abre el operador. Si alguien
        // la edita y rompe una de estas garantias, el flujo se cae sin avisar.
        let html = include_str!("../../../../../dashboard/public/empareja.html");
        assert!(html.contains("/api/v1/panel/session/pair"), "no llama al canje");
        assert!(html.contains("/api/v1/panel/session/pair") && html.contains("/status"), "no lee el estado");
        let replace = html.find("replaceState").expect("limpia la URL");
        let read = html.find("empareja=").expect("lee el fragmento");
        assert!(read < replace, "lee el codigo y LUEGO limpia la URL");
        assert!(!html.contains("http://") && !html.contains("https://"), "sin recursos externos");
        assert!(!html.contains("localStorage") && !html.contains("sessionStorage"), "el codigo no se guarda");
        assert!(html.contains("credentials: 'same-origin'"), "la cookie viaja solo al mismo origen");
        assert!(!html.contains("csrf"), "el CSRF no pasa por la landing");
        // El logo es la lechuza oficial (la imagen), nunca un SVG dibujado: el
        // trazo «Z» del SVG de reserva es el de otra marca (Z.ai) y se colo una vez.
        assert!(html.contains("data:image/jpeg;base64,"), "lechuza oficial incrustada (un solo fichero)");
        assert!(!html.contains("M15.47,7.1") && !html.contains("<svg"), "sin el SVG de la Z");
    }

    #[test]
    fn el_codigo_no_aparece_en_ninguna_macro_de_log() {
        // «Nunca por tracing»: ninguna linea de produccion de este fichero que
        // llame a una macro de log menciona el codigo.
        let source = include_str!("pairing.rs");
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("hay parte de produccion");
        for (n, line) in production.lines().enumerate() {
            let logs = ["info!(", "warn!(", "debug!(", "trace!(", "error!("]
                .iter()
                .any(|m| line.contains(m));
            if logs {
                assert!(
                    !line.contains("code") && !line.contains("body"),
                    "linea {}: una macro de log toca el codigo: {line}",
                    n + 1
                );
            }
        }
    }

    // ---- Mutaciones U-EMPAREJA-REVISION (deep2, 21-dic-2026) ----
    // Las tres mutaciones siguientes compilan y pasan TODAS las pruebas de
    // comportamiento (son equivalentes o su observable no se mediria en un
    // test estable). Este grupo de tripwires de fuente, al estilo del test
    // de arriba, las mata: si el garante desaparece del fuente, el test
    // se pone en rojo y obliga a mirar el cambio.

    #[test]
    fn la_comparacion_del_canje_es_en_tiempo_constante() {
        // Mutacion M1: sustituir ExecutionGuard::secure_compare por '=='
        // (comparacion en tiempo variable, atacable midiendo tiempos).
        let source = include_str!("pairing.rs");
        let production = source.split("#[cfg(test)]").next().expect("hay parte de produccion");
        assert!(
            production.contains("ExecutionGuard::secure_compare(&digest_of(raw), &slot.digest)"),
            "redeem debe comparar el digest en tiempo constante con ExecutionGuard::secure_compare"
        );
        assert!(
            !production.contains("digest_of(raw) == slot.digest"),
            "prohibido comparar el digest del codigo con == (timing attack)"
        );
    }

    #[test]
    fn rotate_if_due_conserva_su_guarda_de_armed_en_fuente() {
        // Mutacion M2: quitar 'if !inner.armed { return None; }' de
        // rotate_if_due. Hoy es equivalente (sin disarm, !armed implica estado
        // inicial y la rama _ => false no emite), pero la guarda es el contrato
        // «un estado no armado NUNCA emite codigos»: si desaparece, el test
        // rojo obliga a justificarlo.
        let source = include_str!("pairing.rs");
        let production = source.split("#[cfg(test)]").next().expect("hay parte de produccion");
        let cuerpo = production
            .split("pub fn rotate_if_due")
            .nth(1)
            .expect("hay rotate_if_due")
            .split("pub fn reopen_after_failure")
            .next()
            .expect("cuerpo de rotate_if_due");
        assert!(
            cuerpo.contains("if !inner.armed {"),
            "rotate_if_due debe seguir rechazando el rotado sin armar (guarda armed)"
        );
    }

    #[test]
    fn issue_limpia_el_estado_anterior_ended_en_fuente() {
        // Mutacion M3: quitar 'inner.ended = None;' de issue(). Hoy es
        // equivalente (toda transicion a slot=None reescribe ended), pero
        // issue() es el unico punto de emision y su contrato es «un codigo
        // nuevo nace limpio, sin historial del anterior».
        let source = include_str!("pairing.rs");
        let production = source.split("#[cfg(test)]").next().expect("hay parte de produccion");
        let cuerpo = production
            .split("fn issue(")
            .nth(1)
            .expect("hay issue")
            .split("pub fn arm")
            .next()
            .expect("cuerpo de issue");
        assert!(
            cuerpo.contains("inner.ended = None;"),
            "issue debe limpiar el estado ended anterior al emitir un codigo nuevo"
        );
    }
}
