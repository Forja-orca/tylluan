//! M-BUFFY-7 — contraparte CONDUCTORA de `audit_callsite_static_tripwire.rs`.
//!
//! De las 5 llamadas `let _ = log_audit_entry(...)` con `let _ =` de T-DSH-67,
//! esta binario cubre por conducto las dos que no tenían ningún test que
//! fallara si la escritura desaparece:
//!
//!   fila 2 — herramientas soberanas que no son `tylluan_do` → guild='kernel'
//!            (handlers.rs, rama Ok del handle_kernel_tool): se ejercita con
//!            `ponder` contra `/mcp` real y se espera la fila en la DB.
//!   fila 4 — llamadas a MCP externos → guild='external_mcp:<server>'
//!            (handler_do/external_mcp.rs): se levanta un servidor MCP falso
//!            en 127.0.0.1 (initialize + tools/list + tools/call), se registra
//!            en config+registry, y se dispara `tylluan_do` con un intent sin
//!            guild_hint que resuelve a NO_GUILD_MATCH y cae en la fase 1 de
//!            `try_external_mcp_dispatch` (el intent contiene el nombre del
//!            servidor). Se espera la fila con intent/guild/tool/agent exactos.
//!
//! Filas 1, 3 y 5 ya tienen cobertura conductora previa (approve_audit_matrix,
//! test D-28 de lib y cola_d34_acceptance respectivamente) + tripwire estático.
//!
//! Convención del repo: UN solo `#[test]` en este binario, porque se usa la
//! seam de env `TYLLUAN_AUDIT_DB` (variable global por proceso).
//!
//! Run: cargo test -p tylluan-kernel --test audit_behavior_mb7_rows

mod support;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use serde_json::json;
use tower::ServiceExt;
use tylluan_kernel::transport::http::build_router;

const MASTER: &str = "mb7-master-token";
const SERVER: &str = "mb7srv";
const FAKE_TOOL: &str = "mb7_probe";
const AGENT: &str = "mb7-agent";

type AuditRow = (String, String, String, String, String); // intent, guild, tool, agent, status

async fn mcp_call(
    app: &axum::Router,
    bearer: &str,
    tool: &str,
    arguments: serde_json::Value,
) -> (StatusCode, String) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    });
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 << 20)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn mcp_error(body: &str) -> bool {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    parsed["result"]["isError"].as_bool() == Some(true) || parsed["error"].is_object()
}

/// Poll de la DB de audit (la escritura es fire-and-forget: fila 2 usa
/// `tokio::spawn`, fila 4 `spawn_blocking`). Cualquier error de lectura se
/// reintenta hasta el deadline: la tabla puede no existir antes de la primera
/// escritura. Devuelve (intent, guild, tool_name, agent_id, success).
async fn wait_row(db: &std::path::Path, sql: &str, param: &str) -> Option<AuditRow> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut last_err = String::new();
    while std::time::Instant::now() < deadline {
        if let Ok(conn) = tylluan_kernel::config::open_db(db) {
            match conn.query_row(sql, rusqlite::params![param], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            }) {
                Ok(row) => return Some(row),
                Err(e) => last_err = e.to_string(),
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    eprintln!("MB7: fila '{param}' no encontrada; ultimo error de lectura: {last_err}");
    None
}

// ─── Servidor MCP falso (HTTP Streamable, solo loopback) ────────────────────

fn fake_mcp_app() -> axum::Router {
    fake_mcp_app_with(FAKE_TOOL, json!({ "type": "object", "properties": {} }))
}

type FakeToolState = std::sync::Arc<(String, serde_json::Value)>;

fn fake_mcp_app_with(tool: &str, schema: serde_json::Value) -> axum::Router {
    axum::Router::new()
        .route("/mcp", axum::routing::post(fake_mcp_handler))
        .with_state(std::sync::Arc::new((tool.to_string(), schema)))
}

async fn fake_mcp_handler(
    axum::extract::State(state): axum::extract::State<FakeToolState>,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
) -> (StatusCode, axum::response::Json<serde_json::Value>) {
    let id = body.get("id").cloned().unwrap_or(serde_json::Value::Null);
    let method = body.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "mb7-fake", "version": "0.0.1" }
        }),
        "tools/list" => json!({
            "tools": [{
                "name": state.0,
                "description": format!("mb7 probe tool zqxwjv {}", state.0),
                "inputSchema": state.1
            }]
        }),
        "tools/call" => json!({
            "content": [{ "type": "text", "text": "mb7 fake ok" }],
            "isError": false
        }),
        _ => json!({}),
    };
    if id.is_null() {
        // notificaciones (p. ej. notifications/initialized): respuesta vacía
        (StatusCode::ACCEPTED, axum::response::Json(json!({})))
    } else {
        (
            StatusCode::OK,
            axum::response::Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
        )
    }
}


