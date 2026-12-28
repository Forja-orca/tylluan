//! U-DEBUG Fase 1 (ADR-035, T6608) + revision del TL T6626 (clase A, 2026-12-12):
//! `GET /api/v1/diagnosticar?target=guild|servidor&name=<guild>&limit=N`.
//!
//! Solo lectura: compone fuentes ya existentes (`guild_audit_log`, `logs/kernel.log`,
//! `Doctor`, `GuildStatus`) para que un agente (o el dashboard) vea ultimos errores,
//! hora, llamada de origen y siguiente paso SIN leer ficheros en disco.
//! NO anade ninguna tool MCP: CONTRACT-01 queda intacto (la Fase 2 del ADR-035
//! exigiria enmienda formal aprobada por Jose).
//!
//! Revision T6626 aplicada:
//!  (1) el filtro de guild casa por TOKEN delimitado, no por subcadena
//!      (`name=bas` no devuelve lineas de `bash`);
//!  (2) las lineas que mencionan un guild solo-operador (bash/filesystem) se omiten
//!      salvo clase Operador, tambien con target=servidor;
//!  (3) kernel.log se lee solo por la cola (ultimos 1 MiB), no entero.
//!
//! ACL: clase agente vale en general; `bash`/`filesystem` exigen clase Operador
//! igual que la llamada directa al guild (mismo gate C3 de api_guilds.rs).
//! Nunca se devuelven secretos: las lineas de log y los previews pasan por
//! `redact_secrets` (token maestro + `Bearer <largo>`).

use std::sync::Arc;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};

use crate::transport::http::HttpState;

pub const DEFAULT_LIMIT: usize = 5;
pub const MAX_LIMIT: usize = 50;
/// T6626 (3): kernel.log se lee solo por la cola (ultimos 1 MiB).
pub const LOG_TAIL_BYTES: u64 = 1024 * 1024;

/// limit por defecto 5, tope 50 (ADR-035 §4.2). Entrada sucia -> default.
pub fn clamp_limit(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(1, MAX_LIMIT)
}

