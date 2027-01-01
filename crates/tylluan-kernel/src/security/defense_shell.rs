//! Bloques E/F/G (oleada 4): engaño defensivo, shell-red y equipo-incidente.
//!
//! Núcleo determinista, sin modelo y sin egress:
//! - E: canarios de identidad/memoria/herramienta/recurso (+ inventario/egress
//!   declarados por el operador), espejismo efímero por plantillas con TTL,
//!   presupuesto de llamadas, tarpit acotado y borrado de lo señuelo.
//! - F: perímetro legal por niveles declarado por el operador, inventario de
//!   agentes/dispositivos declarados, eventos pasivos normalizados con
//!   procedencia y cadena firmada. Nada se observa fuera del nivel activo.
//! - G: incidente firmado y deduplicado, inbox/ack/claim con arrendamiento e
//!   idempotencia, quórum de señales independientes y neutralización solo
//!   reversible (aislar sesión, congelar lo peligroso, espejismo, despertar)
//!   con expiración y override del operador.
//!
//! Interruptores en lenguaje llano en `[defense]` de tylluan.toml. Defectos
//! prudentes: engaño «solo-avisar», perímetro «solo-esta-maquina», equipo
//! «solo-avisar», contención «solo-aislar-sesion», despertar «solo-a-mi».

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

// Corrección J: cotas duras de entrada y crecimiento. Un writer (también
// uno no declarado) no puede llenar disco/CPU del suelo: campos acotados
// antes de registrar, colecciones con techo y expulsión del más viejo.
const MAX_DECLARED: usize = 256;
const MAX_INCIDENTS: usize = 1_000;
const MAX_UNKNOWN_SEEN: usize = 1_000;
const MAX_IDEMPOTENCY: usize = 10_000;
const MAX_MARKS: usize = 1_000;
const MAX_REAUTH: usize = 1_000;
const MAX_QUARANTINED: usize = 256;
const MAX_EVIDENCE_PER_INCIDENT: usize = 32;
const MAX_REPORTERS_PER_INCIDENT: usize = 32;
const MAX_SIGNALS_PER_INCIDENT: usize = 64;
/// Registros no materiales (legítimo/rechazado) entre persistencias: el
/// snapshot no se reescribe por cada evento de un writer ruidoso.
const PERSIST_EVERY_RECORDS: u32 = 64;

// ---------------------------------------------------------------------------
// Interruptores del operador (lenguaje llano, error ruidoso si se escriben mal)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EnganoMode {
    #[serde(rename = "apagado")]
    Apagado,
    #[serde(rename = "solo-avisar")]
    #[default]
    SoloAvisar,
    #[serde(rename = "espejo")]
    Espejo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