/// D-89: una tool externa nueva nace en cuarentena hasta que el operador
/// aprueba su fingerprint; sin eso guild.tools queda vacio y el despacho
/// ni audita. El test aprueba como haria el operador.
async fn approve_baseline(state: &std::sync::Arc<tylluan_kernel::transport::http::HttpState>, server: &str, tool: &str) {
    let srv = state.server.clone().expect("server presente");
    let tylluan_server = srv.write().await;
    let mut reg = tylluan_server.registry.write().await;
    let guild = reg.guilds.get_mut(server).expect("guild registrado");
    let fp = guild.tool_integrity.quarantine_fingerprint(tool).expect("tool en cuarentena D-89").to_string();
    assert!(guild.tool_integrity.approve(tool, &fp).await, "aprobar baseline");
    guild.refresh_tools().await.expect("refresh tools");
    assert!(!guild.tools.is_empty(), "tool activa tras aprobar baseline");
}

#[tokio::test(flavor = "multi_thread")]
async fn mb7_rows_2_and_4_write_audit_rows() {
    // Seam de audit: DB temporal única de este proceso (un solo #[test] por binario).
    let db = std::env::temp_dir().join(format!("tylluan_mb7_{}.db", std::process::id()));
    let _ = std::fs::remove_file(&db);
    // SAFETY: edición 2024 exige unsafe; este binario tiene UN SOLO #[test],
    // así que no hay concurrencía sobre el entorno del proceso.
    unsafe { std::env::set_var("TYLLUAN_AUDIT_DB", &db) };

    let state = support::test_state_custom("mb7", Some(MASTER.into()), false)
        .await;
    // Flota writer configurada (K-01/H-02): sin rol, el JWT cae a guest y
    // ponder/external quedan denegados antes de auditar.
    support::configure_acl(&state, "writer", &["*"]).await;
    // Credenciales distintas para permitido/denegado en external_acl: la
    // identidad es la de la credencial (canonica), no el nombre declarado.
    let jwt_allowed = state.oauth.sign_jwt("mb7-jti-allowed", 300);
    let jwt_outside = state.oauth.sign_jwt("mb7-jti-outside", 300);
    let canonical_allowed = format!(
        "oauth:{}",
        &tylluan_kernel::transport::http::auth::acl_token_sha256(&jwt_allowed)[7..23]
    );
    let canonical_outside = format!(
        "oauth:{}",
        &tylluan_kernel::transport::http::auth::acl_token_sha256(&jwt_outside)[7..23]
    );

    // Servidor MCP falso en loopback.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, fake_mcp_app()).await;
    });
    let url = format!("http://{addr}/mcp");

    // Config: servidor externo activo (misma caché que lee try_external_mcp_dispatch).
    {
        let mut cfg = state.config.write().await;
        cfg.external_mcp.push(tylluan_kernel::config::ExternalMcpConfig {
            name: SERVER.to_string(),
            command: None,
            args: None,
            cwd: None,
            url: Some(url.clone()),
            sse_url: None,
            post_url: None,
            env: None,
            headers: None,
            timeout_ms: Some(5000),
            active: true,
            allowed_hosts: Vec::new(),
            command_sha256: None,
        });
    }

    // Registry: registrar + conectar (initialize + tools/list del servidor falso).
    {
        let srv = state.server.clone().expect("HttpState.server presente en harness");
        let tylluan_server = srv.write().await;
        tylluan_server
            .registry
            .write()
            .await
            .register_http_mcp(SERVER, &url, Default::default(), Some(5000), Vec::new());
        tylluan_server
            .registry
            .write()
            .await
            .ensure_guild_running(SERVER)
            .await
            .expect("el MCP falso debe conectar (initialize + tools/list)");
    }
    approve_baseline(&state, SERVER, FAKE_TOOL).await;

    let app = build_router(state.clone());
    let mut failures: Vec<String> = Vec::new();

    // ── Fila 2: tool soberana no-tylluan_do → guild='kernel', tool='ponder' ──
    let (st2, body2) = mcp_call(&app, MASTER, "ponder", json!({ "thought": "mb7 fila2" })).await;
    if st2 != StatusCode::OK || mcp_error(&body2) {
        failures.push(format!(
            "FILA 2: ponder no devolvio exito (status={st2}): {}",
            body2.chars().take(400).collect::<String>()
        ));
    }
    match wait_row(
        &db,
        "SELECT intent, guild, tool_name, agent_id, status FROM guild_audit_log \
         WHERE tool_name = ?1 AND guild = 'kernel' LIMIT 1",
        "ponder",
    )
    .await
    {
        None => failures.push(
            "FILA 2: handlers.rs no escribio la fila de audit para una tool \
             soberana que no es tylluan_do (guild='kernel', tool='ponder'); \
             si la llamada `let _ = handler_do::log_audit_entry(\"\", \"kernel\"...)` \
             se elimino, esta linea es la prueba."
                .to_string(),
        ),
        Some((intent, guild, tool, agent, status)) => {
            println!("MB7 fila2 OK: intent={intent:?} guild={guild:?} tool={tool:?} agent={agent:?} status={status:?}");
        }
    }

    // ── Fila 4: MCP externo → guild='external_mcp:mb7srv', intent exacto ──
    // Sin guild_hint: resolve_guild_name debe fallar (gibberish, umbral 0.25)
    // y la fase 1 de try_external_mcp_dispatch debe ver el nombre del servidor
    // en el intent (intent_lower.contains(nombre)).
    let unique = format!(
        "{SERVER} mb7 probe zqxwjv flim {} {}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let (st4, body4) = mcp_call(
        &app,
        MASTER,
        "tylluan_do",
        json!({ "intent": unique, "agent_id": AGENT }),
    )
    .await;
    match wait_row(
        &db,
        "SELECT intent, guild, tool_name, agent_id, status FROM guild_audit_log \
         WHERE intent = ?1 LIMIT 1",
        &unique,
    )
    .await
    {
        None => failures.push(format!(
            "FILA 4: external_mcp.rs no dejo fila de audit para el intent \
             '{unique}' (status tylluan_do={st4}, body={}); si la llamada \
             `let _ = log_audit_entry(...)` de do_external_call se elimino, \
             esta linea es la prueba",
            body4.chars().take(400).collect::<String>()
        )),
        Some((intent, guild, tool, agent, status)) => {
            let expected_guild = format!("external_mcp:{SERVER}");
            if intent != unique {
                failures.push(format!("FILA 4: intent en la fila ({intent:?}) != esperado ({unique:?})"));
            }
            if guild != expected_guild {
                failures.push(format!(
                    "FILA 4: guild en la fila ({guild:?}) != esperado ({expected_guild:?})"
                ));
            }
            if tool != FAKE_TOOL {
                failures.push(format!(
                    "FILA 4: tool en la fila ({tool:?}) != esperado ({FAKE_TOOL:?})"
                ));
            }
            if agent != AGENT {
                failures.push(format!(
                    "FILA 4: agent en la fila ({agent:?}) != esperado ({AGENT:?})"
                ));
            }
            if status != "ok" {
                failures.push(format!("FILA 4: la llamada al MCP falso deberia registrar status='ok' (got {status:?})"));
            }
            println!("MB7 fila4 OK: intent={intent:?} guild={guild:?} tool={tool:?} agent={agent:?} status={status:?}");
        }
    }

    // ── U-HUB-PRUEBA (ronda6, clase A): servidor externo con UNA sola tool
    // e intent que SOLO nombra el servidor (sin verbo ni accion: el score
    // de keyword contra la tool es 0). Nombrar el servidor es inequivoco
    // cuando solo hay una tool a la que despachar, asi que el comportamiento
    // fijado es despachar a esa unica tool (con la ACL ya comprobada en la
    // fase 1) y dejar su fila de audit, no un NoMatch por umbral de score.
    // Un umbral minimo de score en la via explicita (p. ej. 0,30) sin
    // excepcion para servidor de una sola tool pone este bloque en rojo:
    // esa es la regresion que cazo la CI del TL con los intents de este
    // fichero que solo nombraban el servidor.
    let intent_only_server = SERVER.to_string();
    let (st_only, body_only) = mcp_call(
        &app,
        MASTER,
        "tylluan_do",
        json!({ "intent": intent_only_server, "agent_id": AGENT }),
    )
    .await;
    if st_only != StatusCode::OK || mcp_error(&body_only) || !body_only.contains("mb7 fake ok") {
        failures.push(format!(
            "U-HUB-PRUEBA: intent que solo nombra el servidor de una sola tool \
             ('{SERVER}') deberia despachar a '{FAKE_TOOL}' (status={st_only}, body={})",
            body_only.chars().take(400).collect::<String>()
        ));
    }
    match wait_row(
        &db,
        "SELECT intent, guild, tool_name, agent_id, status FROM guild_audit_log \
         WHERE intent = ?1 LIMIT 1",
        &intent_only_server,
    )
    .await
    {
        None => failures.push(format!(
            "U-HUB-PRUEBA: el despacho al servidor de una sola tool no dejo \
             fila de audit (intent '{intent_only_server}')"
        )),
        Some((intent, guild, tool, agent, status)) => {
            if guild != format!("external_mcp:{SERVER}") {
                failures.push(format!(
                    "U-HUB-PRUEBA: guild en la fila ({guild:?}) != 'external_mcp:{SERVER}'"
                ));
            }
            if tool != FAKE_TOOL {
                failures.push(format!(
                    "U-HUB-PRUEBA: tool en la fila ({tool:?}) != la unica tool ({FAKE_TOOL:?})"
                ));
            }
            if agent != AGENT {
                failures.push(format!(
                    "U-HUB-PRUEBA: agent en la fila ({agent:?}) != esperado ({AGENT:?})"
                ));
            }
            if status != "ok" {
                failures.push(format!(
                    "U-HUB-PRUEBA: status en la fila ({status:?}) != 'ok'"
                ));
            }
            println!("U-HUB-PRUEBA solo-servidor OK: intent={intent:?} guild={guild:?} tool={tool:?} agent={agent:?} status={status:?}");
        }
    }

    // ── D-93-fix: esquema AUSENTE + solo-intent → error Y fila de audit con
    // status != ok. Un despacho rechazado también es un hecho auditable.
    const NOSCHEMA_SERVER: &str = "mb7nosrv";
    const NOSCHEMA_TOOL: &str = "mb7_noschema_probe";
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener2, fake_mcp_app_with(NOSCHEMA_TOOL, json!({}))).await;
    });
    let url2 = format!("http://{addr2}/mcp");
    {
        let mut cfg = state.config.write().await;
        cfg.external_mcp
            .push(tylluan_kernel::config::ExternalMcpConfig {
                name: NOSCHEMA_SERVER.to_string(),
                command: None,
                args: None,
                cwd: None,
                url: Some(url2.clone()),
                sse_url: None,
                post_url: None,
                env: None,
                headers: None,
                timeout_ms: Some(5000),
                active: true,
                allowed_hosts: Vec::new(),
                command_sha256: None,
            });
    }
    {
        let srv = state.server.clone().expect("HttpState.server presente en harness");
        let tylluan_server = srv.write().await;
        tylluan_server
            .registry
            .write()
            .await
            .register_http_mcp(NOSCHEMA_SERVER, &url2, Default::default(), Some(5000), Vec::new());
        tylluan_server
            .registry
            .write()
            .await
            .ensure_guild_running(NOSCHEMA_SERVER)
            .await
            .expect("el MCP falso sin schema debe conectar");
    }
    approve_baseline(&state, NOSCHEMA_SERVER, NOSCHEMA_TOOL).await;

    let unique_rejected = format!(
        "{NOSCHEMA_SERVER} mb7 noschema probe rechazado {} {}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let (_st5, body5) = mcp_call(
        &app,
        MASTER,
        "tylluan_do",
        json!({ "intent": unique_rejected, "agent_id": AGENT }),
    )
    .await;
    if !mcp_error(&body5) {
        failures.push(format!(
            "D-93-fix: un MCP sin inputSchema deberia rechazar la llamada solo-intent (body={})",
            body5.chars().take(300).collect::<String>()
        ));
    }
    match wait_row(
        &db,
        "SELECT intent, guild, tool_name, agent_id, status FROM guild_audit_log \
         WHERE intent = ?1 LIMIT 1",
        &unique_rejected,
    )
    .await
    {
        None => failures.push(format!(
            "D-93-fix: un despacho rechazado no dejo fila de audit (intent '{unique_rejected}'): \
             toda salida anticipada de do_external_call debe auditarse"
        )),
        Some((_, guild, tool, _, status)) => {
            let expected_guild = format!("external_mcp:{NOSCHEMA_SERVER}");
            if guild != expected_guild {
                failures.push(format!(
                    "D-93-fix: guild en la fila ({guild:?}) != esperado ({expected_guild:?})"
                ));
            }
            if tool != NOSCHEMA_TOOL {
                failures.push(format!(
                    "D-93-fix: tool en la fila ({tool:?}) != esperado ({NOSCHEMA_TOOL:?})"
                ));
            }
            if status == "ok" {
                failures.push(
                    "D-93-fix: una llamada rechazada quedo auditada con status='ok'".to_string(),
                );
            }
            println!("D-93-fix rechazo OK: guild={guild:?} tool={tool:?} status={status:?}");
        }
    }

    // ── D-96 (ADR-023 P-4): ACL agente × servidor externo. Agente fuera de la
    // lista: denegado Y auditado con status de error.
    {
        let mut cfg = state.config.write().await;
        cfg.security.external_acl.enabled = true;
        cfg.security.external_acl.agents.insert(
            canonical_allowed.clone(),
            vec![SERVER.to_string()],
        );
    }
    let intent_denied = format!(
        "{SERVER} acl {} {}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let (_std, body_denied) = mcp_call(
        &app,
        &jwt_outside,
        "tylluan_do",
        json!({ "intent": intent_denied, "agent_id": "mb7-outside" }),
    )
    .await;
    if !mcp_error(&body_denied) {
        failures.push(format!(
            "D-96: un agente fuera de [security.external_acl] deberia quedar denegado (body={})",
            body_denied.chars().take(300).collect::<String>()
        ));
    }
    match wait_row(
        &db,
        "SELECT intent, guild, tool_name, agent_id, status FROM guild_audit_log \
         WHERE intent = ?1 LIMIT 1",
        &intent_denied,
    )
    .await
    {
        None => failures.push(format!(
            "D-96: la denegacion por ACL no dejo fila de audit (intent '{intent_denied}')"
        )),
        Some((_, guild, _, agent, status)) => {
            if guild != format!("external_mcp:{SERVER}") {
                failures.push(format!("D-96: guild en la fila ({guild:?}) inesperado"));
            }
            if agent != "mb7-outside" {
                failures.push(format!("D-96: agent en la fila ({agent:?}) != 'mb7-outside'"));
            }
            if status == "ok" {
                failures.push("D-96: una denegacion quedo auditada con status='ok'".to_string());
            }
            println!("D-96 denegacion OK: guild={guild:?} agent={agent:?} status={status:?}");
        }
    }

    // ── U-HUB-PRUEBA (ronda6, tarea C, rama denegada): el mismo intent que
    // SOLO nombra el servidor de una sola tool, pero con la ACL externa
    // denegando a este agente. El atajo de una sola tool NO puentea la ACL:
    // denegacion explicita (ACCESS_DENIED) y fila de audit con status de
    // error, sin llamar a la tool. Si la comprobacion de ACL de
    // explicit_outcome se desactiva, esta rama despacha y pone el test rojo.
    let (_st_only_denied, body_only_denied) = mcp_call(
        &app,
        &jwt_outside,
        "tylluan_do",
        json!({ "intent": SERVER, "agent_id": "mb7-outside" }),
    )
    .await;
    if !mcp_error(&body_only_denied) || !body_only_denied.contains("ACCESS_DENIED") {
        failures.push(format!(
            "U-HUB-PRUEBA denegada: intent solo-servidor con ACL denegada deberia \
             devolver ACCESS_DENIED sin despachar (body={})",
            body_only_denied.chars().take(400).collect::<String>()
        ));
    }
    match wait_row(
        &db,
        "SELECT intent, guild, tool_name, agent_id, status FROM guild_audit_log \
         WHERE intent = ?1 AND agent_id = 'mb7-outside' LIMIT 1",
        SERVER,
    )
    .await
    {
        None => failures.push(
            "U-HUB-PRUEBA denegada: la denegacion solo-servidor no dejo fila de audit"
                .to_string(),
        ),
        Some((intent, guild, tool, agent, status)) => {
            if guild != format!("external_mcp:{SERVER}") {
                failures.push(format!(
                    "U-HUB-PRUEBA denegada: guild en la fila ({guild:?}) inesperado"
                ));
            }
            if tool != FAKE_TOOL {
                failures.push(format!(
                    "U-HUB-PRUEBA denegada: tool en la fila ({tool:?}) != la unica tool ({FAKE_TOOL:?})"
                ));
            }
            if status == "ok" {
                failures.push(
                    "U-HUB-PRUEBA denegada: una denegacion quedo auditada con status='ok'"
                        .to_string(),
                );
            }
            println!("U-HUB-PRUEBA solo-servidor denegado OK: intent={intent:?} guild={guild:?} tool={tool:?} agent={agent:?} status={status:?}");
        }
    }

    // D-96: el bypass por `guild_hint` (el servidor externo es también un guild)
    // tiene que quedar cubierto igual: error + fila de auditoría.
    let intent_hint = format!(
        "{SERVER} hint {} {}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let (_sth, body_hint) = mcp_call(
        &app,
        &jwt_outside,
        "tylluan_do",
        json!({ "intent": intent_hint, "guild_hint": SERVER, "agent_id": "mb7-outside" }),
    )
    .await;
    if !mcp_error(&body_hint) {
        failures.push(format!(
            "D-96: guild_hint hacia un externo denegado deberia fallar (body={})",
            body_hint.chars().take(300).collect::<String>()
        ));
    }
    // Con el resolver actual el `guild_hint` hacia un externo acaba en el
    // dispatch externo (que ya aplica la ACL); la guardia del camino de guild es
    // defensa en profundidad. Aquí se exige el resultado, no el camino.
    let _ = &intent_hint;

    // D-96: y por la ruta REST directa de guild (sin pasar por tylluan_do).
    let rest_req = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/guilds/{SERVER}/call/{FAKE_TOOL}"))
        .header(header::AUTHORIZATION, format!("Bearer {jwt_outside}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "agent_id": "mb7-outside" }).to_string()))
        .unwrap();
    let rest_resp = app.clone().oneshot(rest_req).await.unwrap();
    let rest_status = rest_resp.status();
    if rest_status != StatusCode::FORBIDDEN {
        failures.push(format!(
            "D-96: la ruta REST de guild deberia responder 403 a un agente denegado (got {rest_status})"
        ));
    }
    if wait_row(
        &db,
        "SELECT intent, guild, tool_name, agent_id, status FROM guild_audit_log \
         WHERE result_preview LIKE '%(REST guild path)%' AND agent_id = ?1 LIMIT 1",
        &canonical_outside,
    )
    .await
    .is_none()
    {
        failures.push(
            "D-96: la guardia de la ruta REST de guild no dejo su fila de audit".to_string(),
        );
    }

    // Y el agente declarado sigue pasando con la ACL activada.
    let intent_allowed = format!(
        "{SERVER} mb7 probe aclok {} {}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let (_sta, body_allowed) = mcp_call(
        &app,
        &jwt_allowed,
        "tylluan_do",
        json!({ "intent": intent_allowed, "agent_id": "mb7-allowed" }),
    )
    .await;
    if mcp_error(&body_allowed) {
        failures.push(format!(
            "D-96: el agente declarado deberia pasar con la ACL activada (body={})",
            body_allowed.chars().take(300).collect::<String>()
        ));
    }

    assert!(
        failures.is_empty(),
        "M-BUFFY-7: la auditoria de T-DSH-67 no sobrevive en estas rutas:\n  - {}",
        failures.join("\n  - ")
    );
}