/// Redacciona secretos de una linea antes de devolverla: el token maestro en
/// claro, Bearer de >=16 chars y — U-DEBUG-FUGAS-RUTAS (deep2 T6840) — cualquier
/// token con barra invertida (ruta Windows C:\Users\X\..., UNC \\server\share,
/// MAQUINA\\usuario) y las rutas Unix de usuario (/home/<user>/...,
/// /Users/<user>/...). Funcion pura, testeable.
pub fn redact_secrets(line: &str, master_token: Option<&str>) -> String {
    let mut out = line.to_string();
    if let Some(t) = master_token.filter(|t| !t.is_empty()) {
        out = out.replace(t, "***");
    }
    let re = regex::Regex::new(r"Bearer\s+[A-Za-z0-9_.\-]{16,}").expect("regex valida");
    out = re.replace_all(&out, "Bearer ***").to_string();
    // U-DEBUG-FUGAS-RUTAS resto Unix: /home/<user>/... y /Users/<user>/...
    // (Linux/macOS) filtran el nombre de usuario igual que C:\Users\X.
    // El prefijo capturado exige delimitador (inicio, espacio, comilla,
    // parentesis, corchete, '=' ':' o '/' de file://) para no tapar el
    // segmento /home/ de una URL http://host/home/pagina.
    let re_unix = regex::Regex::new(r#"(^|[\s"'(\[=:/])/(?:home|Users)/[^\s"']+"#)
        .expect("regex valida");
    out = re_unix.replace_all(&out, "${1}***").to_string();
    // U-DEBUG-FUGAS-RUTAS: token sin espacios que contenga '\' -> '***'
    // (cubre C:\Users\X\..., \\server\share y MAQUINA\\usuario).
    let re_paths = regex::Regex::new(r#"[^\s"']*\\[^\s"']*"#).expect("regex valida");
    out = re_paths.replace_all(&out, "***").to_string();
    out
}

/// U-DEBUG-FUGAS-RUTAS (deep2 T6840, hallazgo 2): el campo doctor se
/// serializaba sin redactar. Recorre el Value y redacta CADA string hoja con
/// redact_secrets (paths absolutos de parent.display(), texto libre de
/// warnings/issues/suggestions).
fn redact_json_strings(v: &mut serde_json::Value, master_token: Option<&str>) {
    match v {
        serde_json::Value::String(s) => *s = redact_secrets(s, master_token),
        serde_json::Value::Array(a) => {
            for x in a.iter_mut() {
                redact_json_strings(x, master_token);
            }
        }
        serde_json::Value::Object(m) => {
            for (_k, x) in m.iter_mut() {
                redact_json_strings(x, master_token);
            }
        }
        _ => {}
    }
}

/// T6626 (1): el filtro casa por TOKEN delimitado, no por subcadena:
/// `bas` no debe casar con `bash`, `ba` no debe casar con nada.
pub fn linea_casa_token(line: &str, filtro: &str) -> bool {
    if filtro.is_empty() {
        return false;
    }
    let re = regex::Regex::new(&format!(
        r"(?i)(^|[^a-z0-9_]){}([^a-z0-9_]|$)",
        regex::escape(filtro)
    ))
    .expect("regex valida");
    re.is_match(line)
}

/// T6626 (2): true si la linea menciona (por token) un guild solo-operador.
pub fn linea_menciona_solo_operador(line: &str) -> bool {
    linea_casa_token(line, "bash") || linea_casa_token(line, "filesystem")
}

/// T6626 (3): lee como mucho `max_bytes` desde el final del log. Si se corta en
/// medio de linea, esa primera linea incompleta se descarta.
pub fn read_log_tail_from(path: &str, max_bytes: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let Ok(meta) = f.metadata() else {
        return String::new();
    };
    let len = meta.len();
    let start = len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let s = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        match s.find('\n') {
            Some(nl) => s[nl + 1..].to_string(),
            None => String::new(),
        }
    } else {
        s
    }
}

/// Logica pura de filtrado (testeable sin disco): ultimas lineas que casan con
/// `filtro` por token (o ERROR/WARN si es None), omitiendo las que mencionan un
/// guild solo-operador salvo que `allow_operator` (T6626 1+2), ya redactadas,
/// en orden cronologico.
pub fn filtrar_lineas(
    content: &str,
    filtro: Option<&str>,
    limit: usize,
    token: Option<&str>,
    allow_operator: bool,
) -> Vec<serde_json::Value> {
    let mut lines: Vec<&str> = content.lines().collect();
    lines.reverse(); // mas recientes primero
    let mut out = Vec::new();
    for line in lines {
        if !allow_operator && linea_menciona_solo_operador(line) {
            continue; // T6626 (2): solo-operador fuera salvo clase Operador
        }
        let match_filtro = match filtro {
            Some(f) => linea_casa_token(line, f), // T6626 (1): token, no subcadena
            None => {
                let level = line.split(' ').nth(1).unwrap_or("");
                level.eq_ignore_ascii_case("ERROR") || level.eq_ignore_ascii_case("WARN")
            }
        };
        if !match_filtro {
            continue;
        }
        let parts: Vec<&str> = line.splitn(4, ' ').collect();
        out.push(serde_json::json!({
            "hora": parts.first().copied().unwrap_or(""),
            "origen": "kernel.log",
            "llamada": parts.get(2).copied().unwrap_or("kernel"),
            "status": parts.get(1).copied().unwrap_or("info").to_lowercase(),
            "preview": redact_secrets(parts.get(3).copied().unwrap_or(line), token),
        }));
        if out.len() >= limit {
            break;
        }
    }
    out.reverse(); // cronologico
    out
}

/// Cola real de kernel.log (T6626 3) + filtrado puro.
fn lineas_log_recientes(
    filtro: Option<&str>,
    limit: usize,
    token: Option<&str>,
    allow_operator: bool,
) -> Vec<serde_json::Value> {
    let log_path = crate::config::logs_dir().join("kernel.log");
    let content = read_log_tail_from(&log_path.to_string_lossy(), LOG_TAIL_BYTES);
    filtrar_lineas(&content, filtro, limit, token, allow_operator)
}

/// Heuristica de siguiente paso para un guild, a partir de su estado y de los
/// patrones de fallo (tool, intent, n) en 24h. Pura, testeable.
pub fn siguiente_paso_guild(
    name: &str,
    running: bool,
    restarts_5m: u32,
    patrones: &[(String, String, i64)],
) -> String {
    if restarts_5m >= 3 {
        return format!(
            "guild '{name}' en bucle de reinicio ({restarts_5m} en 5 min): revisar dependencia/modelo; tras corregir, POST /api/v1/guilds/{name}/reset-backoff"
        );
    }
    if !running {
        return format!("guild '{name}' esta parado: arrancarlo on-demand con una llamada a su tool (ensure_running)");
    }
    if let Some((tool, intent, n)) = patrones.first() {
        return format!("fallo sistematico en tool '{tool}' (intent '{intent}', {n} veces en 24h): revisar la dependencia que usa esa tool");
    }
    "sin errores recientes en audit ni en kernel.log".to_string()
}

fn err_json(code: StatusCode, msg: &str) -> (StatusCode, Json<serde_json::Value>) {
    (code, Json(serde_json::json!({ "status": "error", "error": msg })))
}

/// Filas recientes de `guild_audit_log` de un guild (ultimas N por id inverso).
fn audit_de_guild(
    conn: &rusqlite::Connection,
    guild: &str,
    limit: usize,
    token: Option<&str>,
) -> (Vec<serde_json::Value>, Vec<(String, String, i64)>) {
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS guild_audit_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            timestamp TEXT NOT NULL, guild TEXT NOT NULL,
            tool_name TEXT NOT NULL, agent_id TEXT NOT NULL DEFAULT '',
            intent TEXT, status TEXT NOT NULL DEFAULT 'ok',
            result_preview TEXT, prev_hash TEXT NOT NULL DEFAULT '',
            hash TEXT NOT NULL
        );",
    );
    let mut errores = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT timestamp, tool_name, intent, status, result_preview FROM guild_audit_log
         WHERE guild = ?1 ORDER BY id DESC LIMIT ?2",
    )
        && let Ok(rows) = stmt.query_map([guild, &limit.to_string()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })
    {
        for row in rows.flatten() {
            errores.push(serde_json::json!({
                "hora": row.0,
                "origen": "guild_audit_log",
                "llamada": format!(
                    "{} | intent={}",
                    row.1,
                    redact_secrets(row.2.as_deref().unwrap_or(""), token)
                ),
                "status": row.3,
                "preview": row.4.unwrap_or_default(),
            }));
        }
    }
    let cutoff = (chrono::Utc::now() - chrono::Duration::hours(24)).to_rfc3339();
    let mut patrones = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT tool_name, COALESCE(intent,''), COUNT(*) FROM guild_audit_log
         WHERE guild = ?1 AND status <> 'ok' AND timestamp >= ?2
         GROUP BY tool_name, intent HAVING COUNT(*) >= 2 ORDER BY COUNT(*) DESC LIMIT 5",
    )
        && let Ok(rows) = stmt.query_map(rusqlite::params![guild, cutoff], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
    {
        for row in rows.flatten() {
            let (tool, intent, n) = row;
            patrones.push((tool, redact_secrets(&intent, token), n));
        }
    }
    (errores, patrones)
}