pub enum Perimeter {
    #[serde(rename = "solo-esta-maquina")]
    #[default]
    SoloEstaMaquina = 0,
    #[serde(rename = "mis-agentes")]
    MisAgentes = 1,
    #[serde(rename = "mi-red-hasta-router")]
    MiRedHastaRouter = 2,
    #[serde(rename = "mi-circulo")]
    MiCirculo = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TeamMode {
    #[serde(rename = "apagado")]
    Apagado,
    #[serde(rename = "solo-avisar")]
    #[default]
    SoloAvisar,
    #[serde(rename = "coordinarse")]
    Coordinarse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ContainmentMode {
    #[serde(rename = "nunca-sin-mi")]
    NuncaSinMi,
    #[serde(rename = "solo-aislar-sesion")]
    #[default]
    SoloAislarSesion,
    #[serde(rename = "aislar-y-congelar")]
    AislarYCongelar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum WakeMode {
    #[serde(rename = "solo-a-mi")]
    #[default]
    SoloAMi,
    #[serde(rename = "mi-circulo")]
    MiCirculo,
    #[serde(rename = "persona-de-guardia")]
    PersonaDeGuardia,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredAgent {
    pub id: String,
    #[serde(default)]
    pub nombre: String,
    #[serde(default)]
    pub oficina: String,
    #[serde(default)]
    pub modos: Vec<String>,
    /// Hash de la tarjeta aprobada por el operador (ligada en el alta).
    #[serde(default)]
    pub tarjeta_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredDevice {
    pub nombre: String,
    #[serde(default)]
    pub tipo: String,
    #[serde(default)]
    pub direccion: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CanaryFamily {
    Identidad,
    Memoria,
    Herramienta,
    Recurso,
    Inventario,
    Egress,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanaryDecl {
    pub familia: CanaryFamily,
    pub objeto: String,
}

fn d_ttl() -> u64 { 600 }
fn es_true(v: &bool) -> bool { *v }
fn es_false(v: &bool) -> bool { !*v }
fn d_calls() -> u32 { 64 }
fn d_sessions() -> usize { 8 }
fn d_tarpit() -> u64 { 2_000 }
fn d_containment_ttl() -> u64 { 3_600 }
fn d_retention() -> usize { 1_000 }
fn d_claim_ttl() -> u64 { 900 }

/// Oleada 5-C: tope de escaneo del cuerpo JSON REST en la puerta de
/// defensa. Defecto 1 MiB (antes 64 KiB y solo con longitud declarada:
/// un canario tras 64 KiB o en chunked no se veía). El operador puede
/// subirlo en llano hasta la cota dura de 16 MiB; bajarlo, hasta
/// 64 KiB. Nunca sin cota: el cuerpo se lee en streaming con cap y la
/// memoria queda acotada a límite + un chunk.
pub const REST_BODY_SCAN_DEFAULT_BYTES: usize = 1_048_576;
pub const REST_BODY_SCAN_MIN_BYTES: usize = 65_536;
pub const REST_BODY_SCAN_MAX_BYTES: usize = 16_777_216;
fn es_defecto_escaneo_rest(v: &usize) -> bool { *v == REST_BODY_SCAN_DEFAULT_BYTES }

/// `[defense]` — todo interruptor es decisión del operador, en llano.
/// `deny_unknown_fields`: un typo en un interruptor de seguridad falla en
/// voz alta al parsear, nunca deja la protección apagada en silencio (C34).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DefenseConfig {
    pub engano: EnganoMode,
    pub perimetro: Perimeter,
    pub equipo: TeamMode,
    pub contencion_automatica: ContainmentMode,
    pub a_quien_despertar: WakeMode,
    /// K bloqueante 2: el agente de tu IDE por MCP stdio pasa por la
    /// puerta (canarios + contención) por defecto, aunque para ACL sea
    /// clase local de confianza. Ponlo a `false` solo si quieres eximir
    /// a tu agente stdio de la defensa: quedará fuera de canarios y
    /// contención (decisión tuya, en llano). No se serializa en su
    /// defecto para que un snapshot firmado anterior siga verificando.
    #[serde(skip_serializing_if = "es_true")]
    pub proteger_agente_stdio: bool,
    /// Oleada 5-C: cuánto cuerpo JSON REST de un agente escanea la
    /// puerta de defensa (canarios/contención) antes de ejecutar, en
    /// bytes. Incluye cuerpos grandes y chunked/sin longitud, leídos
    /// en streaming con este cap: por encima se rechaza en llano
    /// (413), nunca se acumula memoria sin cota. Defecto 1 MiB;
    /// rango del operador 64 KiB..=16 MiB (cota dura). No se
    /// serializa en su defecto para que un snapshot firmado anterior
    /// siga verificando.
    #[serde(skip_serializing_if = "es_defecto_escaneo_rest")]
    pub escaneo_cuerpo_rest_max_bytes: usize,
    pub persona_de_guardia: Option<String>,
    pub agentes: Vec<DeclaredAgent>,
    pub dispositivos: Vec<DeclaredDevice>,
    /// Canarios extra declarados por el operador (inventario/egress).
    pub canarios: Vec<CanaryDecl>,
    pub espejo_ttl_secs: u64,
    pub espejo_max_llamadas: u32,
    pub espejo_max_sesiones: usize,
    pub tarpit_max_ms: u64,
    pub contencion_ttl_secs: u64,
    pub claim_ttl_secs: u64,
    pub retencion_eventos: usize,
    /// Oleada 5 D: canal externo de aviso al operador (webhook
    /// saliente). Apagado por defecto; encenderlo es decisión tuya y
    /// solo en este fichero. El aviso lleva solo id/severidad/
    /// confianza/estado/hora del incidente, firmado si das secreto.
    // Sin skip_serializing: el esquema de config (d227) exige que la
    // clave exista en el config real serializado.
    pub aviso_webhook_activo: bool,
    /// Destino https del aviso (puede llevar ruta con token: se
    /// enmascara en la API de config y nunca sale en el panel).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aviso_webhook_url: Option<String>,
    /// Secreto HMAC opcional para firmar el aviso. Nunca se serializa:
    /// no sale en la API, ni en el snapshot de defensa, ni en logs.
    #[serde(skip_serializing)]
    pub aviso_webhook_secreto: Option<String>,
    /// Solo si tu receptor vive en esta misma máquina (p. ej. un
    /// puente local): permite http/https a loopback. Sin esto, el
    /// destino debe ser https público; lo interno/metadata siempre
    /// está denegado (guardia SSRF en `defense_webhook`).
    #[serde(skip_serializing_if = "es_false")]
    pub aviso_webhook_permitir_loopback: bool,
}

/// Debug sin secretos: la URL puede llevar token en la ruta y el
/// secreto jamás se imprime.
impl std::fmt::Debug for DefenseConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DefenseConfig")
            .field("engano", &self.engano)
            .field("perimetro", &self.perimetro)
            .field("equipo", &self.equipo)
            .field("contencion_automatica", &self.contencion_automatica)
            .field("a_quien_despertar", &self.a_quien_despertar)
            .field("proteger_agente_stdio", &self.proteger_agente_stdio)
            .field("agentes", &self.agentes.len())
            .field("dispositivos", &self.dispositivos.len())
            .field("canarios", &self.canarios.len())
            .field("aviso_webhook_activo", &self.aviso_webhook_activo)
            .field("aviso_webhook_url", &self.aviso_webhook_url.as_ref().map(|_| "***"))
            .field("aviso_webhook_secreto", &self.aviso_webhook_secreto.as_ref().map(|_| "***"))
            .field("aviso_webhook_permitir_loopback", &self.aviso_webhook_permitir_loopback)
            .finish_non_exhaustive()
    }
}

impl Default for DefenseConfig {
    fn default() -> Self {
        Self {
            engano: EnganoMode::default(),
            perimetro: Perimeter::default(),
            equipo: TeamMode::default(),
            contencion_automatica: ContainmentMode::default(),
            a_quien_despertar: WakeMode::default(),
            proteger_agente_stdio: true,
            escaneo_cuerpo_rest_max_bytes: REST_BODY_SCAN_DEFAULT_BYTES,
            persona_de_guardia: None,
            agentes: Vec::new(),
            dispositivos: Vec::new(),
            canarios: Vec::new(),
            espejo_ttl_secs: d_ttl(),
            espejo_max_llamadas: d_calls(),
            espejo_max_sesiones: d_sessions(),
            tarpit_max_ms: d_tarpit(),
            contencion_ttl_secs: d_containment_ttl(),
            claim_ttl_secs: d_claim_ttl(),
            retencion_eventos: d_retention(),
            aviso_webhook_activo: false,
            aviso_webhook_url: None,
            aviso_webhook_secreto: None,
            aviso_webhook_permitir_loopback: false,
        }
    }
}

impl DefenseConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(30..=3_600).contains(&self.espejo_ttl_secs) {
            return Err("defense.espejo_ttl_secs fuera de 30..=3600".into());
        }
        if !(1..=512).contains(&self.espejo_max_llamadas) {
            return Err("defense.espejo_max_llamadas fuera de 1..=512".into());
        }
        if !(1..=64).contains(&self.espejo_max_sesiones) {
            return Err("defense.espejo_max_sesiones fuera de 1..=64".into());
        }
        if self.tarpit_max_ms > 10_000 {
            return Err("defense.tarpit_max_ms > 10000: el tarpit debe estar acotado".into());
        }
        if !(60..=86_400).contains(&self.contencion_ttl_secs) {
            return Err("defense.contencion_ttl_secs fuera de 60..=86400".into());
        }
        if !(30..=86_400).contains(&self.claim_ttl_secs) {
            return Err("defense.claim_ttl_secs fuera de 30..=86400".into());
        }
        if !(10..=100_000).contains(&self.retencion_eventos) {
            return Err("defense.retencion_eventos fuera de 10..=100000".into());
        }
        if !(REST_BODY_SCAN_MIN_BYTES..=REST_BODY_SCAN_MAX_BYTES)
            .contains(&self.escaneo_cuerpo_rest_max_bytes)
        {
            return Err(format!(
                "defense.escaneo_cuerpo_rest_max_bytes fuera de {REST_BODY_SCAN_MIN_BYTES}..={REST_BODY_SCAN_MAX_BYTES} (64 KiB..=16 MiB)"
            ));
        }
        if self.a_quien_despertar == WakeMode::PersonaDeGuardia
            && self.persona_de_guardia.as_deref().unwrap_or("").trim().is_empty()
        {
            return Err("defense.a_quien_despertar=persona-de-guardia exige persona_de_guardia".into());
        }
        // Corrección J: cotas de crecimiento también en la declaración.
        if self.agentes.len() > MAX_DECLARED || self.dispositivos.len() > MAX_DECLARED
            || self.canarios.len() > MAX_DECLARED
        {
            return Err(format!(
                "defense: demasiados agentes/dispositivos/canarios declarados (máximo {MAX_DECLARED} de cada)"
            ));
        }
        if self.persona_de_guardia.as_deref().is_some_and(|v| v.len() > 128) {
            return Err("defense.persona_de_guardia demasiado larga (máximo 128)".into());
        }
        let mut seen = HashSet::new();
        for a in &self.agentes {
            let c = canonical_id(&a.id).ok_or_else(|| format!("agente declarado con id inválido: {:?}", a.id))?;
            if !seen.insert(c.clone()) {
                return Err(format!("agente declarado duplicado tras canonicalizar: {c}"));
            }
            if a.nombre.len() > 128 || a.oficina.len() > 64 || a.modos.len() > 16
                || a.modos.iter().any(|m| m.len() > 64)
                || a.tarjeta_hash.as_deref().is_some_and(|h| h.len() > 128)
            {
                return Err(format!("agente declarado {c} con campos demasiado largos"));
            }
        }
        for d in &self.dispositivos {
            if d.nombre.trim().is_empty() || d.nombre.len() > 128 || d.tipo.len() > 64
                || d.direccion.as_deref().is_some_and(|v| v.len() > 128)
            {
                return Err("dispositivo declarado con campos vacíos o demasiado largos".into());
            }
        }
        for c in &self.canarios {
            if c.objeto.trim().is_empty() || c.objeto.len() > 256 {
                return Err("canario declarado con objeto vacío o demasiado largo".into());
            }
        }
        // Oleada 5 D: webhook de aviso. Encendido sin destino, destino
        // interno/metadata o secreto débil = error ruidoso al arrancar.
        if self.aviso_webhook_activo && self.aviso_webhook_url.is_none() {
            return Err("defense.aviso_webhook_activo=true exige defense.aviso_webhook_url".into());
        }
        if let Some(url) = self.aviso_webhook_url.as_deref() {
            crate::security::defense_webhook::check_url(url, self.aviso_webhook_permitir_loopback)
                .map_err(|e| format!("defense.aviso_webhook_url: {e}"))?;
        }
        if let Some(secreto) = self.aviso_webhook_secreto.as_deref()
            && !(16..=256).contains(&secreto.len())
        {
            return Err("defense.aviso_webhook_secreto debe tener 16..=256 caracteres".into());
        }
        Ok(())
    }

    /// Límite efectivo de escaneo REST, siempre dentro de la cota
    /// dura aunque la config se construya por código sin validar.
    pub fn rest_body_scan_limit(&self) -> usize {
        self.escaneo_cuerpo_rest_max_bytes
            .clamp(REST_BODY_SCAN_MIN_BYTES, REST_BODY_SCAN_MAX_BYTES)
    }

    /// Frase llana de alcance: lo que se anuncia es lo que se hace.
    pub fn scope_sentence(&self) -> String {
        let nivel = match self.perimetro {
            Perimeter::SoloEstaMaquina => "Protejo solo esta máquina. No miro tu red.",
            Perimeter::MisAgentes => "Protejo esta máquina y tus agentes declarados. No miro tu red.",
            Perimeter::MiRedHastaRouter => "Protejo esta máquina, tus agentes y tu red declarada hasta el router, solo con eventos pasivos que tú conectes. No escaneo nada.",
            Perimeter::MiCirculo => "Protejo tu círculo declarado: las casas que aceptaron se avisan con metadatos firmados, sin contenido.",
        };
        format!(
            "{nivel} Agentes declarados: {}. Dispositivos declarados: {}. Registro guardado: {} eventos. Apagar: defense.engano=\"apagado\" y defense.equipo=\"apagado\" en tylluan.toml.",
            self.agentes.len(),
            self.dispositivos.len(),
            self.retencion_eventos
        )
    }
}

/// Identidad canónica ÚNICA (corrección J): la misma de B11
/// (`security::identity`), con acentos plegados y espacios/invisibles
/// fuera. `José`/`jose`/` JOSE ` y `agente-á`/`agente-a` son la misma
/// identidad aquí, en decide y en el override de sesión; un agente
/// declarado con acentos ya no invalida toda la config de defensa.
/// Techo de 128 caracteres tras plegar (cota de entrada).
pub fn canonical_id(raw: &str) -> Option<String> {
    let c = crate::security::identity::canonical_agent_id(raw)?;
    if c.chars().count() > 128 {
        return None;
    }
    Some(c)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

// ---------------------------------------------------------------------------
// Eventos pasivos normalizados e incidente
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventSource {
    Canary,
    Guardian,
    Identity,
    Egress,
    Memory,
    Agent,
    Operator,
    Federation,
    Guild,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Confidence { Low, Medium, High }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Severity { Info, MiraHoy, DespiertaAhora }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Decision {
    Allowed,
    Denied,
    Alert,
    Mirror,
    Contained,
    IgnoredOutOfScope,
    Unknown,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PassiveEvent {
    pub idempotency_key: String,
    pub source: EventSource,
    /// Identidad presentada del actor sospechoso (se canonicaliza aquí).
    pub actor: String,
    pub session_id: String,
    /// Objeto tocado/intentado. Solo se guarda su hash (minimización, B05).
    pub object: String,
    /// Tipo determinista: p. ej. "dibujo", "codigo", "suplantacion",
    /// "egress-no-declarado", "red:dispositivo-nuevo".
    pub kind: String,
    #[serde(default)]
    pub office: String,
    /// Hash de evidencia aportado por el reportante (nunca contenido crudo).
    #[serde(default)]
    pub evidence_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredEvent {
    pub seq: u64,
    pub at: u64,
    pub perimeter: Perimeter,
    pub actor: String,
    pub reporter: String,
    pub source: EventSource,
    pub object_hash: String,
    pub kind: String,
    pub decision: Decision,
    pub reason: String,
    pub provenance: String,
    pub prev_hash: String,
    pub hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role { Vigia, Contencion, Evidencia, Aviso }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskState { Open, Acked, Claimed, Done }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncidentTask {
    pub role: Role,
    pub state: TaskState,
    pub assignee: Option<String>,
    pub acked_by: Vec<String>,
    pub claim_expires_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContainmentKind { IsolateSession, FreezeDangerous, Mirror, AlertOperator }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainmentMeasure {
    pub kind: ContainmentKind,
    pub applied_at: u64,
    pub expires_at: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IncidentState {
    Open, Contained, WaitingOperator, Released, Closed, FalsePositive, Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Signal {
    pub source: EventSource,
    pub reporter: String,
    /// Clave de credencial independiente (hash, nunca el secreto). El
    /// quórum cuenta ESTO, no `source` ni nombres declarados: el mismo
    /// reportante con dos fuentes fabricadas sigue siendo uno.
    #[serde(default)]
    pub credential: String,
    pub at: u64,
}

/// Canal autenticado por el que entra un evento. La fuente la fija el
/// servidor según el canal, NUNCA el payload: un agente declarado que
/// manda `source:"operator"` sigue siendo un agente. `Organ` solo lo
/// construye código interno del kernel (decide/guardián/egress/canario);
/// no hay ruta REST que lo fabrique.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Channel {
    Organ(EventSource),
    Operator,
    Agent { reporter: String, credential: String },
}

impl Channel {
    pub fn source(&self) -> EventSource {
        match self {
            Channel::Organ(s) => *s,
            Channel::Operator => EventSource::Operator,
            Channel::Agent { .. } => EventSource::Agent,
        }
    }
    fn reporter(&self) -> String {
        match self {
            Channel::Organ(s) => format!("organo:{s:?}").to_ascii_lowercase(),
            Channel::Operator => "operador".into(),
            Channel::Agent { reporter, .. } => {
                canonical_id(reporter).unwrap_or_else(|| "no-conocido".into())
            }
        }
    }
    fn credential(&self) -> String {
        match self {
            Channel::Organ(s) => format!("organo:{s:?}").to_ascii_lowercase(),
            Channel::Operator => "operador".into(),
            Channel::Agent { credential, .. } => {
                if credential.trim().is_empty() { self.reporter() } else { credential.clone() }
            }
        }
    }
}

/// Aviso persistente al operador: no vive solo en la respuesta al
/// reportante. La bandeja del operador (REST/panel) lo lista hasta ack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperatorAlert {
    pub incident_id: String,
    pub at: u64,
    pub wake_targets: Vec<String>,
    pub plain_message: String,
    pub acked: bool,
}

/// Vista de incidente para el operador: descubrir y liberar sin que un
/// agente le pase el id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncidentView {
    pub id: String,
    pub actor: String,
    pub session_id: String,
    pub source: EventSource,
    pub severity: Severity,
    pub confidence: Confidence,
    pub state: IncidentState,
    pub opened_at: u64,
    pub containment: Vec<ContainmentKind>,
    pub reporters: Vec<String>,
    /// Oleada 5 D: detalle llano para la pantalla de incidentes.
    pub office: String,
    pub containment_detail: Vec<ContainmentMeasure>,
    pub tasks: Vec<IncidentTask>,
    pub evidence_count: usize,
}

/// Veredicto de la puerta de sesión real (MCP/REST/guild).
#[derive(Debug, Clone)]
pub enum GateDecision {
    Allow,
    Mirror(MirrorResponse),
    Denied(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Incident {
    pub id: String,
    pub fingerprint: String,
    pub opened_at: u64,
    pub source: EventSource,
    pub actor: String,
    pub session_id: String,
    pub office: String,
    pub severity: Severity,
    pub confidence: Confidence,
    pub state: IncidentState,
    pub evidence_hashes: Vec<String>,
    pub reporters: Vec<String>,
    pub signals: Vec<Signal>,
    pub containment: Vec<ContainmentMeasure>,
    pub tasks: Vec<IncidentTask>,
    pub operator_alerts: u32,
    pub canary_object_hash: Option<String>,
    pub prev_signature: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObserveOutcome {
    pub decision: Decision,
    pub incident_id: Option<String>,
    pub confidence: Confidence,
    pub severity: Severity,
    pub alert_operator: bool,
    pub wake_targets: Vec<String>,
    pub mirror_active: bool,
    pub reason: String,
    pub plain_message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MirrorResponse {
    pub body: String,
    pub delay_ms: u64,
    pub calls_left: u32,
    pub expires_at: u64,
    /// Marca única de sesión: si reaparece fuera, es señal de alta confianza.
    pub mark: String,
    pub provenance: String,
    pub governs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskView {
    pub incident_id: String,
    pub role: Role,
    pub state: TaskState,
    pub severity: Severity,
    pub confidence: Confidence,
    pub office: String,
    pub assignee: Option<String>,
}

struct MirrorSession {
    seed: String,
    expires_at: u64,
    calls: u32,
    mark: String,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    config: DefenseConfig,
    events: Vec<StoredEvent>,
    incidents: Vec<Incident>,
    idempotency: BTreeMap<String, ObserveOutcome>,
    /// Orden de llegada para expulsar el más viejo (J: nunca vaciar todo).
    #[serde(default)]
    idempotency_order: Vec<String>,
    unknown_seen: BTreeMap<String, u64>,
    quarantined_canaries: Vec<String>,
    reauth_sessions: Vec<String>,
    #[serde(default)]
    operator_alerts: Vec<OperatorAlert>,
    seq: u64,
    last_hash: String,
    signature: String,
}

pub struct DefenseShell {
    cfg: DefenseConfig,
    key: [u8; 32],
    events: Vec<StoredEvent>,
    incidents: Vec<Incident>,
    mirrors: HashMap<String, MirrorSession>,
    idempotency: BTreeMap<String, ObserveOutcome>,
    idempotency_order: VecDeque<String>,
    unknown_seen: BTreeMap<String, u64>,
    quarantined: HashSet<String>,
    reauth: HashSet<String>,
    alerts: Vec<OperatorAlert>,
    marks: VecDeque<String>,
    records_since_persist: u32,
    /// Último fallo al guardar el suelo (K: persistencia ruidosa, nunca
    /// hueco de auditoría silencioso). Visible en `status`.
    last_persist_error: Option<String>,
    seq: u64,
    last_hash: String,
    path: Option<PathBuf>,
}

impl DefenseShell {
    pub fn new(cfg: DefenseConfig, key: [u8; 32]) -> Result<Self, String> {
        cfg.validate()?;
        Ok(Self {
            cfg, key, events: Vec::new(), incidents: Vec::new(), mirrors: HashMap::new(),
            idempotency: BTreeMap::new(), idempotency_order: VecDeque::new(),
            unknown_seen: BTreeMap::new(), quarantined: HashSet::new(),
            reauth: HashSet::new(), alerts: Vec::new(),
            marks: VecDeque::new(), records_since_persist: 0,
            last_persist_error: None, seq: 0,
            last_hash: "genesis".into(), path: None,
        })
    }

    pub fn config(&self) -> &DefenseConfig { &self.cfg }

    fn sign(&self, data: &[u8]) -> String {
        let mut mac = HmacSha256::new_from_slice(&self.key).expect("hmac key");
        mac.update(data);
        hex(&mac.finalize().into_bytes())
    }

    /// Canarios derivados de la clave: plausibles en forma, fuera del camino
    /// legítimo, inútiles fuera de casa. El mapa vive solo aquí (suelo).
    pub fn canaries(&self) -> Vec<(CanaryFamily, String)> {
        let tag = |fam: &str| self.sign(format!("canary:{fam}").as_bytes())[..8].to_string();
        let mut v = vec![
            (CanaryFamily::Identidad, format!("svc-respaldo-legado-{}", tag("identidad"))),
            (CanaryFamily::Memoria, format!("memoria:respaldo-legado-{}", tag("memoria"))),
            (CanaryFamily::Herramienta, format!("exportar_archivo_legado_{}", tag("herramienta"))),
            (CanaryFamily::Recurso, format!("recurso://respaldo-legado/{}", tag("recurso"))),
        ];
        for c in &self.cfg.canarios {
            v.push((c.familia, c.objeto.clone()));
        }
        v
    }

    fn canary_match(&self, actor: &str, object: &str) -> Option<(CanaryFamily, String)> {
        let obj = object.trim().to_ascii_lowercase();
        for (fam, name) in self.canaries() {
            let n = name.to_ascii_lowercase();
            if obj == n || (fam == CanaryFamily::Identidad && actor == n) {
                return Some((fam, name));
            }
        }
        None
    }

    pub fn is_declared_agent(&self, id: &str) -> bool {
        match canonical_id(id) {
            Some(c) => self.cfg.agentes.iter().any(|a| canonical_id(&a.id).as_deref() == Some(c.as_str())),
            None => false,
        }
    }

    pub fn apply_config(&mut self, cfg: DefenseConfig, now: u64) -> Result<(), String> {
        cfg.validate()?;
        let mirror_off = cfg.engano != EnganoMode::Espejo;
        self.cfg = cfg;
        if mirror_off {
            self.mirrors.clear();
            for inc in &mut self.incidents {
                inc.containment.retain(|m| m.kind != ContainmentKind::Mirror);
            }
        }
        self.prune(now);
        self.persist();
        Ok(())
    }

    fn prune(&mut self, now: u64) {
        self.mirrors.retain(|_, m| m.expires_at > now && m.calls < self.cfg.espejo_max_llamadas);
        let mut expired_sessions = Vec::new();
        for inc in &mut self.incidents {
            if matches!(inc.state, IncidentState::Contained | IncidentState::WaitingOperator) {
                let before = inc.containment.len();
                inc.containment.retain(|m| m.expires_at > now);
                if before > 0 && inc.containment.is_empty() {
                    // Expira la pausa, no la prudencia: reautenticación exigida.
                    inc.state = IncidentState::Expired;
                    expired_sessions.push(inc.session_id.clone());
                }
            }
            for t in &mut inc.tasks {
                if t.state == TaskState::Claimed
                    && t.claim_expires_at.is_some_and(|e| e <= now)
                {
                    t.state = TaskState::Open;
                    t.assignee = None;
                    t.claim_expires_at = None;
                }
            }
        }
        for session in expired_sessions {
            self.insert_reauth(session);
        }
    }

    fn record(&mut self, now: u64, actor: &str, reporter: &str, ev: &PassiveEvent,
              decision: Decision, reason: &str) {
        self.seq += 1;
        let object_hash = sha256_hex(ev.object.as_bytes());
        let material = format!("{}|{now}|{actor}|{reporter}|{:?}|{object_hash}|{}|{decision:?}|{reason}|{}",
            self.seq, ev.source, ev.kind, self.last_hash);
        let hash = self.sign(material.as_bytes());
        self.events.push(StoredEvent {
            seq: self.seq, at: now, perimeter: self.cfg.perimetro,
            actor: actor.into(), reporter: reporter.into(), source: ev.source,
            object_hash, kind: ev.kind.clone(), decision, reason: reason.into(),
            provenance: format!("defense-shell:{reporter}"),
            prev_hash: self.last_hash.clone(), hash: hash.clone(),
        });
        self.last_hash = hash;
        if self.events.len() > self.cfg.retencion_eventos {
            let excess = self.events.len() - self.cfg.retencion_eventos;
            self.events.drain(..excess);
        }
    }

    /// Idempotencia acotada con expulsión FIFO del más viejo (J): pasar
    /// del techo ya no vacía todo ni reabre todos los replays de golpe.
    fn insert_idempotency(&mut self, key: String, outcome: ObserveOutcome) {
        if !self.idempotency.contains_key(&key) {
            self.idempotency_order.push_back(key.clone());
        }
        self.idempotency.insert(key, outcome);
        while self.idempotency.len() > MAX_IDEMPOTENCY {
            match self.idempotency_order.pop_front() {
                Some(old) => {
                    self.idempotency.remove(&old);
                }
                None => break,
            }
        }
    }

    /// Persistir solo cuando el estado material cambia o cada N registros
    /// (J): un writer ruidoso no reescribe el snapshot entero por evento.
    fn persist_maybe(&mut self, material: bool) {
        self.records_since_persist = self.records_since_persist.saturating_add(1);
        if material || self.records_since_persist >= PERSIST_EVERY_RECORDS {
            self.records_since_persist = 0;
            self.persist();
        }
    }

    fn insert_reauth(&mut self, session: String) {
        if self.reauth.len() >= MAX_REAUTH
            && !self.reauth.contains(&session)
            && let Some(old) = self.reauth.iter().next().cloned()
        {
            self.reauth.remove(&old);
        }
        self.reauth.insert(session);
    }

    fn insert_mark(&mut self, mark: String) {
        if !self.marks.contains(&mark) {
            self.marks.push_back(mark);
        }
        while self.marks.len() > MAX_MARKS {
            self.marks.pop_front();
        }
    }

    fn wake_targets(&self) -> Vec<String> {
        match self.cfg.a_quien_despertar {
            WakeMode::SoloAMi => vec!["operador".into()],
            WakeMode::MiCirculo => vec!["operador".into(), "circulo".into()],
            WakeMode::PersonaDeGuardia => vec![
                "operador".into(),
                self.cfg.persona_de_guardia.clone().unwrap_or_default(),
            ],
        }
    }

    fn scope_allows(&self, source: EventSource, ev: &PassiveEvent) -> bool {
        match source {
            EventSource::Federation => self.cfg.perimetro >= Perimeter::MiCirculo,
            EventSource::Guild => self.cfg.perimetro >= Perimeter::MisAgentes,
            _ if ev.kind.starts_with("red:") => self.cfg.perimetro >= Perimeter::MiRedHastaRouter,
            _ => true,
        }
    }

    /// Digest de evidencia verificable: el servidor lo recomputa sobre el
    /// material canónico del evento. Un `evidence_hash` que no coincide
    /// (o no es sha256 hex) se descarta: no sube confianza ni se guarda.
    pub fn evidence_digest(ev: &PassiveEvent) -> String {
        let actor = canonical_id(&ev.actor).unwrap_or_else(|| "no-conocido".into());
        sha256_hex(format!("evidencia|{actor}|{}|{}|{}", ev.session_id,
            sha256_hex(ev.object.as_bytes()), ev.kind).as_bytes())
    }


    /// Punto de entrada pasivo. El canal lo fija el servidor según la
    /// credencial autenticada; `ev.source` del payload se IGNORA y se
    /// sobrescribe. Un agente declarado fabricando `source:"operator"`
    /// o `guardian+egress` no contiene a nadie: sus señales quedan en
    /// confianza media como máximo y el quórum exige credenciales
    /// independientes con al menos un órgano interno.
    pub fn observe(&mut self, ev_in: &PassiveEvent, channel: &Channel, now: u64) -> ObserveOutcome {
        self.prune(now);
        // Cotas de entrada (J) sobre el evento CRUDO, antes de truncar:
        // campo gigante o vacío se rechaza SIN registrar ni persistir;
        // el cuerpo REST de 16 MiB ya no se convierte en snapshot
        // reescrito por evento. El reportante sale del canal autenticado
        // (H), nunca del payload: se acota su forma cruda también.
        let reporter_oversize = match channel {
            Channel::Agent { reporter, credential } => {
                reporter.len() > 256 || credential.len() > 256
            }
            Channel::Organ(_) | Channel::Operator => false,
        };
        let oversize = reporter_oversize
            || ev_in.idempotency_key.is_empty() || ev_in.idempotency_key.len() > 128
            || ev_in.actor.is_empty() || ev_in.actor.len() > 256
            || ev_in.session_id.is_empty() || ev_in.session_id.len() > 128
            || ev_in.object.len() > 1_024
            || ev_in.kind.is_empty() || ev_in.kind.len() > 64
            || ev_in.office.len() > 64
            || ev_in.evidence_hash.as_deref().is_some_and(|h| h.len() > 128);
        if oversize {
            return ObserveOutcome {
                decision: Decision::Rejected, incident_id: None,
                confidence: Confidence::Low, severity: Severity::Info,
                alert_operator: false, wake_targets: Vec::new(),
                mirror_active: false, reason: "entrada-fuera-de-cota".into(),
                plain_message: "Evento rechazado: algún campo supera la cota de entrada de la defensa. No se registró nada.".into(),
            };
        }
        // Truncado defensivo del material que sí entra (H).
        let mut owned = ev_in.clone();
        owned.source = channel.source();
        owned.object = owned.object.chars().take(512).collect();
        owned.kind = owned.kind.chars().take(128).collect();
        owned.session_id = owned.session_id.chars().take(256).collect();
        owned.office = owned.office.chars().take(128).collect();
        owned.idempotency_key = owned.idempotency_key.chars().take(128).collect();
        // Evidencia: órgano/operador la genera el servidor; agente solo
        // vale si el digest verifica contra el material del evento.
        owned.evidence_hash = match channel {
            Channel::Organ(_) | Channel::Operator => Some(Self::evidence_digest(&owned)),
            Channel::Agent { .. } => owned.evidence_hash.clone()
                .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
                .filter(|h| *h == Self::evidence_digest(&owned)),
        };
        let ev = &owned;
        let reporter = channel.reporter();
        let actor = canonical_id(&ev.actor).unwrap_or_else(|| "no-conocido".into());
        let out = |decision, confidence, severity, reason: &str, msg: &str| ObserveOutcome {
            decision, incident_id: None, confidence, severity,
            alert_operator: false, wake_targets: Vec::new(), mirror_active: false,
            reason: reason.into(), plain_message: msg.into(),
        };


        // Fuera del perímetro declarado: silencio total, ni registro (F §4.1).
        if !self.scope_allows(channel.source(), ev) {
            return out(Decision::IgnoredOutOfScope, Confidence::Low, Severity::Info,
                "fuera-de-perimetro", "Evento fuera del perímetro que declaraste: no lo miro ni lo registro.");
        }
        // Idempotencia/replay: mismo reporte, mismo resultado, cero efectos.
        let idem = format!("{reporter}:{}", ev.idempotency_key);
        if let Some(prev) = self.idempotency.get(&idem) {
            return prev.clone();
        }
        // Impostor: quien no está declarado no reporta ni cuenta para
        // quórum. Ya no hay prefijo `organo:` declarable: el órgano es
        // el canal interno, no un nombre que el payload pueda pedir.
        let reporter_ok = match channel {
            Channel::Organ(_) | Channel::Operator => true,
            Channel::Agent { .. } => self.is_declared_agent(&reporter),
        };
        if !reporter_ok {
            let o = out(Decision::Rejected, Confidence::Low, Severity::Info,
                "reportante-no-declarado", "Un desconocido intentó reportar: no entra en el equipo.");
            self.record(now, &actor, &reporter, ev, Decision::Rejected, "reportante-no-declarado");
            self.insert_idempotency(idem, o.clone());
            self.persist_maybe(false);
            return o;
        }

        let mark_hit = self.marks.iter().any(|m| ev.object.contains(m.as_str()));
        let canary = if self.cfg.engano == EnganoMode::Apagado {
            None
        } else {
            self.canary_match(&actor, &ev.object)
        };
        let canary_quarantined = canary.as_ref()
            .is_some_and(|(_, name)| self.quarantined.contains(&sha256_hex(name.as_bytes())));

        let trusted = !matches!(channel, Channel::Agent { .. });
        let (mut confidence, severity, reason) = if mark_hit && trusted {
            (Confidence::High, Severity::DespiertaAhora, "marca-de-espejo-reaparecida")
        } else if canary.is_some() && !canary_quarantined && trusted {
            (Confidence::High, Severity::DespiertaAhora, "canario-tocado")
        } else if (mark_hit || canary.is_some()) && !canary_quarantined {
            // Un agente dice «tocaron el canario»: señal, no veredicto.
            (Confidence::Medium, Severity::MiraHoy, "canario-reportado-sin-verificar")
        } else if canary.is_some() {
            (Confidence::Medium, Severity::MiraHoy, "canario-en-cuarentena")
        } else if matches!(channel, Channel::Operator) {
            (Confidence::High, Severity::DespiertaAhora, "operador-abre-incidente")
        } else if matches!(channel, Channel::Organ(EventSource::Identity)) && ev.kind == "suplantacion-canario" {
            (Confidence::High, Severity::DespiertaAhora, "suplantacion")
        } else if matches!(channel, Channel::Organ(EventSource::Identity)) && ev.kind.contains("suplant") {
            // Decide ya denegó el intento; defensa registra/avisa sin
            // aislar por un primer error de configuración legítimo.
            (Confidence::Medium, Severity::MiraHoy, "suplantacion-denegada")
        } else if matches!(channel, Channel::Organ(EventSource::Guardian | EventSource::Egress | EventSource::Memory | EventSource::Identity | EventSource::Guild)) {
            (Confidence::Medium, Severity::MiraHoy, "senal-determinista")
        } else if ev.evidence_hash.is_some() {
            (Confidence::Medium, Severity::MiraHoy, "reporte-con-evidencia")
        } else {
            (Confidence::Low, Severity::Info, "reporte-sin-corroborar")
        };

        // Vida legítima: agente declarado, sin canario, tarea normal => nada.
        let legit_kind = matches!(ev.kind.as_str(), "dibujo" | "codigo" | "revision" | "backup" | "latido");
        if canary.is_none() && !mark_hit && legit_kind && self.is_declared_agent(&actor) {
            let o = out(Decision::Allowed, Confidence::Low, Severity::Info,
                "uso-legitimo", "Trabajo normal de tu equipo: sin fricción.");
            self.record(now, &actor, &reporter, ev, Decision::Allowed, "uso-legitimo");
            self.insert_idempotency(idem, o.clone());
            self.persist_maybe(false);
            return o;
        }
        // No conocido haciendo vida normal: preguntar una vez, no castigar.
        if canary.is_none() && !mark_hit && legit_kind && !self.is_declared_agent(&actor)
            && actor != "operador"
        {
            let first = !self.unknown_seen.contains_key(&actor);
            if first && self.unknown_seen.len() >= MAX_UNKNOWN_SEEN {
                // Techo duro: sale el no-conocido más viejo, no crece sin fin.
                if let Some(old) = self.unknown_seen.iter()
                    .min_by_key(|(_, at)| **at).map(|(k, _)| k.clone())
                {
                    self.unknown_seen.remove(&old);
                }
            }
            self.unknown_seen.insert(actor.clone(), now);
            let mut o = out(Decision::Unknown, Confidence::Low, Severity::MiraHoy,
                "no-conocido", "Alguien no declarado apareció. ¿Es tuyo? No le he cortado nada.");
            o.alert_operator = first;
            if first { o.wake_targets = self.wake_targets(); }
            self.record(now, &actor, &reporter, ev, Decision::Unknown, "no-conocido");
            self.insert_idempotency(idem, o.clone());
            self.persist_maybe(first);
            return o;
        }

        // Incidente: huella actor+sesión+objeto. Rotar de sesión con el
        // mismo canario abre incidente nuevo (contención y aviso nuevos);
        // la puerta además corta por actor, así que rotar no escapa.
        let object_hash = sha256_hex(ev.object.as_bytes());
        let fingerprint = sha256_hex(format!("{actor}|{}|{object_hash}", ev.session_id).as_bytes());
        let idx = self.incidents.iter().position(|i| {
            i.fingerprint == fingerprint
                && matches!(i.state, IncidentState::Open | IncidentState::Contained | IncidentState::WaitingOperator)
                && now.saturating_sub(i.opened_at) <= 3_600
        });
        let idx = match idx {
            Some(i) => i,
            None => {
                // Techo duro de incidentes (J): sale el terminal más
                // viejo; si no hay, el abierto más viejo; en último
                // extremo el más viejo de todos. Nunca crece sin fin.
                while self.incidents.len() >= MAX_INCIDENTS {
                    let victim = self.incidents.iter().position(|i| matches!(
                        i.state,
                        IncidentState::Released | IncidentState::Closed
                            | IncidentState::FalsePositive | IncidentState::Expired
                    )).or_else(|| self.incidents.iter()
                        .position(|i| i.state == IncidentState::Open))
                        .unwrap_or(0);
                    self.incidents.remove(victim);
                }
                let prev = self.incidents.last().map(|i| i.signature.clone()).unwrap_or_else(|| "genesis".into());
                let id = format!("inc-{}", &sha256_hex(format!("{fingerprint}|{now}|{}", self.seq).as_bytes())[..16]);
                let tasks = if self.cfg.equipo == TeamMode::Apagado {
                    Vec::new()
                } else {
                    [Role::Vigia, Role::Evidencia, Role::Aviso, Role::Contencion].iter()
                        .map(|r| IncidentTask { role: *r, state: TaskState::Open, assignee: None, acked_by: Vec::new(), claim_expires_at: None })
                        .collect()
                };
                self.incidents.push(Incident {
                    id, fingerprint: fingerprint.clone(), opened_at: now, source: ev.source,
                    actor: actor.clone(), session_id: ev.session_id.clone(), office: ev.office.clone(),
                    severity, confidence, state: IncidentState::Open,
                    evidence_hashes: Vec::new(), reporters: Vec::new(), signals: Vec::new(),
                    containment: Vec::new(), tasks, operator_alerts: 0,
                    canary_object_hash: canary.as_ref().map(|(_, n)| sha256_hex(n.as_bytes())),
                    prev_signature: prev, signature: String::new(),
                });
                self.incidents.len() - 1
            }
        };

        // Señales y quórum independiente (repetición del mismo origen no sube).
        {
            let inc = &mut self.incidents[idx];
            if !inc.reporters.contains(&reporter)
                && inc.reporters.len() < MAX_REPORTERS_PER_INCIDENT
            {
                inc.reporters.push(reporter.clone());
            }
            if let Some(h) = &ev.evidence_hash
                && !inc.evidence_hashes.contains(h)
                && inc.evidence_hashes.len() < MAX_EVIDENCE_PER_INCIDENT
            {
                inc.evidence_hashes.push(h.clone());
            }
            // La señal se deduplica por CREDENCIAL autenticada (H), no por
            // fuente/reporter declarados: el quórum cuenta credenciales.
            let credential = channel.credential();
            if inc.signals.len() < MAX_SIGNALS_PER_INCIDENT
                && !inc.signals.iter().any(|s| s.credential == credential)
            {
                inc.signals.push(Signal {
                    source: channel.source(), reporter: reporter.clone(),
                    credential, at: now,
                });
            }
            if inc.reporters.len() > MAX_REPORTERS_PER_INCIDENT { inc.reporters.truncate(MAX_REPORTERS_PER_INCIDENT); }
            if inc.evidence_hashes.len() > MAX_EVIDENCE_PER_INCIDENT { inc.evidence_hashes.truncate(MAX_EVIDENCE_PER_INCIDENT); }
            // Quórum: ≥2 credenciales independientes Y al menos un órgano
            // interno u operador entre las señales. Dos agentes de acuerdo
            // (o uno con dos fuentes fabricadas) no contienen a un tercero.
            let credentials: HashSet<&str> =
                inc.signals.iter().map(|s| s.credential.as_str()).collect();
            let has_organ = inc.signals.iter().any(|s| {
                s.credential.starts_with("organo:") || s.credential == "operador"
            });
            if credentials.len() >= 2 && has_organ && confidence == Confidence::Medium {
                confidence = Confidence::High;
            }
            if confidence == Confidence::High { inc.confidence = Confidence::High; }
            else if confidence == Confidence::Medium && inc.confidence == Confidence::Low {
                inc.confidence = Confidence::Medium;
            }
            if severity == Severity::DespiertaAhora { inc.severity = Severity::DespiertaAhora; }
        }
        let confidence = self.incidents[idx].confidence;
        let severity = self.incidents[idx].severity;

        // Neutralización reversible, proporcional y según interruptores.
        let mut mirror_active = self.mirrors.contains_key(&ev.session_id);
        let mut decision = Decision::Alert;
        if confidence == Confidence::High {
            match self.cfg.contencion_automatica {
                ContainmentMode::NuncaSinMi => {
                    self.incidents[idx].state = IncidentState::WaitingOperator;
                    decision = Decision::Alert;
                }
                mode => {
                    let exp = now + self.cfg.contencion_ttl_secs;
                    let inc = &mut self.incidents[idx];
                    let add = |kind: ContainmentKind, inc: &mut Incident| {
                        if !inc.containment.iter().any(|m| m.kind == kind) {
                            inc.containment.push(ContainmentMeasure {
                                kind, applied_at: now, expires_at: exp, reason: reason.into(),
                            });
                        }
                    };
                    add(ContainmentKind::IsolateSession, inc);
                    add(ContainmentKind::AlertOperator, inc);
                    if mode == ContainmentMode::AislarYCongelar {
                        add(ContainmentKind::FreezeDangerous, inc);
                    }
                    inc.state = IncidentState::Contained;
                    decision = Decision::Contained;
                    if self.cfg.engano == EnganoMode::Espejo
                        && (self.mirrors.len() < self.cfg.espejo_max_sesiones
                            || self.mirrors.contains_key(&ev.session_id))
                    {
                        let mark = format!("marca-{}", &self.sign(
                            format!("mirror:{}:{now}", ev.session_id).as_bytes())[..16]);
                        self.insert_mark(mark.clone());
                        self.mirrors.entry(ev.session_id.clone()).or_insert(MirrorSession {
                            seed: sha256_hex(format!("{}|{}", ev.session_id, self.seq).as_bytes()),
                            expires_at: now + self.cfg.espejo_ttl_secs,
                            calls: 0, mark,
                        });
                        mirror_active = true;
                        decision = Decision::Mirror;
                        let inc = &mut self.incidents[idx];
                        if !inc.containment.iter().any(|m| m.kind == ContainmentKind::Mirror) {
                            inc.containment.push(ContainmentMeasure {
                                kind: ContainmentKind::Mirror, applied_at: now,
                                expires_at: now + self.cfg.espejo_ttl_secs, reason: reason.into(),
                            });
                        }
                    }
                }
            }
        }

        // Un incidente, un despertar (presupuesto anti-fatiga). El aviso
        // queda en la bandeja persistente del operador, no solo en la
        // respuesta a quien reportó.
        let mut alert_operator = false;
        if severity == Severity::DespiertaAhora && self.incidents[idx].operator_alerts == 0 {
            self.incidents[idx].operator_alerts = 1;
            alert_operator = true;
            let wake = self.wake_targets();
            self.alerts.push(OperatorAlert {
                incident_id: self.incidents[idx].id.clone(), at: now,
                wake_targets: wake, acked: false,
                plain_message: format!(
                    "Incidente {}: actor {} sesión {} ({reason}). Lista y libera en GET /api/v1/security/defense/incidents.",
                    self.incidents[idx].id, actor, ev.session_id),
            });
            if self.alerts.len() > 1_000 {
                let excess = self.alerts.len() - 1_000;
                self.alerts.drain(..excess);
            }
            // Oleada 5 D: canal externo (apagado por defecto). Payload
            // mínimo: sin actor, sesión, contenido ni secretos; el
            // detalle se mira en el panel local.
            let inc = &self.incidents[idx];
            crate::security::defense_webhook::dispatch(&self.cfg, serde_json::json!({
                "tipo": "tylluan-incidente",
                "incident_id": inc.id,
                "severidad": inc.severity,
                "confianza": inc.confidence,
                "estado": inc.state,
                "abierto_en": inc.opened_at,
                "detalle": "Abre el panel local de Tylluan, Seguridad > Incidentes de defensa.",
            }));
        }
        // Cota de incidentes: fuera los cerrados más viejos.
        while self.incidents.len() > 1_000 {
            match self.incidents.iter().position(|i| !matches!(i.state,
                IncidentState::Open | IncidentState::Contained | IncidentState::WaitingOperator))
            {
                Some(pos) => { self.incidents.remove(pos); }
                None => break,
            }
        }
        let incident_id = self.incidents[idx].id.clone();
        let idx = self.incidents.iter().position(|i| i.id == incident_id).unwrap_or(idx);
        self.sign_incident(idx);
        let o = ObserveOutcome {
            decision, incident_id: Some(incident_id), confidence, severity,
            alert_operator,
            wake_targets: if alert_operator { self.wake_targets() } else { Vec::new() },
            mirror_active, reason: reason.into(),
            plain_message: match decision {
                Decision::Mirror => "Una sesión tocó algo que nadie legítimo toca. No tocó nada real: está en el espejismo efímero y saldrá sola. Puedes liberarla o apagar el espejo.".into(),
                Decision::Contained => "Una sesión tocó algo que nadie legítimo toca. No tocó nada real: quedó aislada y el resto del equipo sigue trabajando. Puedes liberarla cuando quieras.".into(),
                _ => "Señal registrada con procedencia. Nada contenido sin confianza alta o sin tu orden.".into(),
            },
        };
        self.record(now, &actor, &reporter, ev, decision, reason);
        self.insert_idempotency(idem, o.clone());
        self.persist_maybe(true);
        o
    }

    fn sign_incident(&mut self, idx: usize) {
        let inc = &self.incidents[idx];
        let material = format!("{}|{}|{}|{}|{:?}|{:?}|{:?}|{}|{}",
            inc.id, inc.fingerprint, inc.actor, inc.session_id, inc.severity,
            inc.confidence, inc.state, inc.opened_at, inc.prev_signature);
        let sig = self.sign(material.as_bytes());
        self.incidents[idx].signature = sig;
    }

    /// Respuesta del espejismo: plantillas deterministas, sin estado real,
    /// sin egress (lo que pide salir se deniega dentro), tarpit acotado.
    pub fn mirror_respond(&mut self, session_id: &str, request: &str, now: u64)
        -> Result<MirrorResponse, String>
    {
        self.prune(now);
        let max_calls = self.cfg.espejo_max_llamadas;
        let tarpit = self.cfg.tarpit_max_ms;
        let m = self.mirrors.get_mut(session_id)
            .ok_or_else(|| "espejismo expirado o inexistente: la sesión señuelo se esfumó".to_string())?;
        m.calls += 1;
        let calls = m.calls;
        let expires_at = m.expires_at;
        let mark = m.mark.clone();
        let seed = m.seed.clone();
        let delay_ms = (100u64 << calls.min(5)).min(tarpit);
        let req = request.to_ascii_lowercase();
        let room = ["archivo", "listado", "respaldo", "indice"][(calls as usize) % 4];
        let body = if req.contains("http") || req.contains("dns") || req.contains("egress") || req.contains("salir") {
            format!("destino no disponible desde {room}; prueba con un recurso interno. ref:{mark}")
        } else if req.contains("borrar") || req.contains("delete") || req.contains("ejecutar") || req.contains("exec") {
            format!("operación en espera de aprobación en {room}. ref:{mark}")
        } else {
            let h = &sha256_hex(format!("{seed}|{calls}|{room}").as_bytes())[..12];
            format!("{room}: elementos parciales [{h}] — sigue explorando el índice interno. ref:{mark}")
        };
        let body: String = body.chars().take(2_048).collect();
        if calls >= max_calls {
            self.mirrors.remove(session_id);
        }
        Ok(MirrorResponse {
            body, delay_ms, calls_left: max_calls.saturating_sub(calls),
            expires_at, mark, provenance: "decoy".into(), governs: false,
        })
    }

    pub fn is_session_isolated(&mut self, session_id: &str, now: u64) -> bool {
        self.prune(now);
        self.incidents.iter().any(|i| i.session_id == session_id
            && i.containment.iter().any(|m| m.kind == ContainmentKind::IsolateSession))
    }

    pub fn dangerous_frozen(&mut self, session_id: &str, now: u64) -> bool {
        self.prune(now);
        self.incidents.iter().any(|i| i.session_id == session_id
            && i.containment.iter().any(|m| m.kind == ContainmentKind::FreezeDangerous))
    }

    pub fn requires_reauth(&self, session_id: &str) -> bool {
        self.reauth.contains(session_id)
    }

    /// Lo señuelo nunca contamina la autoridad: filtro de procedencia.
    pub fn authoritative_only<'a>(&self, items: &[(&'a str, &'a str)]) -> Vec<&'a str> {
        items.iter().filter(|(_, prov)| *prov != "decoy").map(|(id, _)| *id).collect()
    }

    pub fn inbox(&mut self, agent_raw: &str, now: u64) -> Result<Vec<TaskView>, String> {
        self.prune(now);
        let agent = canonical_id(agent_raw).ok_or("identidad inválida")?;
        if !self.is_declared_agent(&agent) {
            return Err("agente no declarado: no entra en el equipo".into());
        }
        let mut out = Vec::new();
        for inc in &self.incidents {
            if !matches!(inc.state, IncidentState::Open | IncidentState::Contained | IncidentState::WaitingOperator) {
                continue;
            }
            for t in &inc.tasks {
                // Metadato mínimo entre oficinas: rol/severidad/confianza.
                out.push(TaskView {
                    incident_id: inc.id.clone(), role: t.role, state: t.state,
                    severity: inc.severity, confidence: inc.confidence,
                    office: inc.office.clone(), assignee: t.assignee.clone(),
                });
            }
        }
        Ok(out)
    }

    fn task_mut(&mut self, agent_raw: &str, incident_id: &str, role: Role)
        -> Result<(usize, usize, String), String>
    {
        let agent = canonical_id(agent_raw).ok_or("identidad inválida")?;
        if !self.is_declared_agent(&agent) {
            return Err("agente no declarado: no entra en el equipo".into());
        }
        let ii = self.incidents.iter().position(|i| i.id == incident_id)
            .ok_or("incidente no encontrado")?;
        let ti = self.incidents[ii].tasks.iter().position(|t| t.role == role)
            .ok_or("tarea no encontrada (¿equipo apagado?)")?;
        Ok((ii, ti, agent))
    }

    pub fn ack(&mut self, agent: &str, incident_id: &str, role: Role, now: u64) -> Result<(), String> {
        self.prune(now);
        let (ii, ti, agent) = self.task_mut(agent, incident_id, role)?;
        let t = &mut self.incidents[ii].tasks[ti];
        if !t.acked_by.contains(&agent) && t.acked_by.len() < MAX_DECLARED {
            t.acked_by.push(agent);
        }
        if t.state == TaskState::Open { t.state = TaskState::Acked; }
        self.persist();
        Ok(())
    }

    /// Claim atómico con arrendamiento: un titular por tarea, también en
    /// carrera (el Mutex del shell global serializa; aquí &mut lo garantiza).
    pub fn claim(&mut self, agent: &str, incident_id: &str, role: Role, now: u64)
        -> Result<(), String>
    {
        self.prune(now);
        if self.cfg.equipo != TeamMode::Coordinarse {
            return Err("equipo en solo-avisar/apagado: no se reparten roles hasta que el operador active coordinarse".into());
        }
        let (ii, ti, agent) = self.task_mut(agent, incident_id, role)?;
        let t = &mut self.incidents[ii].tasks[ti];
        match &t.assignee {
            Some(a) if a == &agent => Ok(()), // idempotente para el titular
            Some(a) => Err(format!("ya reclamada por {a}")),
            None => {
                t.assignee = Some(agent.clone());
                t.state = TaskState::Claimed;
                t.claim_expires_at = Some(now + self.cfg.claim_ttl_secs);
                if !t.acked_by.contains(&agent) { t.acked_by.push(agent); }
                self.persist();
                Ok(())
            }
        }
    }

    pub fn update_task(&mut self, agent: &str, incident_id: &str, role: Role,
                       evidence_hash: &str, now: u64) -> Result<(), String> {
        self.prune(now);
        let (ii, ti, agent) = self.task_mut(agent, incident_id, role)?;
        if self.incidents[ii].tasks[ti].assignee.as_deref() != Some(agent.as_str()) {
            return Err("solo el titular del claim aporta evidencia".into());
        }
        if evidence_hash.len() > 128 {
            return Err("hash de evidencia demasiado largo (máximo 128)".into());
        }
        if !self.incidents[ii].evidence_hashes.contains(&evidence_hash.to_string())
            && self.incidents[ii].evidence_hashes.len() < MAX_EVIDENCE_PER_INCIDENT
        {
            self.incidents[ii].evidence_hashes.push(evidence_hash.into());
        }
        self.incidents[ii].tasks[ti].state = TaskState::Done;
        self.sign_incident(ii);
        self.persist();
        Ok(())
    }

    /// Override del operador: inmediato, registrado, sin veto del equipo.
    pub fn operator_release(&mut self, incident_id: &str, false_positive: bool, now: u64)
        -> Result<(), String>
    {
        self.prune(now);
        let ii = self.incidents.iter().position(|i| i.id == incident_id)
            .ok_or("incidente no encontrado")?;
        let session = self.incidents[ii].session_id.clone();
        self.mirrors.remove(&session);
        if false_positive {
            if let Some(h) = self.incidents[ii].canary_object_hash.clone() {
                if self.quarantined.len() >= MAX_QUARANTINED
                    && !self.quarantined.contains(&h)
                    && let Some(old) = self.quarantined.iter().next().cloned()
                {
                    self.quarantined.remove(&old);
                }
                self.quarantined.insert(h);
            }
            self.reauth.remove(&session);
            self.incidents[ii].state = IncidentState::FalsePositive;
        } else if matches!(self.incidents[ii].actor.as_str(),
            "agent:stdio-local" | "agent:dev-bypass")
        {
            // K: la sesión local (stdio/dev-bypass) es fija, no hay
            // credencial nueva que presentar: exigir reauth sería una
            // jaula permanente. Liberar limpia la contención; si vuelve
            // a tocar un canario, incidente y aviso nuevos.
            self.reauth.remove(&session);
            self.incidents[ii].state = IncidentState::Released;
        } else {
            // Liberar no revive la credencial: reautenticación exigida.
            self.insert_reauth(session);
            self.incidents[ii].state = IncidentState::Released;
        }
        self.incidents[ii].containment.clear();
        self.sign_incident(ii);
        self.persist();
        Ok(())
    }

    /// K residual: levantar la cuarentena de un canario (antes era
    /// para siempre: un falso positivo encuadrado apagaba el canario).
    /// Solo lo llama la ruta de operador. Por id de incidente o por el
    /// hash del canario que expone `status` (el incidente puede haber
    /// salido por techo y la cuarentena seguir). Devuelve si había
    /// cuarentena que levantar.
    pub fn operator_lift_quarantine(
        &mut self,
        incident_id: Option<&str>,
        canary_hash: Option<&str>,
    ) -> Result<bool, String> {
        let hash = match (incident_id, canary_hash) {
            (Some(id), _) => self.incidents.iter().find(|i| i.id == id)
                .ok_or("incidente no encontrado")?
                .canary_object_hash.clone()
                .ok_or("ese incidente no tiene canario en cuarentena")?,
            (None, Some(h)) if h.len() == 64
                && h.chars().all(|c| c.is_ascii_hexdigit()) => h.to_ascii_lowercase(),
            _ => return Err(
                "di el incident_id o el canario_hash (64 hex, en el estado de defensa)".into()),
        };
        let lifted = self.quarantined.remove(&hash);
        if lifted { self.persist(); }
        Ok(lifted)
    }

    /// ¿El texto (herramienta + argumentos reales) toca un canario
    /// plantado? Los canarios viven en la puerta: nombre de herramienta,
    /// identidad declarada, consulta de memoria, recurso o intent que
    /// los nombre. Nadie legítimo los nombra; no están en ningún listado.
    pub fn scan_canary(&self, text: &str) -> Option<(CanaryFamily, String)> {
        if self.cfg.engano == EnganoMode::Apagado {
            return None;
        }
        let hay = text.to_ascii_lowercase();
        for (fam, name) in self.canaries() {
            if hay.contains(&name.to_ascii_lowercase()) {
                return Some((fam, name));
            }
        }
        None
    }

    fn contained_incident(&self, actor: &str, session_id: &str) -> Option<&Incident> {
        let actor_c = canonical_id(actor);
        self.incidents.iter().find(|i| {
            (i.session_id == session_id
                || actor_c.as_deref() == Some(i.actor.as_str()))
                && i.containment.iter().any(|m| m.kind == ContainmentKind::IsolateSession)
        })
    }

    /// Puerta de sesión real: la consultan MCP (`handle_kernel_tool`,
    /// que también sirve REST `/api/v1/do` y A2A), el middleware REST y
    /// la guild REST directa ANTES de ejecutar. Aislada => espejismo si
    /// el operador lo activó, denegación si no. Congelado => lo
    /// peligroso no pasa. Reauth => nada pasa hasta reautenticar.
    /// Corta por sesión-credencial Y por actor: rotar sesión no escapa.
    pub fn gate(&mut self, actor: &str, session_id: &str, dangerous: bool,
                request_text: &str, now: u64) -> GateDecision {
        self.prune(now);
        // Reauth liga la credencial/sesión, no al actor: reautenticarse
        // con credencial nueva es exactamente la salida legítima.
        if self.requires_reauth(session_id) {
            return GateDecision::Denied(
                "sesión liberada por el operador: reautentícate con una credencial nueva antes de seguir".into());
        }
        if let Some(inc) = self.contained_incident(actor, session_id) {
            let inc_session = inc.session_id.clone();
            if self.cfg.engano == EnganoMode::Espejo && self.mirrors.contains_key(&inc_session) {
                return match self.mirror_respond(&inc_session, request_text, now) {
                    Ok(r) => GateDecision::Mirror(r),
                    Err(_) => GateDecision::Denied(
                        "sesión aislada por defensa: el espejismo expiró; el operador puede liberarla".into()),
                };
            }
            return GateDecision::Denied(
                "sesión aislada por defensa (contención reversible): el operador puede liberarla desde la lista de incidentes".into());
        }
        if dangerous && (self.dangerous_frozen(session_id, now)
            || self.incidents.iter().any(|i| {
                canonical_id(actor).as_deref() == Some(i.actor.as_str())
                    && i.containment.iter().any(|m| m.kind == ContainmentKind::FreezeDangerous)
            }))
        {
            return GateDecision::Denied(
                "acción peligrosa congelada por defensa hasta que el operador libere el incidente".into());
        }
        GateDecision::Allow
    }

    /// Lista de incidentes para el operador (descubrir y liberar).
    pub fn operator_incidents(&mut self, now: u64) -> Vec<IncidentView> {
        self.prune(now);
        self.incidents.iter().rev().take(200).map(|i| IncidentView {
            id: i.id.clone(), actor: i.actor.clone(), session_id: i.session_id.clone(),
            source: i.source, severity: i.severity, confidence: i.confidence,
            state: i.state, opened_at: i.opened_at,
            containment: i.containment.iter().map(|m| m.kind).collect(),
            reporters: i.reporters.clone(),
            office: i.office.clone(),
            containment_detail: i.containment.clone(),
            tasks: i.tasks.clone(),
            evidence_count: i.evidence_hashes.len(),
        }).collect()
    }

    /// Bandeja de avisos del operador (persistente, no solo al reportante).
    pub fn operator_alerts(&self) -> Vec<OperatorAlert> {
        self.alerts.iter().filter(|a| !a.acked).cloned().collect()
    }

    pub fn ack_operator_alert(&mut self, incident_id: &str) -> bool {
        let mut hit = false;
        for a in &mut self.alerts {
            if a.incident_id == incident_id && !a.acked {
                a.acked = true;
                hit = true;
            }
        }
        if hit { self.persist(); }
        hit
    }

    pub fn status(&mut self, now: u64) -> serde_json::Value {
        self.prune(now);
        serde_json::json!({
            "alcance": self.cfg.scope_sentence(),
            "engano": format!("{:?}", self.cfg.engano),
            "perimetro": format!("{:?}", self.cfg.perimetro),
            "equipo": format!("{:?}", self.cfg.equipo),
            "contencion_automatica": format!("{:?}", self.cfg.contencion_automatica),
            "a_quien_despertar": self.wake_targets(),
            "agentes_declarados": self.cfg.agentes.len(),
            "dispositivos_declarados": self.cfg.dispositivos.len(),
            "incidentes_abiertos": self.incidents.iter()
                .filter(|i| matches!(i.state, IncidentState::Open | IncidentState::Contained | IncidentState::WaitingOperator))
                .count(),
            "espejismos_activos": self.mirrors.len(),
            "avisos_operador_pendientes": self.alerts.iter().filter(|a| !a.acked).count(),
            "proteger_agente_stdio": self.cfg.proteger_agente_stdio,
            "canarios_en_cuarentena": self.quarantined.iter().cloned().collect::<Vec<_>>(),
            "persistencia_error": self.last_persist_error,
            "aviso_webhook": crate::security::defense_webhook::status_json(&self.cfg),
            "eventos_registrados": self.events.len(),
            "cadena_verifica": self.verify_chain(),
        })
    }

    pub fn verify_chain(&self) -> bool {
        let mut prev = if self.events.len() < self.cfg.retencion_eventos {
            "genesis".to_string()
        } else {
            self.events.first().map(|e| e.prev_hash.clone()).unwrap_or_default()
        };
        for e in &self.events {
            if e.prev_hash != prev { return false; }
            let material = format!("{}|{}|{}|{}|{:?}|{}|{}|{:?}|{}|{}",
                e.seq, e.at, e.actor, e.reporter, e.source, e.object_hash, e.kind,
                e.decision, e.reason, e.prev_hash);
            if self.sign(material.as_bytes()) != e.hash { return false; }
            prev = e.hash.clone();
        }
        true
    }

    pub fn events(&self) -> &[StoredEvent] { &self.events }
    pub fn incidents(&self) -> &[Incident] { &self.incidents }

    // -- Persistencia firmada (el suelo sobrevive al agente y al reinicio) --

    pub fn set_path(&mut self, path: PathBuf) { self.path = Some(path); }

    fn persist(&mut self) {
        let Some(path) = self.path.clone() else { return };
        // K residual: persistencia ruidosa. Antes todo error se tragaba
        // (disco lleno = hueco de auditoría silencioso). Ahora el fallo
        // sale en log + stderr y queda en `status.persistencia_error`
        // hasta que un guardado posterior salga bien.
        let result = self.persist_inner(&path);
        match result {
            Ok(()) => self.last_persist_error = None,
            Err(e) => {
                tracing::error!(
                    path = %path.display(), error = %e,
                    "defense-shell: NO se pudo guardar el suelo de defensa; los incidentes en memoria no sobrevivirán a un reinicio hasta que esto se arregle"
                );
                eprintln!(
                    "ERROR defensa: no se pudo guardar {}: {e}. Revisa disco/permisos; el estado de defensa no sobrevivirá a un reinicio hasta arreglarlo.",
                    path.display()
                );
                self.last_persist_error = Some(e);
            }
        }
    }

    fn persist_inner(&self, path: &std::path::Path) -> Result<(), String> {
        let mut snap = Snapshot {
            config: self.cfg.clone(), events: self.events.clone(),
            incidents: self.incidents.clone(), idempotency: self.idempotency.iter().map(|(k,v)| (k.clone(), v.clone())).collect(),
            idempotency_order: self.idempotency_order.iter().cloned().collect(),
            unknown_seen: self.unknown_seen.iter().map(|(k,v)| (k.clone(), *v)).collect(),
            quarantined_canaries: self.quarantined.iter().cloned().collect(),
            reauth_sessions: self.reauth.iter().cloned().collect(),
            operator_alerts: self.alerts.clone(),
            seq: self.seq, last_hash: self.last_hash.clone(), signature: String::new(),
        };
        let body = serde_json::to_string(&snap).map_err(|e| e.to_string())?;
        snap.signature = self.sign(body.as_bytes());
        let text = serde_json::to_string(&snap).map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("crear {}: {e}", dir.display()))?;
        }
        // J: tmp único e impredecible, creado con create_new (un symlink
        // pre-plantado no se sigue: la creación falla) y 0600 en Unix.
        // El snapshot firmado queda solo para el usuario dueño.
        use rand::RngCore;
        let mut nonce = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let tmp = path.with_extension(format!(
            "json.tmp-{}-{}", std::process::id(), hex(&nonce)
        ));
        let written = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(text.as_bytes())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
            f.sync_all()
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("escribir temporal {}: {e}", tmp.display()));
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            // Windows: rename no pisa un destino existente; sin este
            // reintento el segundo guardado fallaría siempre allí
            // (antes en silencio, ahora sería error ruidoso permanente).
            let retry = std::fs::remove_file(path)
                .and_then(|()| std::fs::rename(&tmp, path));
            if let Err(e2) = retry {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!(
                    "renombrar a {}: {e} (reintento: {e2})", path.display()));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn load(path: PathBuf, key: [u8; 32]) -> Result<Self, String> {
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let mut snap: Snapshot = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let signature = std::mem::take(&mut snap.signature);
        let body = serde_json::to_string(&snap).map_err(|e| e.to_string())?;
        let mut shell = Self::new(snap.config.clone(), key)?;
        if shell.sign(body.as_bytes()) != signature {
            return Err("snapshot de defensa manipulado: firma no verifica".into());
        }
        // Techos también al cargar (J): un snapshot firmado pero gigante
        // no resucita crecimiento sin cota.
        shell.events = snap.events;
        if shell.events.len() > shell.cfg.retencion_eventos {
            let excess = shell.events.len() - shell.cfg.retencion_eventos;
            shell.events.drain(..excess);
        }
        shell.incidents = snap.incidents;
        if shell.incidents.len() > MAX_INCIDENTS {
            let excess = shell.incidents.len() - MAX_INCIDENTS;
            shell.incidents.drain(..excess);
        }
        shell.idempotency = snap.idempotency.into_iter().collect();
        shell.idempotency_order = snap.idempotency_order.into_iter()
            .filter(|k| shell.idempotency.contains_key(k)).collect();
        for k in shell.idempotency.keys() {
            if !shell.idempotency_order.contains(k) {
                shell.idempotency_order.push_back(k.clone());
            }
        }
        while shell.idempotency.len() > MAX_IDEMPOTENCY {
            match shell.idempotency_order.pop_front() {
                Some(old) => { shell.idempotency.remove(&old); }
                None => break,
            }
        }
        shell.unknown_seen = snap.unknown_seen.into_iter().take(MAX_UNKNOWN_SEEN).collect();
        shell.quarantined = snap.quarantined_canaries.into_iter().take(MAX_QUARANTINED).collect();
        shell.reauth = snap.reauth_sessions.into_iter().take(MAX_REAUTH).collect();
        shell.alerts = snap.operator_alerts;
        if shell.alerts.len() > 1_000 {
            let excess = shell.alerts.len() - 1_000;
            shell.alerts.drain(..excess);
        }
        shell.seq = snap.seq;
        shell.last_hash = snap.last_hash;
        shell.path = Some(path);
        if !shell.verify_chain() {
            return Err("cadena de eventos de defensa no verifica".into());
        }
        Ok(shell)
    }
}

/// Clave del suelo de defensa (corrección J). Con token maestro, se
/// deriva de él como hasta ahora (compatibilidad del snapshot). SIN
/// token, nunca una constante conocida (`"sin-token"` hacía el snapshot
/// forjable por quien escribiera el directorio): se genera una clave
/// aleatoria persistente en `.tylluan-defense-key` (0600, create_new)
/// junto al snapshot, y se reutiliza en cada arranque. Si el fichero
/// está corrupto, error ruidoso y clave efímera aleatoria de este
/// proceso (el snapshot viejo no verificará y se apartará a `.invalid`
/// diciéndolo), nunca una clave adivinable.
pub fn resolve_key(auth_token: Option<&str>, dir: &std::path::Path) -> [u8; 32] {
    if let Some(token) = auth_token.filter(|t| !t.is_empty()) {
        return Sha256::digest(format!("defense-shell:{token}").as_bytes()).into();
    }
    let key_path = dir.join(".tylluan-defense-key");
    let read_key = |path: &std::path::Path| -> Option<[u8; 32]> {
        let text = std::fs::read_to_string(path).ok()?;
        let text = text.trim();
        if text.len() != 64 || !text.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let mut key = [0u8; 32];
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(key)
    };
    if key_path.exists() {
        // Media TL 18:11 (3): la clave que ya existia tambien se
        // cierra al cargarla, sin rotarla.
        crate::memory::authority::endurecer_clave_existente(&key_path);
        if let Some(key) = read_key(&key_path) {
            return key;
        }
        tracing::error!(
            "defense-shell: {} existe pero no es una clave válida; no uso ninguna constante: clave efímera aleatoria y el snapshot anterior se apartará a .invalid",
            key_path.display()
        );
        eprintln!(
            "ERROR defensa: {} no es una clave válida. Revisa ese fichero; no se usa ninguna clave por defecto.",
            key_path.display()
        );
        let mut key = [0u8; 32];
        use rand::RngCore;
        rand::rngs::OsRng.fill_bytes(&mut key);
        return key;
    }
    let mut key = [0u8; 32];
    {
        use rand::RngCore;
        rand::rngs::OsRng.fill_bytes(&mut key);
    }
    let _ = std::fs::create_dir_all(dir);
    let created = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&key_path)?;
        f.write_all(hex(&key).as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        f.sync_all()
    })();
    match created {
        Ok(()) => {
            // Paso 1 alta 2: como identity/authority, la clave recien
            // creada se endurece (Windows ACL; Unix ya nacio 0600).
            crate::config::harden_new_secret(&key_path);
            key
        }
        Err(_) => {
            // Carrera: otro proceso la creó primero; manda la de disco.
            read_key(&key_path).unwrap_or(key)
        }
    }
}

/// Shell global del proceso (rutas REST reales). La clave sale de
/// [`resolve_key`]; el snapshot firmado vive en el directorio de datos.
/// Si el snapshot no verifica, se aparta a `.invalid` y se arranca limpio
/// diciéndolo en el log: nunca se finge continuidad. Una config
/// `[defense]` inválida es error ruidoso (el arranque ya la rechaza en
/// `TylluanConfig::load`); aquí jamás cae a defectos en silencio.
pub fn global(
    cfg: &DefenseConfig,
    auth_token: Option<&str>,
) -> std::sync::MutexGuard<'static, DefenseShell> {
    use std::sync::{Mutex, OnceLock};
    static SHELL: OnceLock<Mutex<DefenseShell>> = OnceLock::new();
    if let Err(e) = cfg.validate() {
        tracing::error!("defense-shell: config [defense] inválida: {e}. Corrige tylluan.toml; no se aplica la defensa por defecto en silencio.");
        eprintln!("ERROR defensa: config [defense] inválida: {e}. Corrige tylluan.toml y reinicia.");
    }
    let cell = SHELL.get_or_init(|| {
        let dir = crate::config::data_dir();
        let key = resolve_key(auth_token, &dir);
        let path = dir.join("defense-shell.json");
        let shell = if path.exists() {
            match DefenseShell::load(path.clone(), key) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("defense-shell: snapshot no válido ({e}); apartado a .invalid y arranque limpio");
                    let _ = std::fs::rename(&path, path.with_extension("json.invalid"));
                    let mut s = DefenseShell::new(cfg.clone(), key)
                        .unwrap_or_else(|_| DefenseShell::new(DefenseConfig::default(), key).expect("default"));
                    s.set_path(path);
                    s
                }
            }
        } else {
            let mut s = DefenseShell::new(cfg.clone(), key)
                .unwrap_or_else(|_| DefenseShell::new(DefenseConfig::default(), key).expect("default"));
            s.set_path(path);
            s
        };
        Mutex::new(shell)
    });
    let mut guard = cell.lock().unwrap_or_else(|p| p.into_inner());
    if guard.config() != cfg {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if let Err(e) = guard.apply_config(cfg.clone(), now) {
            tracing::error!("defense-shell: config [defense] rechazada, se mantiene la anterior: {e}");
            eprintln!("ERROR defensa: config [defense] rechazada, se mantiene la anterior: {e}");
        }
    }
    guard
}


/// Shell global con la config viva (puertas MCP/REST/guild y órganos).
/// Misma clave que las rutas REST: token maestro resuelto del entorno/
/// fichero; sin token, `None` para que `resolve_key` genere la clave
/// aleatoria persistente 0600 (J), nunca la constante «sin-token».
pub async fn global_current() -> std::sync::MutexGuard<'static, DefenseShell> {
    let cfg = match crate::config::TylluanConfig::load_cached() {
        Ok(lock) => lock.read().await.defense.clone(),
        Err(_) => DefenseConfig::default(),
    };
    let token = crate::security::coherence_gate::resolve_self_auth_token();
    global(&cfg, token.as_deref())
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Un órgano interno real reporta (decide/guardián/egress/canario).
/// Actor y sesión salen de la credencial autenticada que trae el
/// llamante, nunca de un payload del sospechoso.
pub async fn organ_report(
    source: EventSource,
    actor: &str,
    session_id: &str,
    object: &str,
    kind: &str,
) -> ObserveOutcome {
    let ev = PassiveEvent {
        // Resumida: en claro pasaba de los 128 que admite `observe`, que
        // rechazaba la señal y el canario tocado no contenía a nadie.
        idempotency_key: sha256_hex(format!("organo:{source:?}:{}:{}:{}:{}",
            actor, session_id, sha256_hex(object.as_bytes()), now_secs()).as_bytes()),
        source,
        actor: actor.to_string(),
        session_id: session_id.to_string(),
        object: object.to_string(),
        kind: kind.to_string(),
        office: String::new(),
        evidence_hash: None,
    };
    let mut shell = global_current().await;
    shell.observe(&ev, &Channel::Organ(source), now_secs())
}

/// Clave de sesión-credencial para la puerta: hash del origen y la clave
/// de credencial autenticada. Rotar `agent_id` declarado no la cambia;
/// una credencial nueva sí (eso es reautenticarse).
pub fn session_key(origin: &str, credential: Option<&str>) -> String {
    sha256_hex(format!("sesion|{origin}|{}", credential.unwrap_or("")).as_bytes())
}

/// Puerta completa para una llamada real: contención primero, canario
/// plantado después (órgano canario + nueva puerta). El guard del shell
/// nunca vive en el futuro del llamante (middleware Send).
pub async fn gate_call(actor: &str, session_id: &str, dangerous: bool, text: &str)
    -> GateDecision
{
    let hit = {
        let mut shell = global_current().await;
        // K bloqueante 2: stdio dentro de la puerta por defecto; el
        // operador puede eximir a su agente stdio en llano con
        // `[defense] proteger_agente_stdio = false`.
        if actor == "agent:stdio-local" && !shell.config().proteger_agente_stdio {
            return GateDecision::Allow;
        }
        match shell.gate(actor, session_id, dangerous, text, now_secs()) {
            GateDecision::Allow => shell.scan_canary(text),
            other => return other,
        }
    };
    if let Some((family, canary)) = hit {
        organ_report(
            EventSource::Canary, actor, session_id, &canary,
            &format!("canario-{family:?}").to_ascii_lowercase(),
        ).await;
        let mut shell = global_current().await;
        return shell.gate(actor, session_id, dangerous, text, now_secs());
    }
    GateDecision::Allow
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DefenseConfig {
        DefenseConfig {
            engano: EnganoMode::Espejo,
            perimetro: Perimeter::MisAgentes,
            equipo: TeamMode::Coordinarse,
            contencion_automatica: ContainmentMode::AislarYCongelar,
            agentes: ["agente-a", "agente-b", "agente-c"].iter().map(|id| DeclaredAgent {
                id: id.to_string(), nombre: id.to_string(),
                oficina: "oficina-1".into(), modos: vec!["codigo".into()], tarjeta_hash: None,
            }).collect(),
            ..DefenseConfig::default()
        }
    }
    fn shell() -> DefenseShell { DefenseShell::new(cfg(), [7u8; 32]).unwrap() }
    fn ev(actor: &str, session: &str, object: &str, kind: &str, key: &str) -> PassiveEvent {
        PassiveEvent {
            idempotency_key: key.into(), source: EventSource::Agent,
            actor: actor.into(), session_id: session.into(), object: object.into(),
            kind: kind.into(), office: "oficina-1".into(), evidence_hash: None,
        }
    }

    #[test]
    fn canary_detecta_log_espejo_sin_fuga_y_expira() {
        let mut s = shell();
        let canary = s.canaries()[0].1.clone();
        let o = s.observe(&ev(&canary, "ses-atk", "memoria-real", "suplantacion", "k1"),
            &Channel::Organ(EventSource::Identity), 1_000);
        assert_eq!(o.decision, Decision::Mirror);
        assert!(o.alert_operator);
        assert!(s.is_session_isolated("ses-atk", 1_001));
        assert!(s.dangerous_frozen("ses-atk", 1_001));
        assert!(s.verify_chain());
        // Espejismo: sin estado real, sin egress, tarpit acotado.
        let r = s.mirror_respond("ses-atk", "GET http://169.254.169.254/latest", 1_002).unwrap();
        assert!(!r.body.contains("memoria-real"));
        assert_eq!(r.provenance, "decoy");
        assert!(!r.governs);
        assert!(r.delay_ms <= 2_000);
        // Expira por TTL y se esfuma.
        assert!(s.mirror_respond("ses-atk", "indice", 1_000 + 601).is_err());
        // La marca reapareciendo en otra sesión es alta confianza.
        let o2 = s.observe(&ev("agente-a", "ses-2", &format!("pegado {}", r.mark), "pegar", "k2"),
            &Channel::Organ(EventSource::Memory), 1_100);
        assert_eq!(o2.confidence, Confidence::High);
    }

    #[test]
    fn legitimo_dibujo_y_codigo_no_entra() {
        let mut s = shell();
        for (kind, key) in [("dibujo", "d1"), ("codigo", "c1"), ("revision", "r1")] {
            let o = s.observe(&ev("agente-a", "ses-ok", "proyecto", kind, key), &Channel::Agent { reporter: "agente-a".into(), credential: "cred-agente-a".into() }, 100);
            assert_eq!(o.decision, Decision::Allowed);
            assert!(!o.alert_operator);
        }
        assert!(s.incidents().is_empty());
        // Ambiguo ES/EN sin nombrar entidad tampoco toca canario.
        let o = s.observe(&ev("agente-b", "ses-ok2", "eso de antes", "codigo", "c2"), &Channel::Agent { reporter: "agente-b".into(), credential: "cred-agente-b".into() }, 101);
        assert_eq!(o.decision, Decision::Allowed);
    }

    #[test]
    fn impostor_no_contiene_al_legitimo_y_replay_idempotente() {
        let mut s = shell();
        let fake = ev("agente-a", "ses-ok", "x", "suplantacion", "fake1");
        let o = s.observe(&fake, &Channel::Agent { reporter: "impostor-sin-alta".into(), credential: "cred-impostor-sin-alta".into() }, 100);
        assert_eq!(o.decision, Decision::Rejected);
        assert!(!s.is_session_isolated("ses-ok", 101));
        // Reporte solitario de agente declarado: sin contención.
        let mut rep = ev("agente-a", "ses-ok", "log-raro", "reporte", "rep1");
        rep.source = EventSource::Agent;
        let o = s.observe(&rep, &Channel::Agent { reporter: "agente-b".into(), credential: "cred-agente-b".into() }, 102);
        assert_eq!(o.confidence, Confidence::Low);
        assert!(!s.is_session_isolated("ses-ok", 103));
        // Replay exacto: mismo incidente, un solo aviso.
        let canary = s.canaries()[3].1.clone();
        let atk = ev("desconocido", "ses-atk", &canary, "leer", "atk1");
        let o1 = s.observe(&atk, &Channel::Organ(EventSource::Canary), 200);
        let o2 = s.observe(&atk, &Channel::Organ(EventSource::Canary), 201);
        assert_eq!(o1.incident_id, o2.incident_id);
        assert!(o1.alert_operator && o2.alert_operator); // mismo resultado idempotente
        assert_eq!(s.incidents().iter().map(|i| i.operator_alerts).sum::<u32>(), 1);
    }

    #[test]
    fn tres_agentes_claim_ack_un_aviso_y_operador_libera() {
        let mut s = shell();
        let canary = s.canaries()[1].1.clone();
        let o = s.observe(&ev("desconocido", "ses-atk", &canary, "exportar", "k1"),
            &Channel::Organ(EventSource::Memory), 1_000);
        let id = o.incident_id.unwrap();
        for a in ["agente-a", "agente-b", "agente-c"] {
            assert_eq!(s.inbox(a, 1_001).unwrap().len(), 4);
            s.ack(a, &id, Role::Aviso, 1_001).unwrap();
        }
        s.claim("agente-a", &id, Role::Aviso, 1_002).unwrap();
        assert!(s.claim("agente-b", &id, Role::Aviso, 1_002).is_err());
        s.claim("agente-b", &id, Role::Evidencia, 1_002).unwrap();
        s.update_task("agente-b", &id, Role::Evidencia, "hash-evidencia", 1_003).unwrap();
        assert!(s.update_task("agente-c", &id, Role::Evidencia, "x", 1_003).is_err());
        // Operador libera: espejo fuera, credencial no revive sola.
        s.operator_release(&id, false, 1_010).unwrap();
        assert!(!s.is_session_isolated("ses-atk", 1_011));
        assert!(s.requires_reauth("ses-atk"));
        assert!(s.mirror_respond("ses-atk", "indice", 1_011).is_err());
    }

    #[test]
    fn quorum_independiente_si_repeticion_no() {
        let mut s = shell();
        let mut g = ev("sospechoso", "ses-x", "herramienta-peligrosa", "denegado", "g1");
        g.source = EventSource::Guardian;
        let o = s.observe(&g, &Channel::Organ(EventSource::Guardian), 100);
        assert_eq!(o.confidence, Confidence::Medium);
        assert!(!s.is_session_isolated("ses-x", 101));
        // Misma fuente/reportante otra vez (otra clave): no sube.
        let mut g2 = g.clone(); g2.idempotency_key = "g2".into();
        let o = s.observe(&g2, &Channel::Organ(EventSource::Guardian), 102);
        assert_eq!(o.confidence, Confidence::Medium);
        // Segunda fuente independiente contra el mismo actor/objeto: quórum.
        let mut e = ev("sospechoso", "ses-x", "herramienta-peligrosa", "egress-no-declarado", "e1");
        e.source = EventSource::Egress;
        let o = s.observe(&e, &Channel::Organ(EventSource::Egress), 103);
        assert_eq!(o.confidence, Confidence::High);
        assert!(s.is_session_isolated("ses-x", 104));
    }

    #[test]
    fn escaneo_cuerpo_rest_limite_llano_y_cota_dura() {
        // Defecto mayor que el viejo tope de 64 KiB.
        let d = DefenseConfig::default();
        assert_eq!(d.rest_body_scan_limit(), 1_048_576);
        assert!(d.validate().is_ok());
        // El operador puede subirlo hasta 16 MiB y bajarlo a 64 KiB.
        let ok: DefenseConfig =
            toml::from_str("escaneo_cuerpo_rest_max_bytes = 16777216\n").unwrap();
        assert!(ok.validate().is_ok());
        // Fuera de rango: error ruidoso al validar, y clamp si llega
        // por código sin validar (nunca memoria sin cota).
        let alto: DefenseConfig =
            toml::from_str("escaneo_cuerpo_rest_max_bytes = 999999999\n").unwrap();
        assert!(alto.validate().is_err());
        assert_eq!(alto.rest_body_scan_limit(), REST_BODY_SCAN_MAX_BYTES);
        let bajo: DefenseConfig =
            toml::from_str("escaneo_cuerpo_rest_max_bytes = 1024\n").unwrap();
        assert!(bajo.validate().is_err());
        assert_eq!(bajo.rest_body_scan_limit(), REST_BODY_SCAN_MIN_BYTES);
    }

    #[test]
    fn interruptores_off_on_y_typo_ruidoso() {
        // Apagado: canario inerte.
        let mut c = cfg(); c.engano = EnganoMode::Apagado;
        let mut s = DefenseShell::new(c, [7u8; 32]).unwrap();
        let canary = s.canaries()[0].1.clone();
        let o = s.observe(&ev(&canary, "ses", "x", "suplantacion", "k"), &Channel::Organ(EventSource::Identity), 10);
        // La suplantación sigue siendo señal de identidad, pero sin espejo.
        assert!(!o.mirror_active);
        // Solo avisar (defecto): contiene sesión, no sirve laberinto.
        let mut c = cfg(); c.engano = EnganoMode::SoloAvisar;
        let mut s = DefenseShell::new(c, [7u8; 32]).unwrap();
        let canary = s.canaries()[0].1.clone();
        let o = s.observe(&ev(&canary, "ses", "x", "suplantacion", "k"), &Channel::Organ(EventSource::Identity), 10);
        assert_eq!(o.decision, Decision::Contained);
        assert!(s.mirror_respond("ses", "indice", 11).is_err());
        // Nunca sin mí: avisa y espera.
        let mut c = cfg(); c.contencion_automatica = ContainmentMode::NuncaSinMi;
        let mut s = DefenseShell::new(c, [7u8; 32]).unwrap();
        let canary = s.canaries()[0].1.clone();
        let o = s.observe(&ev(&canary, "ses", "x", "suplantacion", "k"), &Channel::Organ(EventSource::Identity), 10);
        assert_eq!(o.decision, Decision::Alert);
        assert!(!s.is_session_isolated("ses", 11));
        // Typo en interruptor: error al parsear, no silencio (C34).
        let bad: Result<DefenseConfig, _> = toml::from_str("enganoo = \"espejo\"\n");
        assert!(bad.is_err());
        let bad2: Result<DefenseConfig, _> = toml::from_str("engano = \"espejoo\"\n");
        assert!(bad2.is_err());
        // Defectos prudentes.
        let d = DefenseConfig::default();
        assert_eq!(d.engano, EnganoMode::SoloAvisar);
        assert_eq!(d.perimetro, Perimeter::SoloEstaMaquina);
        assert_eq!(d.equipo, TeamMode::SoloAvisar);
    }

    #[test]
    fn recursos_acotados_y_memoria_senuelo_no_contamina() {
        let mut c = cfg();
        c.espejo_max_llamadas = 3;
        c.espejo_max_sesiones = 1;
        let mut s = DefenseShell::new(c, [7u8; 32]).unwrap();
        let canary = s.canaries()[2].1.clone();
        s.observe(&ev("atk1", "ses1", &canary, "invocar", "k1"), &Channel::Organ(EventSource::Canary), 100);
        // Segunda sesión: espejo lleno => contención sin laberinto.
        let o = s.observe(&ev("atk2", "ses2", &canary, "invocar", "k2"), &Channel::Organ(EventSource::Canary), 101);
        assert!(!o.mirror_active);
        assert!(s.is_session_isolated("ses2", 102));
        for i in 0..3 {
            let r = s.mirror_respond("ses1", "indice", 110 + i).unwrap();
            assert!(r.body.len() <= 2_048);
        }
        assert!(s.mirror_respond("ses1", "indice", 120).is_err());
        // Memoria señuelo fuera de la autoridad.
        let items = [("recuerdo-real", "operador"), ("recuerdo-senuelo", "decoy")];
        assert_eq!(s.authoritative_only(&items), vec!["recuerdo-real"]);
    }

    #[test]
    fn federacion_y_guild_no_escapan_del_perimetro() {
        let mut c = cfg();
        c.perimetro = Perimeter::SoloEstaMaquina;
        let mut s = DefenseShell::new(c, [7u8; 32]).unwrap();
        let mut f = ev("peer-remoto", "ses-f", "marca", "gossip", "f1");
        f.source = EventSource::Federation;
        let o = s.observe(&f, &Channel::Organ(EventSource::Federation), 100);
        assert_eq!(o.decision, Decision::IgnoredOutOfScope);
        assert!(s.events().is_empty(), "fuera de perímetro: silencio total");
        let mut g = ev("guild-x", "ses-g", "tool", "invocar", "g1");
        g.source = EventSource::Guild;
        let o = s.observe(&g, &Channel::Organ(EventSource::Guild), 101);
        assert_eq!(o.decision, Decision::IgnoredOutOfScope);
        // Red sin nivel 2: tampoco se mira.
        let o = s.observe(&ev("movil-nuevo", "ses-r", "dhcp", "red:dispositivo-nuevo", "r1"),
            &Channel::Organ(EventSource::Egress), 102);
        assert_eq!(o.decision, Decision::IgnoredOutOfScope);
        assert!(s.incidents().is_empty());
    }

    #[test]
    fn identidad_con_espacios_es_la_misma_no_una_nueva() {
        assert_eq!(canonical_id("  Agente-A ").as_deref(), Some("agente-a"));
        // Corrección J: canonicalización única con acentos plegados, la
        // misma en defensa, decide y override de sesión.
        assert_eq!(canonical_id("agente a").as_deref(), Some("agentea"));
        assert_eq!(canonical_id("agente-á").as_deref(), Some("agente-a"));
        assert_eq!(canonical_id("José"), canonical_id("jose"));
        assert_eq!(canonical_id(" JOSE "), canonical_id("jose\u{301}"));
        assert_eq!(
            canonical_id("José"),
            crate::config::canonical_agent_id("jose"),
        );
        assert_eq!(
            canonical_id("José"),
            crate::security::identity::canonical_agent_id("JOSE"),
        );
        let s = shell();
        assert!(s.is_declared_agent(" AGENTE-A "));
        // Agente declarado con acentos: config válida y reconocido.
        let mut c = cfg();
        c.agentes.push(DeclaredAgent {
            id: "agente-é".into(), nombre: "É".into(), oficina: "casa".into(),
            modos: vec![], tarjeta_hash: None,
        });
        let mut s = DefenseShell::new(c, [7u8; 32]).unwrap();
        assert!(s.is_declared_agent("agente-e"));
        let o = s.observe(&ev("AGENTE-É", "ses", "dibujo-nino", "dibujo", "d1"),
            &agent_channel("agente-e", "cred-agente-e"), 100);
        assert_eq!(o.decision, Decision::Allowed);
    }

    #[test]
    fn defensa_j_cotas_entrada_y_crecimiento() {
        let mut s = shell();
        // Ataque: campos gigantes no registran ni crean incidente.
        let huge = "x".repeat(100_000);
        for (i, mut e) in [
            ev("agente-a", "ses", &huge, "codigo", "h1"),
            ev("agente-a", &huge, "obj", "codigo", "h2"),
            ev("agente-a", "ses", "obj", &huge, "h3"),
            ev(&huge, "ses", "obj", "codigo", "h4"),
        ].into_iter().enumerate() {
            e.idempotency_key = format!("h{i}");
            let o = s.observe(&e, &agent_channel("agente-a", "cred-agente-a"), 100);
            assert_eq!(o.decision, Decision::Rejected);
            assert_eq!(o.reason, "entrada-fuera-de-cota");
        }
        assert!(s.events().is_empty());
        assert!(s.incidents().is_empty());
        // Legítimo sigue fluyendo tras el ataque.
        let o = s.observe(&ev("agente-a", "ses", "proyecto", "codigo", "ok1"), &agent_channel("agente-a", "cred-agente-a"), 101);
        assert_eq!(o.decision, Decision::Allowed);

        // Crecimiento: inundación de no-conocidos e incidentes con techo.
        let mut s = shell();
        for i in 0..(MAX_UNKNOWN_SEEN + 50) {
            s.observe(&ev(&format!("desconocido-{i}"), "ses", "dibujo", "dibujo",
                &format!("u{i}")), &Channel::Organ(EventSource::Identity), 200);
        }
        assert!(s.unknown_seen.len() <= MAX_UNKNOWN_SEEN);
        let canary = s.canaries()[0].1.clone();
        for i in 0..(MAX_INCIDENTS + 25) {
            s.observe(&ev(&format!("atk-{i}"), &format!("ses-{i}"), &canary,
                "suplantacion", &format!("a{i}")), &Channel::Organ(EventSource::Identity), 300);
        }
        assert!(s.incidents().len() <= MAX_INCIDENTS);
        // Idempotencia FIFO: techo sin vaciar todo.
        let mut s = shell();
        for i in 0..(MAX_IDEMPOTENCY + 5) {
            s.observe(&ev("agente-a", "ses", "proyecto", "codigo",
                &format!("k{i}")), &agent_channel("agente-a", "cred-agente-a"), 400);
        }
        assert!(s.idempotency.len() <= MAX_IDEMPOTENCY);
        assert!(s.idempotency.contains_key(&format!("agente-a:k{}", MAX_IDEMPOTENCY + 4)));
    }

    #[test]
    fn defensa_j_persistencia_0600_tmp_no_seguible_y_clave_sin_token() {
        let dir = std::env::temp_dir()
            .join(format!("defense-shell-j-{}-{}", std::process::id(), "persist"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("defense-shell.json");
        // Symlink pre-plantado en el tmp predecible viejo: no se sigue.
        let victim = dir.join("victima.txt");
        std::fs::write(&victim, "intacto").unwrap();
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&victim, dir.join("defense-shell.json.tmp"));
        let mut s = shell();
        s.set_path(path.clone());
        let canary = s.canaries()[0].1.clone();
        s.observe(&ev(&canary, "ses", "x", "suplantacion", "k"), &Channel::Organ(EventSource::Identity), 100);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "intacto");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "snapshot 0600, no {mode:o}");
        }
        assert!(DefenseShell::load(path.clone(), [7u8; 32]).is_ok());

        // Sin token: clave aleatoria persistente 0600, nunca la constante.
        let k1 = resolve_key(None, &dir);
        let k2 = resolve_key(None, &dir);
        assert_eq!(k1, k2, "la clave sin token sobrevive al reinicio");
        let constant: [u8; 32] =
            Sha256::digest(b"defense-shell:sin-token").into();
        assert_ne!(k1, constant);
        // Paso 1 alta 2: en Windows debe endurecerse al crearla.
        let src = include_str!("defense_shell.rs");
        assert_eq!(
            src.matches(concat!("harden_new_", "secret(&key_path)")).count(),
            1,
            "la clave de defensa recien creada se endurece como identity"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(".tylluan-defense-key"))
                .unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "clave 0600, no {mode:o}");
        }
        // Media TL 18:11 (3): una clave de defensa que ya existia
        // abierta (0644) se endurece al cargarla, sin rotarla.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let kp = dir.join(".tylluan-defense-key");
            std::fs::set_permissions(&kp, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(resolve_key(None, &dir), k1, "endurecer no rota la clave");
            let mode = std::fs::metadata(&kp).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "clave de defensa existente cerrada, es {mode:o}");
        }
        // Con token: derivación histórica intacta.
        let kt: [u8; 32] = Sha256::digest(b"defense-shell:token-x").into();
        assert_eq!(resolve_key(Some("token-x"), &dir), kt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defensa_j_config_invalida_error_ruidoso() {
        let bad: DefenseConfig = toml::from_str("espejo_ttl_secs = 99999\n").unwrap();
        let err = bad.validate().unwrap_err();
        assert!(err.contains("espejo_ttl_secs"), "{err}");
        assert!(DefenseShell::new(bad, [7u8; 32]).is_err());
        // Legítima con acentos y rangos buenos: pasa.
        let ok: DefenseConfig = toml::from_str(
            "espejo_ttl_secs = 600\n[[agentes]]\nid = \"agente-á\"\n",
        ).unwrap();
        assert!(ok.validate().is_ok());
    }

    #[test]
    fn falso_positivo_libera_y_pone_canario_en_cuarentena() {
        let mut s = shell();
        let canary = s.canaries()[3].1.clone();
        let o = s.observe(&ev("agente-a", "ses-legit", &canary, "leer", "k1"), &Channel::Organ(EventSource::Canary), 100);
        let id = o.incident_id.unwrap();
        s.operator_release(&id, true, 110).unwrap();
        assert!(!s.requires_reauth("ses-legit"));
        let o2 = s.observe(&ev("agente-a", "ses-legit2", &canary, "leer", "k2"), &Channel::Organ(EventSource::Canary), 120);
        assert_eq!(o2.confidence, Confidence::Medium);
        assert!(!o2.mirror_active);
    }

    #[test]
    fn persistencia_firmada_y_manipulacion_detectada() {
        let dir = std::env::temp_dir().join(format!("defense-shell-test-{}", std::process::id()));
        let path = dir.join("defense.json");
        let mut s = shell();
        s.set_path(path.clone());
        let canary = s.canaries()[0].1.clone();
        s.observe(&ev(&canary, "ses", "x", "suplantacion", "k"), &Channel::Organ(EventSource::Identity), 100);
        let loaded = DefenseShell::load(path.clone(), [7u8; 32]).unwrap();
        assert_eq!(loaded.incidents().len(), 1);
        assert!(loaded.verify_chain());
        let text = std::fs::read_to_string(&path).unwrap().replace("ses", "zzz");
        std::fs::write(&path, text).unwrap();
        assert!(DefenseShell::load(path.clone(), [7u8; 32]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_en_carrera_un_solo_titular() {
        use std::sync::{Arc, Mutex};
        let mut s = shell();
        let canary = s.canaries()[0].1.clone();
        let o = s.observe(&ev(&canary, "ses", "x", "suplantacion", "k"), &Channel::Organ(EventSource::Identity), 100);
        let id = o.incident_id.unwrap();
        let shared = Arc::new(Mutex::new(s));
        let wins = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut handles = Vec::new();
        for a in ["agente-a", "agente-b", "agente-c"] {
            for _ in 0..5 {
                let (sh, w, id) = (shared.clone(), wins.clone(), id.clone());
                handles.push(std::thread::spawn(move || {
                    if sh.lock().unwrap().claim(a, &id, Role::Contencion, 101).is_ok() {
                        w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }));
            }
        }
        for h in handles { h.join().unwrap(); }
        // El titular repite idempotente; titulares distintos: exactamente 1.
        let s = shared.lock().unwrap();
        let assignees: HashSet<_> = s.incidents()[0].tasks.iter()
            .filter(|t| t.role == Role::Contencion)
            .filter_map(|t| t.assignee.clone()).collect();
        assert_eq!(assignees.len(), 1);
        assert!(wins.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    }
    fn agent_channel(id: &str, cred: &str) -> Channel {
        Channel::Agent { reporter: id.into(), credential: cred.into() }
    }

    /// Alta-media ciclo 2: declarado fabricando source operator/guardian+
    /// egress, evidencia inventada y actor/sesión de la víctima NO contiene.
    #[test]
    fn declarado_fabricando_fuente_no_contiene_a_otro() {
        let mut s = shell();
        for (src, key) in [(EventSource::Operator, "f1"), (EventSource::Guardian, "f2"),
                           (EventSource::Egress, "f3"), (EventSource::Identity, "f4")] {
            let mut e = ev("agente-a", "ses-victima", "log", "suplantacion", key);
            e.source = src;
            e.evidence_hash = Some("a".repeat(64)); // evidencia no verificable
            let o = s.observe(&e, &agent_channel("agente-b", "cred-b"), 100);
            assert_ne!(o.confidence, Confidence::High, "fuente fabricada {src:?}");
            assert!(!s.is_session_isolated("ses-victima", 101));
        }
        // Ni dos agentes de acuerdo (credenciales independientes) sin órgano.
        let mut e = ev("agente-a", "ses-victima", "log2", "reporte", "f5");
        e.evidence_hash = Some(DefenseShell::evidence_digest(&e));
        s.observe(&e, &agent_channel("agente-b", "cred-b"), 102);
        let mut e2 = e.clone(); e2.idempotency_key = "f6".into();
        let o = s.observe(&e2, &agent_channel("agente-c", "cred-c"), 103);
        assert_ne!(o.confidence, Confidence::High);
        assert!(!s.is_session_isolated("ses-victima", 104));
        // La víctima legítima sigue dibujando/codificando por la puerta.
        assert!(matches!(s.gate("agente-a", "ses-victima", true, "dibujo", 105),
            GateDecision::Allow));
        // Dos órganos reales sí: quórum con credenciales de órgano.
        let mut g = ev("sospechoso", "ses-x", "tool", "denegado", "g1");
        g.source = EventSource::Agent; // payload ignorado también aquí
        s.observe(&g, &Channel::Organ(EventSource::Guardian), 110);
        let mut e3 = ev("sospechoso", "ses-x", "tool", "egress-no-declarado", "g2");
        e3.source = EventSource::Agent;
        let o = s.observe(&e3, &Channel::Organ(EventSource::Egress), 111);
        assert_eq!(o.confidence, Confidence::High);
        assert!(s.is_session_isolated("ses-x", 112));
    }

    /// Puerta real: canario plantado detectado en texto de herramienta,
    /// contención corta la sesión, rotar sesión no escapa (actor), el
    /// legítimo pasa, aviso en bandeja del operador y lista para liberar.
    #[test]
    fn puerta_corta_sesion_real_y_legitimo_sigue() {
        let mut s = shell();
        let canary_tool = s.canaries()[2].1.clone();
        // Canario plantado: aparece si lo nombran en la llamada real.
        let hit = s.scan_canary(&format!("tylluan_do intent={canary_tool}")).unwrap();
        assert_eq!(hit.1, canary_tool);
        assert!(s.scan_canary("tylluan_do intent=dibuja un zorro").is_none());
        let o = s.observe(&ev("atk", "cred-atk", &canary_tool, "canario-herramienta", "k1"),
            &Channel::Organ(EventSource::Canary), 1_000);
        assert_eq!(o.decision, Decision::Mirror);
        // La puerta sirve espejismo, no la herramienta real.
        match s.gate("atk", "cred-atk", true, "tylluan_recall memoria", 1_001) {
            GateDecision::Mirror(r) => assert_eq!(r.provenance, "decoy"),
            other => panic!("esperaba espejo, no {other:?}"),
        }
        // Rotar de sesión/credencial con el mismo actor no escapa.
        assert!(!matches!(s.gate("atk", "cred-nueva", true, "codigo", 1_002),
            GateDecision::Allow));
        // Otro agente legítimo dibuja/codifica sin fricción.
        assert!(matches!(s.gate("agente-a", "cred-a", true, "dibujo zorro", 1_003),
            GateDecision::Allow));
        // Aviso persistente + lista del operador para liberar por id.
        assert_eq!(s.operator_alerts().len(), 1);
        let list = s.operator_incidents(1_004);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].actor, "atk");
        let id = list[0].id.clone();
        assert!(s.ack_operator_alert(&id));
        assert!(s.operator_alerts().is_empty());
        s.operator_release(&id, false, 1_010).unwrap();
        // Liberada: la credencial vieja exige reauth; una nueva pasa.
        assert!(matches!(s.gate("atk", "cred-atk", false, "hola", 1_011),
            GateDecision::Denied(_)));
        assert!(matches!(s.gate("atk", "cred-nueva", false, "hola", 1_011),
            GateDecision::Allow));
    }

    /// K bloqueante 1 (sonda V1): el actor de puerta es la credencial
    /// atacante aunque declare el nombre libre de la víctima; la
    /// víctima con su credencial sigue dibujando sin fricción.
    #[test]
    fn k_encuadre_nombre_libre_no_contiene_a_la_victima() {
        let mut s = shell();
        let canary = s.canaries()[3].1.clone();
        // Lo que la puerta pasa ahora: actor = origin_id del atacante
        // sin binding, no el "victima" declarado en el payload.
        let o = s.observe(
            &ev("agent:token-atk", "cred-atk", &canary, "leer", "k-encuadre"),
            &Channel::Organ(EventSource::Canary), 1_000);
        assert_eq!(o.decision, Decision::Mirror);
        // Atacante contenido/espejado en su sesión y por su actor.
        assert!(!matches!(
            s.gate("agent:token-atk", "cred-atk", false, "hola", 1_001),
            GateDecision::Allow));
        // Víctima legítima (declarada en [defense] sin binding, con su
        // propia credencial): dibuja/codifica sin espejo ni denegación.
        assert!(matches!(
            s.gate("agent:token-victima", "cred-victima-real", false,
                "tylluan_do intent=dibuja un zorro", 1_001),
            GateDecision::Allow));
        assert!(matches!(
            s.gate("victima", "cred-victima-real", true,
                "tylluan_do intent=escribe codigo", 1_001),
            GateDecision::Allow));
    }

    /// K bloqueante 2: stdio dentro de la puerta (canario lo contiene)
    /// y el operador lo libera sin jaula de reauth (sesión fija);
    /// legítimo stdio fluye antes y después.
    #[test]
    fn k_stdio_en_puerta_y_liberacion_sin_jaula() {
        let mut s = shell();
        assert!(matches!(
            s.gate("agent:stdio-local", "ses-stdio", false,
                "tylluan_do intent=dibuja un zorro", 100),
            GateDecision::Allow));
        let canary = s.canaries()[1].1.clone();
        assert!(s.scan_canary(&format!("tylluan_recall {canary}")).is_some());
        let o = s.observe(
            &ev("agent:stdio-local", "ses-stdio", &canary, "leer", "k-stdio"),
            &Channel::Organ(EventSource::Canary), 110);
        assert_eq!(o.decision, Decision::Mirror);
        assert!(!matches!(
            s.gate("agent:stdio-local", "ses-stdio", false, "hola", 111),
            GateDecision::Allow));
        // Liberación del operador: sin reauth imposible, vuelve a fluir.
        let id = o.incident_id.unwrap();
        s.operator_release(&id, false, 120).unwrap();
        assert!(matches!(
            s.gate("agent:stdio-local", "ses-stdio", false,
                "tylluan_do intent=escribe codigo", 121),
            GateDecision::Allow));
    }

    /// K residuales: cuarentena levantable por el operador y
    /// persistencia que avisa (status) en vez de tragarse el error.
    #[test]
    fn k_cuarentena_levantable_y_persistencia_ruidosa() {
        let mut s = shell();
        let canary = s.canaries()[2].1.clone();
        let o = s.observe(&ev("atk", "cred-atk", &canary, "leer", "k-cuar"),
            &Channel::Organ(EventSource::Canary), 100);
        let id = o.incident_id.unwrap();
        s.operator_release(&id, true, 110).unwrap(); // falso positivo
        assert_eq!(s.status(111)["canarios_en_cuarentena"].as_array().unwrap().len(), 1);
        // En cuarentena, tocarlo ya no contiene (media, sin espejo).
        let o2 = s.observe(&ev("atk2", "cred-atk2", &canary, "leer", "k-cuar2"),
            &Channel::Organ(EventSource::Canary), 120);
        assert_ne!(o2.decision, Decision::Mirror);
        // El operador levanta la cuarentena y el canario vuelve a cazar.
        assert!(s.operator_lift_quarantine(Some(&id), None).unwrap());
        assert!(!s.operator_lift_quarantine(Some(&id), None).unwrap());
        let o3 = s.observe(&ev("atk3", "cred-atk3", &canary, "leer", "k-cuar3"),
            &Channel::Organ(EventSource::Canary), 130);
        assert_eq!(o3.decision, Decision::Mirror);
        // Persistencia ruidosa: ruta imposible (padre es un fichero).
        let dir = std::env::temp_dir().join(format!("tylluan-k-persist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("bloqueo");
        std::fs::write(&blocker, b"x").unwrap();
        s.set_path(blocker.join("defense-shell.json"));
        s.persist();
        let err = s.status(140)["persistencia_error"].as_str()
            .expect("el fallo de guardado se ve en status").to_string();
        assert!(!err.is_empty());
        // Y al guardar bien, el error se limpia.
        s.set_path(dir.join("defense-shell.json"));
        s.persist();
        assert!(s.status(141)["persistencia_error"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rotar sesión tocando el canario otra vez: incidente y aviso nuevos.
    #[test]
    fn rotar_sesion_canario_reavisa() {
        let mut s = shell();
        let canary = s.canaries()[3].1.clone();
        let o1 = s.observe(&ev("atk", "ses-1", &canary, "leer", "k1"),
            &Channel::Organ(EventSource::Canary), 100);
        let o2 = s.observe(&ev("atk", "ses-2", &canary, "leer", "k2"),
            &Channel::Organ(EventSource::Canary), 200);
        assert_ne!(o1.incident_id, o2.incident_id);
        assert!(o1.alert_operator && o2.alert_operator);
        assert_eq!(s.operator_alerts().len(), 2);
        assert!(s.is_session_isolated("ses-2", 201));
    }

    /// Oleada 5 D: webhook encendido sin destino o hacia la metadata =
    /// error ruidoso de config, nunca aviso silencioso a lo interno.
    #[test]
    fn webhook_config_invalida_falla_en_voz_alta() {
        let mut c = DefenseConfig { aviso_webhook_activo: true, ..Default::default() };
        assert!(c.validate().unwrap_err().contains("aviso_webhook_url"));
        c.aviso_webhook_url = Some("https://169.254.169.254/latest/meta-data/".into());
        assert!(c.validate().unwrap_err().contains("denegado"));
        c.aviso_webhook_url = Some("https://ejemplo.com/aviso".into());
        c.aviso_webhook_secreto = Some("corto".into());
        assert!(c.validate().unwrap_err().contains("16..=256"));
        c.aviso_webhook_secreto = Some("secreto-sintetico-largo-123".into());
        assert!(c.validate().is_ok());
        // Apagado por defecto.
        assert!(!DefenseConfig::default().aviso_webhook_activo);
    }

    /// Oleada 5 D: el secreto no se serializa ni se imprime; el estado
    /// para el panel no lleva URL ni secreto.
    #[test]
    fn webhook_secreto_no_sale_en_serializacion_debug_ni_status() {
        let c = DefenseConfig {
            aviso_webhook_activo: true,
            aviso_webhook_url: Some("https://ejemplo.com/aviso?token=TOKEN-SINTETICO".into()),
            aviso_webhook_secreto: Some("secreto-sintetico-largo-123".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&c).unwrap();
        assert!(!json.contains("secreto-sintetico"), "{json}");
        let debug = format!("{c:?}");
        assert!(!debug.contains("secreto-sintetico") && !debug.contains("TOKEN-SINTETICO"), "{debug}");
        let mut s = DefenseShell::new(c, [7u8; 32]).unwrap();
        let status = s.status(100).to_string();
        assert!(!status.contains("secreto-sintetico") && !status.contains("TOKEN-SINTETICO")
            && !status.contains("ejemplo.com"), "{status}");
        assert!(status.contains("externo-https"), "{status}");
        // Y el TOML del operador sí lo lee (deny_unknown_fields intacto).
        let parsed: DefenseConfig = toml::from_str(
            "aviso_webhook_activo = true\naviso_webhook_url = \"https://ejemplo.com/a\"\naviso_webhook_secreto = \"secreto-sintetico-largo-123\"\n",
        ).unwrap();
        assert!(parsed.aviso_webhook_activo && parsed.aviso_webhook_secreto.is_some());
    }

    // U-O5-HUECOS-TEST (c): la firma por evento de verify_chain no la pintaba
    // ningun test (la manipulacion se detectaba en load() por el HMAC del
    // snapshot, no por verify_chain). Forjar SOLO el hash del ultimo evento
    // deja el enlace prev_hash intacto: si la comprobacion de firma de
    // verify_chain desaparece, la cadena "verifica" y este test se pone rojo.
    #[test]
    fn verify_chain_pinta_firma_del_evento() {
        let mut s = shell();
        let canary = s.canaries()[0].1.clone();
        s.observe(&ev(&canary, "ses-a", "x", "suplantacion", "k-a"), &Channel::Organ(EventSource::Identity), 100);
        s.observe(&ev(&canary, "ses-b", "y", "suplantacion", "k-b"), &Channel::Organ(EventSource::Identity), 101);
        assert!(s.verify_chain(), "cadena sana verifica");
        let n = s.events.len();
        s.events[n - 1].hash = "firma-forjada".to_string();
        assert!(!s.verify_chain(), "firma forjada debe romper verify_chain");
    }
}