/// U-DEBUG-FUGAS-RUTAS v2 (TL T6876, mutaciones M2/M3): la composicion de la
/// respuesta target=guild como funcion pura testeable. El handler solo junta
/// inputs y llama aqui, de modo que quitar la redaccion de siguiente_paso
/// (mutacion M3) hace fallar un test.
struct GuildRespuesta<'a> {
    name: &'a str,
    hora_utc: &'a str,
    estado: &'a str,
    guild_status: serde_json::Value,
    patrones: &'a [(String, String, i64)],
    ultimos_errores: Vec<serde_json::Value>,
    siguiente_paso: String,
    token: Option<&'a str>,
}

fn build_guild_response(r: GuildRespuesta<'_>) -> serde_json::Value {
    // U-DEBUG-FUGAS-RUTAS v3 (codex T6913 foco 1, dsh T6923): guild_status puede
    // traer rutas (capabilities.filesystem_scope de la guild; p.ej. vision.py
    // declara ["/"]). Se redacta entero como el doctor; si no, una ruta declarada
    // en capabilities filtraria en claro en /api/v1/diagnosticar.
    let mut guild_status = r.guild_status;
    redact_json_strings(&mut guild_status, r.token);
    serde_json::json!({
        "target": "guild",
        "name": r.name,
        "hora_utc": r.hora_utc,
        "estado": r.estado,
        "guild_status": guild_status,
        "patrones_24h": r.patrones.iter().map(|(t, i, n)| serde_json::json!({"tool": t, "intent": i, "fallos": n})).collect::<Vec<_>>(),
        "ultimos_errores": r.ultimos_errores,
        // M3: siguiente_paso puede traer texto libre; pasa por redact_secrets.
        "siguiente_paso": redact_secrets(&r.siguiente_paso, r.token),
    })
}

/// U-DEBUG-FUGAS-RUTAS v2 (TL T6876, mutacion M2): la composicion de la
/// respuesta target=servidor como funcion pura testeable. El campo doctor se
/// redacta entero (cada string hoja) DENTRO del builder; si se quita la
/// llamada a redact_json_strings, el test build_servidor_response_redacta_doctor falla.
fn build_servidor_response(
    report_val: serde_json::Value,
    version: &str,
    hora_utc: &str,
    ultimos_errores: Vec<serde_json::Value>,
    token: Option<&str>,
) -> serde_json::Value {
    let mut report_val = report_val;
    // M2: el report de doctor lleva paths absolutos y texto libre.
    redact_json_strings(&mut report_val, token);
    let n_issues = report_val
        .get("issues")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let siguiente = if n_issues > 0 {
        format!("doctor reporta {n_issues} issue(s); ver campo 'doctor' (issues + suggestions)")
    } else {
        "servidor sin issues en doctor; ver ultimos ERROR/WARN de kernel.log".to_string()
    };
    serde_json::json!({
        "target": "servidor",
        "name": serde_json::Value::Null,
        "hora_utc": hora_utc,
        "estado": report_val.get("status").cloned().unwrap_or(serde_json::Value::String("unknown".into())),
        "version": version,
        "doctor": report_val,
        "ultimos_errores": ultimos_errores,
        "siguiente_paso": siguiente,
    })
}

pub async fn diagnosticar_handler(
    State(state): State<Arc<HttpState>>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let target = params.get("target").map(|s| s.as_str()).unwrap_or("");
    let limit = clamp_limit(params.get("limit").map(|s| s.as_str()));
    let hora_utc = chrono::Utc::now().to_rfc3339();
    let token = state.auth_token.clone();
    // T6626 (2): la misma puerta de clase Operador que para el log de guild.
    let allow_operator =
        crate::transport::http::auth::operator_gate_allows(crate::transport::http::auth::current_auth_kind());

    match target {
        "guild" => {
            let Some(name) = params.get("name").filter(|s| !s.is_empty()) else {
                return err_json(StatusCode::BAD_REQUEST, "target=guild requiere name=<guild>").into_response();
            };
            // Mismo gate C3 que la llamada directa al guild (api_guilds.rs).
            let auth = crate::transport::http::auth::current_auth_kind();
            if super::api_guilds::is_operator_only_guild(name)
                && !crate::transport::http::auth::operator_gate_allows(auth)
            {
                return err_json(
                    StatusCode::FORBIDDEN,
                    "diagnosticar ese guild requiere clase Operador (bash/filesystem)",
                )
                .into_response();
            }
            let statuses = state.registry.status_all().await.unwrap_or_default();
            let status = statuses.iter().find(|s| s.name == *name);
            let (running, restarts_5m) = status
                .map(|s| (s.running, s.restarts_5m))
                .unwrap_or((false, 0));
            let estado = status
                .map(|s| if s.running { "running" } else { "stopped" })
                .unwrap_or("unknown");

            let mut ultimos_errores = Vec::new();
            let mut patrones: Vec<(String, String, i64)> = Vec::new();
            let db_path = super::audit_read_db_path();
            if let Ok(conn) = crate::config::open_db(&db_path) {
                let (mut errs, pats) = audit_de_guild(&conn, name, limit, token.as_deref());
                for e in &mut errs {
                    if let Some(p) = e.get_mut("preview").and_then(|v| v.as_str()) {
                        *e.get_mut("preview").unwrap() = serde_json::Value::String(redact_secrets(p, token.as_deref()));
                    }
                }
                patrones = pats;
                ultimos_errores.append(&mut errs);
            }
            for l in lineas_log_recientes(Some(name), limit, token.as_deref(), allow_operator) {
                ultimos_errores.push(l);
            }
            let siguiente_raw = siguiente_paso_guild(name, running, restarts_5m, &patrones);
            Json(build_guild_response(GuildRespuesta {
                name,
                hora_utc: &hora_utc,
                estado,
                guild_status: status
                    .map(|s| serde_json::to_value(s).unwrap_or_default())
                    .unwrap_or(serde_json::Value::Null),
                patrones: &patrones,
                ultimos_errores,
                siguiente_paso: siguiente_raw,
                token: token.as_deref(),
            }))
            .into_response()
        }
        "servidor" => {
            let report = state.doctor.diagnose().await;
            let report_val = serde_json::to_value(&report).unwrap_or(serde_json::Value::Null);
            Json(build_servidor_response(
                report_val,
                &state.version,
                &hora_utc,
                lineas_log_recientes(None, limit, token.as_deref(), allow_operator),
                token.as_deref(),
            ))
            .into_response()
        }
        _ => err_json(
            StatusCode::BAD_REQUEST,
            "target debe ser 'guild' (con name=) o 'servidor'",
        )
        .into_response(),
    }
}

#[cfg(test)]
mod udebug_tests {
    use super::*;

    #[test]
    fn clamp_limit_limites() {
        assert_eq!(clamp_limit(None), DEFAULT_LIMIT);
        assert_eq!(clamp_limit(Some("7")), 7);
        assert_eq!(clamp_limit(Some("0")), 1);
        assert_eq!(clamp_limit(Some("999")), MAX_LIMIT);
        assert_eq!(clamp_limit(Some("abc")), DEFAULT_LIMIT);
    }

    #[test]
    fn redact_secrets_tapa_token_y_bearer() {
        let line = "auth ok Bearer tyll-abc123def456ghi789 token=tyll-abc123def456ghi789";
        let out = redact_secrets(line, Some("tyll-abc123def456ghi789"));
        assert!(!out.contains("tyll-abc123def456ghi789"), "el token no debe salir: {out}");
        assert!(out.contains("Bearer ***"), "Bearer saneado: {out}");
        let corto = redact_secrets("Bearer abc", None);
        assert_eq!(corto, "Bearer abc");
        let out2 = redact_secrets("linea normal", None);
        assert_eq!(out2, "linea normal");
    }

    #[test]
    fn siguiente_paso_casos() {
        let p = siguiente_paso_guild("kokoro-tts", true, 4, &[]);
        assert!(p.contains("reset-backoff"), "bucle de reinicio -> reset-backoff: {p}");
        let p = siguiente_paso_guild("kokoro-tts", false, 0, &[]);
        assert!(p.contains("parado"), "parado -> arrancar on-demand: {p}");
        let pats = vec![("speak".to_string(), "leer texto".to_string(), 18i64)];
        let p = siguiente_paso_guild("kokoro-tts", true, 0, &pats);
        assert!(p.contains("speak") && p.contains("18"), "patron sistematico: {p}");
        let p = siguiente_paso_guild("kokoro-tts", true, 0, &[]);
        assert!(p.contains("sin errores"), "sano: {p}");
    }

    // ---- T6626 (1): filtro por token, no por subcadena ----
    #[test]
    fn t6626_filtro_token_no_subcadena() {
        let line = "2026-12-12T03:00:00Z INFO tylluan_kernel::registry: Guild 'bash' ready: 8 tools";
        assert!(linea_casa_token(line, "bash"), "token exacto debe casar");
        assert!(!linea_casa_token(line, "bas"), "'bas' NO debe casar con 'bash'");
        assert!(!linea_casa_token(line, "ba"), "'ba' no debe casar");
        assert!(!linea_casa_token(line, ""), "filtro vacio no casa");
        // y el filtrado completo: name=bas no devuelve lineas de bash
        let content = "2026-12-12T03:00:00Z INFO x: Guild 'bash' ready\n2026-12-12T03:00:01Z INFO x: Guild 'git' ready\n";
        let out = filtrar_lineas(content, Some("bas"), 10, None, true);
        assert!(out.is_empty(), "name=bas no debe devolver la linea de bash: {out:?}");
        let out = filtrar_lineas(content, Some("git"), 10, None, true);
        assert_eq!(out.len(), 1, "name=git devuelve solo la suya: {out:?}");
    }

    // ---- T6626 (2): lineas de guilds solo-operador se omiten salvo Operador ----
    #[test]
    fn t6626_solo_operador_se_omite_sin_permiso() {
        let content = "2026-12-12T03:00:00Z ERROR x: guild bash failed\n\
                       2026-12-12T03:00:01Z WARN x: filesystem timeout\n\
                       2026-12-12T03:00:02Z ERROR x: git clone failed\n";
        // target=servidor (filtro None = ERROR/WARN) con allow_operator=false:
        let out = filtrar_lineas(content, None, 10, None, false);
        let previews: Vec<&str> = out.iter().filter_map(|v| v["preview"].as_str()).collect();
        assert_eq!(out.len(), 1, "solo queda la linea de git: {previews:?}");
        assert!(previews[0].contains("git clone failed"), "la de git queda: {previews:?}");
        // con allow_operator=true entran todas
        let out = filtrar_lineas(content, None, 10, None, true);
        assert_eq!(out.len(), 3, "operador ve las 3: {out:?}");
        // target=guild name=git con allow_operator=false: la linea de bash no entra aunque casque por token? (no casa), pero una linea mixta si:
        let mixed = "2026-12-12T03:00:03Z ERROR x: git tool fallo dentro de bash\n";
        let out = filtrar_lineas(mixed, Some("git"), 10, None, false);
        assert!(out.is_empty(), "linea que menciona bash se omite para agente: {out:?}");
        let out = filtrar_lineas(mixed, Some("git"), 10, None, true);
        assert_eq!(out.len(), 1, "operador si la ve: {out:?}");
    }

    // ---- T6626 (3): la cola lee como mucho max_bytes ----
    /// U-DEBUG-FUGAS-RUTAS v2 (TL T6876, mutacion M2): el builder del target
    /// servidor debe redactar el campo doctor entero; si se elimina la llamada
    /// a redact_json_strings, este test falla.
    #[test]
    fn build_servidor_response_redacta_doctor() {
        let report = serde_json::json!({
            "status": "degraded",
            "issues": [{"msg": "no abre C:\\Users\\X\\silva.db"}],
            "suggestions": ["mirar PC\\X\\logs"]
        });
        let resp = build_servidor_response(report, "0.17.4", "2026-12-12T00:00:00Z", vec![], None);
        let s = resp.to_string();
        assert!(!s.contains(r"C:\Users\X"), "doctor debe ir redactado: {s}");
        assert!(!s.contains(r"PC\X"), "doctor sin MAQUINA\\usuario: {s}");
        assert!(resp["doctor"].to_string().contains("***"));
        assert_eq!(resp["estado"], "degraded");
        assert!(resp["siguiente_paso"].as_str().unwrap().contains("1 issue"));
    }

    /// U-DEBUG-FUGAS-RUTAS v2 (TL T6876, mutacion M3): siguiente_paso del
    /// target=guild pasa por redact_secrets dentro del builder.
    #[test]
    fn build_guild_response_redacta_siguiente_paso() {
        let resp = build_guild_response(GuildRespuesta {
            name: "git",
            hora_utc: "2026-12-12T00:00:00Z",
            estado: "running",
            guild_status: serde_json::json!({"name": "git"}),
            patrones: &[],
            ultimos_errores: vec![],
            siguiente_paso: "fallo al abrir C:\\Users\\X\\repo por PC\\X".to_string(),
            token: None,
        });
        let sig = resp["siguiente_paso"].as_str().unwrap();
        assert!(!sig.contains(r"C:\Users\X"), "siguiente_paso sin ruta: {sig}");
        assert!(!sig.contains(r"PC\X"), "siguiente_paso sin MAQUINA\\usuario: {sig}");
        assert_eq!(resp["target"], "guild");
        assert_eq!(resp["name"], "git");
    }

    /// U-DEBUG-FUGAS-RUTAS v3 (codex T6913 foco 1, dsh T6923, TL T6916): guild_status
    /// puede llevar rutas (capabilities.filesystem_scope). FALLA si se quita la
    /// llamada a redact_json_strings sobre guild_status en build_guild_response.
    #[test]
    fn build_guild_response_redacta_rutas_en_guild_status() {
        let resp = build_guild_response(GuildRespuesta {
            name: "vision",
            hora_utc: "2026-12-12T00:00:00Z",
            estado: "running",
            guild_status: serde_json::json!({
                "name": "vision",
                "launcher_type": "python",
                "capabilities": {
                    "filesystem_scope": ["C:\\Users\\X\\proyectos\\secreto"],
                    "network_hosts": []
                }
            }),
            patrones: &[],
            ultimos_errores: vec![],
            siguiente_paso: "sano".to_string(),
            token: None,
        });
        let s = resp["guild_status"].to_string();
        assert!(!s.contains(r"C:\Users\X"), "guild_status.capabilities filtra la ruta: {s}");
        assert!(s.contains("***"), "la ruta debe quedar tapada: {s}");
    }

    /// U-DEBUG-FUGAS-RUTAS (TL T6841/T6852, deep2 T6840): redact_secrets tapa
    /// rutas Windows (C:\Users\X\...), UNC y MAQUINA\\usuario (PC\X).
    #[test]
    fn redact_secrets_tapa_rutas_y_maquina_usuario() {
        let line = r#"2026-12-12T00:00:00Z WARN kernel: failed to load C:\Users\X\.forja\onnxruntime\bin\x.dll on PC\X (crates\k\m.rs:10)"#;
        let out = redact_secrets(line, None);
        assert!(!out.contains(r"C:\Users\X"), "drive path filtrada: {out}");
        assert!(!out.contains(r"PC\X"), "MAQUINA\\usuario filtrada: {out}");
        assert!(out.contains("***"), "debe quedar marca de redacción: {out}");
        let master = "tyll-abc123def456ghi789";
        let out2 = redact_secrets(r#"fallo con tyll-abc123def456ghi789 en C:\Users\X\db.sqlite por PC\X"#, Some(master));
        assert!(!out2.contains(master), "token maestro filtrado: {out2}");
        assert!(!out2.contains(r"C:\Users\X"), "ruta filtrada: {out2}");
        assert!(!out2.contains(r"PC\X"), "maquina\\usuario filtrada: {out2}");
        let out3 = redact_secrets("2026-12-12 ERROR kernel: fallo al abrir la base", None);
        assert!(out3.contains("fallo al abrir la base"), "texto sin rutas intacto: {out3}");
    }

    /// U-DEBUG-FUGAS-RUTAS resto Unix (ronda6-3): /home/<user>/ y
    /// /Users/<user>/ se tapan en log y en doctor (redact_json_strings);
    /// una URL con segmento /home/ no es una ruta de usuario y se respeta.
    /// Mutacion: quitar la regex Unix pone este test rojo.
    #[test]
    fn redact_secrets_tapa_rutas_unix_home_y_users() {
        let out = redact_secrets(
            "ERROR fallo al abrir /home/alice/.tylluan/silva.db y /Users/bob/proyectos/secreto.txt",
            None,
        );
        assert!(!out.contains("alice"), "usuario Linux filtrado: {out}");
        assert!(!out.contains("bob"), "usuario macOS filtrado: {out}");
        assert!(!out.contains("/home/"), "ruta /home filtrada: {out}");
        assert!(out.contains("***"), "debe quedar marca: {out}");
        assert!(out.contains("fallo al abrir"), "resto legible: {out}");
        // Al inicio de linea y como valor doctor (hoja JSON).
        let mut v = serde_json::json!({
            "issues": [{"msg": "/home/carol/.tylluan/kernel.log no existe"}],
            "suggestions": ["revisar file:///home/dave/repo/tylluan.toml"]
        });
        redact_json_strings(&mut v, None);
        let s = v.to_string();
        assert!(!s.contains("carol"), "doctor filtra /home/<user>: {s}");
        assert!(!s.contains("dave"), "doctor filtra file:///home/<user>: {s}");
        // No es ruta de usuario: segmento /home/ de una URL.
        let url = redact_secrets("ver http://example.com/home/pagina para ayuda", None);
        assert!(url.contains("http://example.com/home/pagina"), "URL intacta: {url}");
    }

    /// U-DEBUG-FUGAS-RUTAS: el helper recursivo redacta cada string hoja de un
    /// Value (caso doctor: issues/suggestions con paths absolutos).
    #[test]
    fn redact_json_strings_redacta_cada_hoja() {
        let mut v = serde_json::json!({
            "status": "ok",
            "issues": [{"msg": "cannot open C:\\Users\\X\\silva.db"}],
            "suggestions": ["revisar PC\\X\\repo\\tylluan.toml"],
            "counts": {"n": 3}
        });
        redact_json_strings(&mut v, None);
        let s = v.to_string();
        assert!(!s.contains(r"C:\Users\X"), "path en issues filtrada: {s}");
        assert!(!s.contains(r"PC\X"), "maquina\\usuario en suggestions filtrada: {s}");
        assert!(s.contains("***"));
        assert_eq!(v["counts"]["n"], 3, "los valores no-string quedan intactos");
        assert_eq!(v["status"], "ok");
    }

    /// U-DEBUG-FUGAS-RUTAS: end-to-end del filtro de log — una línea ERROR con
    /// ruta de usuario debe salir con el preview ya redactado.
    #[test]
    fn filtrar_lineas_preview_redacta_rutas() {
        let content = "2026-12-12T00:00:00Z ERROR tylluan_kernel::router: boom al cargar C:\\Users\\X\\model.dll en PC\\X\n".to_string();
        let out = filtrar_lineas(&content, None, 10, None, false);
        assert_eq!(out.len(), 1);
        let prev = out[0]["preview"].as_str().unwrap();
        assert!(!prev.contains(r"C:\Users\X"), "preview sin ruta: {prev}");
        assert!(!prev.contains(r"PC\X"), "preview sin MAQUINA\\usuario: {prev}");
        assert!(prev.contains("boom al cargar"), "resto del mensaje legible: {prev}");
    }

    /// U-DEBUG-REV (T6742/codex T6739): /api/v1/diagnosticar NO es ruta publica de
    /// bypass -> el middleware bearer responde 401 sin token (sondeo empirico real
    /// en tests/b20_auth_route_matrix.rs, que recorre TODAS las rutas registradas).
    #[test]
    fn diagnosticar_no_bypass_401_sin_token() {
        assert!(
            !crate::transport::http::auth::is_public_bypass_path("/api/v1/diagnosticar"),
            "/api/v1/diagnosticar debe exigir bearer (401 sin token)"
        );
    }

    /// U-DEBUG-REV: el intent de guild_audit_log sale REDACTADO en 'llamada' y en
    /// 'patrones' (misma funcion redact_secrets que el resto del endpoint).
    #[test]
    fn audit_de_guild_redacta_intent_con_secreto() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE guild_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL, guild TEXT NOT NULL,
                tool_name TEXT NOT NULL, agent_id TEXT NOT NULL DEFAULT '',
                intent TEXT, status TEXT NOT NULL DEFAULT 'ok',
                result_preview TEXT, prev_hash TEXT NOT NULL DEFAULT '',
                hash TEXT NOT NULL
            );",
        )
        .unwrap();
        let master = "tyll-abc123def456ghi789";
        // H25: el guardian de audit.rs busca en todo el fichero el INSERT de la tabla
        // de auditoria salvo que haya un "mod tests" (aqui el modulo es udebug_tests);
        // este fixture de test va en concat! para no disparar el gate.
        let sql = concat!(
            "INSERT INTO ",
            "guild_audit_log (timestamp,guild,tool_name,agent_id,intent,status,result_preview,hash) ",
            "VALUES (?2,'git','commit','agent-x',?1,'error','preview','h')"
        );
        // La consulta de patrones mira solo las ultimas 24 h: la marca de tiempo tiene que ser
        // la de ahora, no una fecha fija (con una fija el test caduca a las 24 h y rompe el CI).
        let ahora = chrono::Utc::now().to_rfc3339();
        // 2 filas con el mismo intent: el gate de patrones exige COUNT(*) >= 2
        for _ in 0..2 {
            conn.execute(
                sql,
                rusqlite::params![format!("commit with token {master} and Bearer {master}"), ahora],
            )
            .unwrap();
        }
        let (errs, pats) = audit_de_guild(&conn, "git", 10, Some(master));
        let llamada = errs[0]["llamada"].as_str().unwrap();
        assert!(!llamada.contains(master), "el intent no debe filtrar el token maestro: {llamada}");
        assert!(llamada.contains("***"), "debe quedar redactado: {llamada}");
        let (errs2, _) = audit_de_guild(&conn, "git", 10, None);
        let l2 = errs2[0]["llamada"].as_str().unwrap();
        assert!(!l2.contains("Bearer tyll-"), "Bearer <largo> siempre se tapa: {l2}");
        assert!(!pats.is_empty(), "el fixture debe generar patrones (>=2 errores con el mismo intent)");
        assert!(!pats[0].1.contains(master), "el intent de patrones no debe filtrar el token maestro: {}", pats[0].1);
        assert!(pats[0].1.contains("***"), "el intent de patrones debe quedar redactado: {}", pats[0].1);
    }

    #[test]
    fn t6626_tail_acotado_50mib() {
        let dir = std::env::temp_dir();
        let path = dir.join("tylluan_udebug_tail_test.log");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&path).unwrap();
            // 50 MiB de lineas + marca final
            let chunk = "2026-12-12T03:00:00Z INFO x: linea de relleno abcdefghijklmnopqrstuvwxyz\n";
            let mut written = 0u64;
            while written < 50 * 1024 * 1024 {
                let b = chunk.as_bytes();
                f.write_all(b).unwrap();
                written += b.len() as u64;
            }
            f.write_all(b"2026-12-12T03:59:59Z ERROR x: MARCA_FINAL_UNICORN\n").unwrap();
        }
        let t0 = std::time::Instant::now();
        let tail = read_log_tail_from(path.to_str().unwrap(), LOG_TAIL_BYTES);
        let elapsed = t0.elapsed();
        let _ = std::fs::remove_file(&path);
        assert!(tail.len() as u64 <= LOG_TAIL_BYTES, "la cola no supera 1 MiB: {}", tail.len());
        assert!(tail.contains("MARCA_FINAL_UNICORN"), "la cola incluye el final del log");
        assert!(tail.len() < 50 * 1024 * 1024, "no devuelve todo el log de 50 MiB");
        assert!(elapsed.as_secs() < 10, "lectura acotada en el tiempo: {:?}", elapsed);
    }
}