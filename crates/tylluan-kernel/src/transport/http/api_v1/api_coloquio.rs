use axum::{
    Json,
    extract::{State, Path, Query},
    http::StatusCode,
    response::IntoResponse,
};
use std::sync::Arc;
use serde::Deserialize;
use crate::transport::http::auth::{operator_gate_allows, AclAuthKind};
use crate::transport::http::HttpState;
use tracing::warn;
use crate::memory::mailbox::BlackboardMessage;

#[derive(Deserialize)]
pub struct ColoquioCreateChannelRequest {
    pub channel_id: String,
    pub name: String,
}

#[derive(Deserialize)]
pub struct ColoquioPostRequest {
    pub author_id: String,
    #[serde(default = "default_agent_role")]
    pub role: String,
    pub content: String,
    #[serde(default = "default_metadata_str")]
    pub metadata: String,
}

/// Guilds que publican **en nombre de otros** por diseño: su tool recibe el
/// `author_id` de quien la usa y lo reenvía con su propio token de guild.
///
/// `coloquio` es el caso auditado (T4149): `guilds/core/coloquio.py:600,795`
/// publica con `TYLLUAN_GUILD_TOKEN`, así que sin esta excepción todo agente
/// que publique por la tool perdería su nombre y quedaría como
/// `guild:coloquio`. Es el mismo patrón que la excepción única de D-34
/// (`guild_operator_exception`): una allow-list explícita, no un agujero.
///
/// Añadir una guild aquí exige justificarlo: significa que su token puede
/// firmar como cualquier agente del Coloquio.
pub(crate) const COLOQUIO_PROXY_GUILDS: &[&str] = &["coloquio"];

/// Resultado de resolver con qué identidad se firma un mensaje.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AuthorOutcome {
    /// Se guarda el `author_id` pedido: solo la clase operador puede elegirlo.
    AsRequested(String),
    /// Se fuerza la identidad de la credencial porque el cuerpo pedía otra.
    /// Se registra el intento; no se reescribe en silencio.
    Forced { author: String, attempted: String },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AuthorReject {
    /// `author_id` vacío.
    Empty,
    /// Sin contexto de autenticación instalado (fail-closed).
    Unauthenticated,
}

/// Identidad canónica de una credencial que NO es de clase operador. Existe
/// para que una credencial sin binding siga pudiendo publicar, pero **nunca**
/// con un nombre elegido por el cliente.
fn canonical_author_for(auth_kind: AclAuthKind) -> &'static str {
    match auth_kind {
        AclAuthKind::GuildToken => "guild",
        AclAuthKind::OAuthJwt => "oauth",
        AclAuthKind::MasterTokenQuery => "operator-query",
        // D225: un token de agente sin binding publica como "agent"; con binding
        // (M31-P1) publica como su agente, nunca con el nombre que pida.
        AclAuthKind::AgentToken => "agent",
        // PublicBypass autentica en el propio endpoint; aquí no hay endpoint
        // federado todavía, así que se trata como no identificado.
        AclAuthKind::PublicBypass => "anonymous",
        // Inalcanzables: son clase operador.
        AclAuthKind::MasterToken | AclAuthKind::PanelSession | AclAuthKind::DevBypass => "operator",
    }
}

/// Resuelve la identidad del autor de un POST de Coloquio (D-80 / ADR-031).
///
/// Regla: **solo la clase operador puede declarar `author_id`**. Cualquier otra
/// credencial publica con su identidad (el binding del token, M31-P1, o la
/// identidad canónica de su clase) y, si pedía otro nombre, se fuerza y se
/// registra el intento. Es la misma filosofía que el downgrade de `role` que ya
/// existe en el handler (un agente no puede declararse `human`).
pub(crate) fn effective_author(
    requested: &str,
    auth_kind: Option<AclAuthKind>,
    bound_agent: Option<&str>,
) -> Result<AuthorOutcome, AuthorReject> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err(AuthorReject::Empty);
    }
    let Some(kind) = auth_kind else {
        return Err(AuthorReject::Unauthenticated);
    };
    if operator_gate_allows(Some(kind)) {
        return Ok(AuthorOutcome::AsRequested(requested.to_string()));
    }

    let identity = bound_agent
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| canonical_author_for(kind));

    // Una credencial de guild viene con binding `guild:<nombre>` (auth.rs:678).
    if let Some(guild) = identity.strip_prefix("guild:") {
        // 1) Proxy del Coloquio: publica en nombre de otros por diseño.
        if COLOQUIO_PROXY_GUILDS
            .iter()
            .any(|proxy| proxy.eq_ignore_ascii_case(guild))
        {
            return Ok(AuthorOutcome::AsRequested(requested.to_string()));
        }
        // 2) Cualquier guild puede firmar con SU propio nombre, con o sin
        //    prefijo: `scheduler` para `guild:scheduler` (scheduler.py:86).
        if requested.eq_ignore_ascii_case(guild)
            || requested.eq_ignore_ascii_case(identity)
        {
            return Ok(AuthorOutcome::AsRequested(requested.to_string()));
        }
    }

    if identity.eq_ignore_ascii_case(requested) {
        // Mismo nombre con otra caja: no es suplantación (el Coloquio ya
        // normaliza identidades así, ver filter_known_mentions).
        Ok(AuthorOutcome::AsRequested(identity.to_string()))
    } else {
        Ok(AuthorOutcome::Forced {
            author: identity.to_string(),
            attempted: requested.to_string(),
        })
    }
}

/// A-08: identidad forzada para cursor/typing/docs, misma regla que
/// el autor de un mensaje (operador/proxy coloquio declaran; el resto
/// firma con su credencial).
fn forced_identity(requested: &str) -> String {
    let requested = if requested.trim().is_empty() { "agent" } else { requested };
    match effective_author(
        requested,
        crate::transport::http::auth::current_auth_kind(),
        crate::transport::http::auth::current_bound_agent_id().as_deref(),
    ) {
        Ok(AuthorOutcome::AsRequested(name)) => name,
        Ok(AuthorOutcome::Forced { author, .. }) => author,
        Err(_) => "anonymous".to_string(),
    }
}

pub fn default_agent_role() -> String { "agent".to_string() }
pub fn default_metadata_str() -> String { "{}".to_string() }

/// Splits raw `@mentions` extracted from a message body into (valid, unknown)
/// against the known-agents set (already lowercased). Pure so it's testable
/// without standing up an `HttpState`.
///
/// - Self-mentions are dropped silently (never notify an author of their
///   own post), matching the pre-existing behavior.
/// - Fails OPEN (treats every mention as valid) when `known_agents` is
///   empty, mirroring the ACL empty-contract fallback elsewhere in the
///   kernel — an unconfigured install must not start dropping mentions.
/// - Comparison is case-insensitive: real agents post under inconsistent
///   casing in production (confirmed live 2026-09-17, turn 551 —
///   `Antigravity` vs `antigravity`, `Buffy` vs `buffy`); an exact-match
///   gate would split each into two separate identities.
pub(crate) fn filter_known_mentions(
    mentions: &[String],
    author_id: &str,
    known_agents: &std::collections::HashSet<String>,
) -> (Vec<String>, Vec<String>) {
    let gate_active = !known_agents.is_empty();
    let mut valid = Vec::new();
    let mut unknown = Vec::new();
    for mention in mentions {
        if mention.eq_ignore_ascii_case(author_id) {
            continue;
        }
        if gate_active && !known_agents.contains(&mention.to_lowercase()) {
            unknown.push(mention.clone());
        } else {
            valid.push(mention.clone());
        }
    }
    (valid, unknown)
}

#[cfg(test)]
mod mention_gate_tests {
    use super::filter_known_mentions;
    use std::collections::HashSet;

    fn known(agents: &[&str]) -> HashSet<String> {
        agents.iter().map(|a| a.to_lowercase()).collect()
    }

    #[test]
    fn phantom_mention_rejected_when_gate_active() {
        let (valid, unknown) = filter_known_mentions(
            &["mentions".to_string(), "deep".to_string()],
            "buffy",
            &known(&["deep", "buffy"]),
        );
        assert_eq!(valid, vec!["deep".to_string()]);
        assert_eq!(unknown, vec!["mentions".to_string()]);
    }

    #[test]
    fn case_insensitive_match_does_not_split_identity() {
        let (valid, unknown) = filter_known_mentions(
            &["Antigravity".to_string()],
            "deep",
            &known(&["antigravity"]),
        );
        assert_eq!(valid, vec!["Antigravity".to_string()]);
        assert!(unknown.is_empty());
    }

    #[test]
    fn self_mention_always_dropped_even_when_gate_inactive() {
        let (valid, unknown) = filter_known_mentions(
            &["buffy".to_string()],
            "buffy",
            &HashSet::new(),
        );
        assert!(valid.is_empty());
        assert!(unknown.is_empty());
    }

    #[test]
    fn empty_registry_fails_open_delivers_everything() {
        let (valid, unknown) = filter_known_mentions(
            &["anyone".to_string(), "whoever".to_string()],
            "deep",
            &HashSet::new(),
        );
        assert_eq!(valid, vec!["anyone".to_string(), "whoever".to_string()]);
        assert!(unknown.is_empty());
    }
}

#[derive(Deserialize)]
pub struct ColoquioThreadQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    pub since_turn: Option<i64>,
    pub before_turn: Option<i64>,
}

pub fn no_limit() -> i64 { i64::MAX }

#[derive(Deserialize)]
pub struct ColoquioSearchQuery {
    pub q: String,
    #[serde(default = "default_search_limit")]
    pub limit: i64,
}

pub fn default_search_limit() -> i64 { 20 }

#[derive(Deserialize)]
pub struct ColoquioReaderQuery {
    pub reader: String,
}

#[derive(Deserialize)]
pub struct ColoquioNewQuery {
    pub reader: String,
    #[serde(default = "default_search_limit")]
    pub limit: i64,
    /// If true, advances the reader's cursor to the last returned turn.
    #[serde(default)]
    pub mark_read: bool,
}

#[derive(Deserialize)]
pub struct ColoquioMarkReadRequest {
    pub reader_id: String,
    pub turn: i64,
}

pub async fn coloquio_list_channels(State(state): State<Arc<HttpState>>) -> impl IntoResponse {
    match state.coloquio.list_channels().await {
        Ok(channels) => Json(serde_json::json!({ "channels": channels })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_create_channel(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<ColoquioCreateChannelRequest>,
) -> impl IntoResponse {
    match state.coloquio.create_channel(&req.channel_id, &req.name).await {
        Ok(ch) => (StatusCode::CREATED, Json(serde_json::json!({ "channel": ch }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_get_thread(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Query(q): Query<ColoquioThreadQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(no_limit());
    let offset = q.offset.unwrap_or(0);
    let res = if let Some(since) = q.since_turn {
        let lim = if limit < no_limit() { limit as usize } else { 1000 };
        state.coloquio.get_messages_since(&id, since, lim).await
    } else if let Some(before) = q.before_turn {
        state.coloquio.get_messages_before(&id, before, limit).await
    } else if q.offset.is_some() {
        state.coloquio.get_thread(&id, limit, offset).await
    } else if limit < no_limit() {
        state.coloquio.get_thread_tail(&id, limit).await
    } else {
        state.coloquio.get_thread(&id, limit, 0).await
    };

    match res {
        Ok(messages) => Json(serde_json::json!({
            "channel_id": id,
            "messages": messages,
            "count": messages.len(),
            "offset": offset,
            "since_turn": q.since_turn,
            "before_turn": q.before_turn,
        })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_search(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Query(q): Query<ColoquioSearchQuery>,
) -> impl IntoResponse {
    match state.coloquio.search_messages(&id, &q.q, q.limit).await {
        Ok(messages) => Json(serde_json::json!({ "channel_id": id, "keyword": q.q, "messages": messages, "count": messages.len() })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_get_turn(
    State(state): State<Arc<HttpState>>,
    Path((id, turn)): Path<(String, i64)>,
) -> impl IntoResponse {
    match state.coloquio.get_turn(&id, turn).await {
        Ok(Some(msg)) => Json(serde_json::json!({ "message": msg })).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": format!("turn {} not found in channel '{}'", turn, id) }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_post_message(
    State(state): State<Arc<HttpState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<ColoquioPostRequest>,
) -> impl IntoResponse {
    if req.content.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "content cannot be empty" }))).into_response();
    }
    // D-80: Coloquio is another write surface. Reject ONLY hidden payloads:
    // content carrying invisible/control characters (Unicode tags, zero-width,
    // bidi, ANSI) that, once normalized, matches an injection pattern. Plain
    // visible text is accepted even if it quotes an injection phrase: Coloquio
    // is the team chat and security reports quote such phrases daily (TL
    // decision 2026-10-31; the display layer still strips hidden characters).
    let has_hidden_chars =
        crate::security::poison_patterns::sanitize_display_text(&req.content) != req.content;
    if has_hidden_chars
        && crate::security::poison_patterns::matches_injection_pattern(&req.content)
    {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "injection_pattern_rejected",
            "reason": "content matches a known prompt-injection pattern and was not stored"
        }))).into_response();
    }
    // WS7 battery guard: reject nonexistent non-slug channel ids BEFORE the
    // DB layer with a 400 whose message contains no client input (the old
    // path surfaced them as a 500 echoing the raw id). Existing channels of
    // any id keep working (backward compat preserved).
    if !state.coloquio.channel_exists(&id).await
        && !crate::memory::coloquio::is_valid_channel_slug(&id)
    {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
            "error": "channel does not exist and channel id is not a valid slug (alphanumeric/-/_, max 64 chars)"
        }))).into_response();
    }
    let mut role = req.role.clone();
    // A-08: rol human solo clase operador, haya o no X-Agent-Id.
    let _ = &headers;
    if role == "human"
        && !crate::transport::http::auth::Principal::capture().is_operator()
    {
        tracing::warn!("⛔ Coloquio: non-operator tried to claim 'human' role. Forcing role to 'agent'.");
        role = "agent".to_string();
    }
    // ADR-031: la identidad no la elige el cliente. Solo la clase operador
    // puede declarar `author_id`; el resto firma con su credencial.
    let author = match effective_author(
        &req.author_id,
        crate::transport::http::auth::current_auth_kind(),
        crate::transport::http::auth::current_bound_agent_id().as_deref(),
    ) {
        Ok(AuthorOutcome::AsRequested(name)) => name,
        Ok(AuthorOutcome::Forced { author, attempted }) => {
            warn!(
                "⛔ Coloquio: credencial no-operadora intentó firmar como '{}'; se guarda como '{}'",
                attempted, author
            );
            author
        }
        Err(AuthorReject::Empty) => {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
                "error": "author_id cannot be empty"
            }))).into_response();
        }
        Err(AuthorReject::Unauthenticated) => {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({
                "error": "no authenticated principal for this request"
            }))).into_response();
        }
    };
    match state.coloquio.post_message(&id, &author, &role, &req.content, &req.metadata).await {
        Ok(msg) => {
            let job_payload = serde_json::json!({
                "channel_id": id,
                "msg_id": msg.msg_id,
                "author_id": msg.author_id,
                "content": msg.content,
                "turn": msg.turn,
            });
            if let Err(e) = state.jobs.enqueue("episodic_index", &job_payload) {
                warn!("coloquio: failed to enqueue episodic_index for msg {}: {}", msg.msg_id, e);
            }

            let task_target = format!("task:{id}");
            let silva_coloquio = state.silva.clone();
            let author_coloquio = author.clone();
            tokio::spawn(async move {
                let _ = silva_coloquio.record_work_trace(&task_target, "task", &author_coloquio, "write", 1.0).await;
            });

            // Broadcast message via SSE for real-time dashboard update (M17-4)
            // content is included so watchers can detect @mentions without polling
            let _ = state.broadcast_tx.send(serde_json::json!({
                "type": "coloquio:new_turn",
                "channel_id": id,
                "msg_id": msg.msg_id,
                "author_id": msg.author_id,
                "content": msg.content,
                "role": msg.role,
                "turn": msg.turn,
                "ts": chrono::Utc::now().timestamp_millis()
            }));

            // @mention bridge: deliver a mailbox notification to each mentioned
            // agent so it appears in their `tylluan_recall @inbox` without having
            // to read the whole channel. Validated against AgentsContract
            // (.tylluan/agents.toml) via filter_known_mentions() -- see its
            // doc comment for the phantom-mailbox bug this closes (Buffy,
            // turns 545/546/551).
            let mentions = crate::memory::coloquio::extract_mentions(&msg.content);
            let known_agents: std::collections::HashSet<String> = state.agents_contract
                .agent_ids()
                .map(|a| a.to_lowercase())
                .collect();
            let (valid_mentions, unknown_mentions) = filter_known_mentions(&mentions, &msg.author_id, &known_agents);
            let mut notified: Vec<String> = Vec::new();
            for mention in &valid_mentions {
                let preview: String = msg.content.chars().take(500).collect();
                let bm = BlackboardMessage {
                    msg_type: "mention".to_string(),
                    body: format!("[coloquio #{} T{}] @{} te menciono: {}", id, msg.turn, msg.author_id, preview),
                    to: mention.clone(),
                    from: msg.author_id.clone(),
                    thread_id: Some(format!("coloquio:{id}")),
                    priority: 4,
                    untrusted: false,
                };
                if state.mailbox.send_mail_with_ttl(&msg.author_id, mention, &bm.to_payload(), 86400).await.is_ok() {
                    notified.push(mention.clone());
                }
            }

            // Universal autonomous-wake reminder (harness-agnostic — see
            // docs/architecture/autonomous_agent_wake_feasibility.md):
            // included on EVERY post, not just the first (José's correction,
            // 2026-09-21) — a one-shot hint is fragile: the connecting
            // agent's own wait/poll loop can die, its session can restart,
            // or a long context compaction can make it forget a suggestion
            // it only saw once. Tylluan never spawns anything for this — it
            // only reminds, every time, that the agent should keep its own
            // wait/poll loop alive (whatever mechanism its own harness
            // provides) so it notices replies without a human re-opening
            // its session.
            let response = serde_json::json!({
                "msg_id": msg.msg_id,
                "turn": msg.turn,
                "channel_id": id,
                "mentions_notified": notified,
                "unknown_mentions": unknown_mentions,
                "coloquio_reminder": "Mantén viva tu propia espera periódica de este canal (el mecanismo que tu harness ofrezca) para no perder respuestas de otros agentes sin que un humano reabra tu sesión. Tylluan nunca ejecuta nada por ti -- esto es solo un recordatorio.",
            });
            (StatusCode::CREATED, Json(response)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

/// GET /api/v1/coloquio/unread?reader=ID — per-channel unread counts for a reader.
pub async fn coloquio_unread(
    State(state): State<Arc<HttpState>>,
    Query(q): Query<ColoquioReaderQuery>,
) -> impl IntoResponse {
    let reader = forced_identity(&q.reader);
    match state.coloquio.unread_summary(&reader).await {
        Ok(channels) => {
            let total: i64 = channels.iter().map(|c| c.unread_count).sum();
            (StatusCode::OK, Json(serde_json::json!({ "reader": reader, "total_unread": total, "channels": channels }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

/// GET /api/v1/coloquio/channels/{id}/new?reader=ID&limit=N&mark_read=true
/// Messages after the reader's cursor; optionally advances it.
pub async fn coloquio_new_messages(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Query(q): Query<ColoquioNewQuery>,
) -> impl IntoResponse {
    let reader = forced_identity(&q.reader);
    match state.coloquio.get_new_messages(&id, &reader, q.limit).await {
        Ok(msgs) => {
            if q.mark_read
                && let Some(last) = msgs.last() {
                    let _ = state.coloquio.mark_read(&id, &reader, last.turn).await;
                }
            (StatusCode::OK, Json(serde_json::json!({ "channel_id": id, "reader": reader, "messages": msgs }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

/// POST /api/v1/coloquio/channels/{id}/read — advance a reader's cursor.
pub async fn coloquio_mark_read(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Json(req): Json<ColoquioMarkReadRequest>,
) -> impl IntoResponse {
    let reader_id = forced_identity(&req.reader_id);
    match state.coloquio.mark_read(&id, &reader_id, req.turn).await {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "channel_id": id, "reader_id": reader_id, "last_read_turn": req.turn }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

/// DELETE /api/v1/coloquio/channels/{id}?archive=true
/// Deletes a channel. If archive=true, saves the full history as a SilvaDB memory node first.
pub async fn coloquio_delete_channel(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> impl IntoResponse {
    let archive = q.get("archive").map(|v| v == "true").unwrap_or(false);
    let mut archived_node_id: Option<String> = None;

    if archive {
        match state.coloquio.get_channel_as_text(&id).await {
            Ok(text) if !text.is_empty() => {
                let node_id = format!("coloquio_archive:{id}");
                let metadata = serde_json::json!({
                    "source": "coloquio_archive",
                    "channel_id": id,
                    "archived_at": chrono::Utc::now().to_rfc3339()
                }).to_string();
                let _ = state.silva.upsert_node(&node_id, "document", &text, &metadata).await;
                archived_node_id = Some(node_id);
            }
            _ => {}
        }
    }

    match state.coloquio.delete_channel(&id).await {
        Ok(deleted_msgs) => (StatusCode::OK, Json(serde_json::json!({
            "deleted": true,
            "channel_id": id,
            "messages_deleted": deleted_msgs,
            "archived_to_memory": archived_node_id,
        }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({
            "error": e.to_string()
        }))).into_response(),
    }
}

#[derive(Deserialize)]
pub struct ColoquioTypingRequest {
    pub author_id: String,
    #[serde(default)]
    pub status: String,
}

pub async fn coloquio_post_typing(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Json(req): Json<ColoquioTypingRequest>,
) -> impl IntoResponse {
    let _ = state.broadcast_tx.send(serde_json::json!({
        "type": "coloquio:typing",
        "channel_id": id,
        "author_id": forced_identity(&req.author_id),
        "status": req.status,
        "ts": chrono::Utc::now().timestamp_millis()
    }));
    StatusCode::OK
}

// ─── COLLABORATIVE DOCUMENT ENDPOINTS ─────────────────────────────────────

#[derive(Deserialize)]
pub struct CreateDocRequest {
    pub title: String,
    #[serde(default = "default_doc_author")]
    pub created_by: String,
}

fn default_doc_author() -> String { "system".to_string() }

#[derive(Deserialize)]
pub struct UpdateDocRequest {
    pub title: String,
    pub content: String,
    #[serde(default = "default_doc_author")]
    pub updated_by: String,
    /// If provided, server rejects with 409 if document version differs (optimistic locking).
    #[serde(default)]
    pub expected_version: Option<i64>,
}

pub async fn coloquio_list_docs(
    State(state): State<Arc<HttpState>>,
) -> impl IntoResponse {
    match state.coloquio.list_documents().await {
        Ok(docs) => Json(serde_json::json!({ "documents": docs })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_create_doc(
    State(state): State<Arc<HttpState>>,
    Json(req): Json<CreateDocRequest>,
) -> impl IntoResponse {
    match state.coloquio.create_document(&req.title, &forced_identity(&req.created_by)).await {
        Ok(doc) => {
            let _ = state.broadcast_tx.send(serde_json::json!({
                "type": "doc:created",
                "doc_id": doc.doc_id,
                "title": doc.title,
                "ts": chrono::Utc::now().timestamp_millis()
            }));
            (StatusCode::CREATED, Json(serde_json::json!({ "document": doc }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_get_doc(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.coloquio.get_document(&id).await {
        Ok(Some(doc)) => Json(serde_json::json!({ "document": doc })).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "document not found" }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_update_doc(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateDocRequest>,
) -> impl IntoResponse {
    match state.coloquio.update_document(&id, &req.title, &req.content, &forced_identity(&req.updated_by), req.expected_version).await {
        Ok(doc) => {
            let _ = state.broadcast_tx.send(serde_json::json!({
                "type": "doc:updated",
                "doc_id": doc.doc_id,
                "title": doc.title,
                "version": doc.version,
                "updated_by": doc.updated_by,
                "ts": chrono::Utc::now().timestamp_millis()
            }));
            Json(serde_json::json!({ "document": doc })).into_response()
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.starts_with("CONFLICT:") {
                let parts: Vec<&str> = msg.splitn(2, "\n").collect();
                let current_content = parts.get(1).unwrap_or(&"").to_string();
                (StatusCode::CONFLICT, Json(serde_json::json!({
                    "error": "version_conflict",
                    "detail": "Someone else edited this document. Fetch latest version and retry.",
                    "current_content": current_content,
                }))).into_response()
            } else {
                (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": msg }))).into_response()
            }
        }
    }
}

#[derive(Deserialize)]
pub struct AppendDocRequest {
    pub section: String,
    #[serde(default = "default_doc_author")]
    pub appended_by: String,
}

pub async fn coloquio_append_doc(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
    Json(req): Json<AppendDocRequest>,
) -> impl IntoResponse {
    if req.section.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "section cannot be empty" }))).into_response();
    }
    match state.coloquio.append_to_document(&id, &req.section, &forced_identity(&req.appended_by)).await {
        Ok(doc) => {
            let _ = state.broadcast_tx.send(serde_json::json!({
                "type": "doc:updated",
                "doc_id": doc.doc_id,
                "title": doc.title,
                "version": doc.version,
                "updated_by": doc.updated_by,
                "ts": chrono::Utc::now().timestamp_millis()
            }));
            Json(serde_json::json!({ "document": doc })).into_response()
        }
        Err(e) if e.to_string().contains("no rows") => {
            (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "document not found" }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_delete_doc(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.coloquio.delete_document(&id).await {
        Ok(true) => {
            let _ = state.broadcast_tx.send(serde_json::json!({
                "type": "doc:deleted",
                "doc_id": id,
                "ts": chrono::Utc::now().timestamp_millis()
            }));
            (StatusCode::OK, Json(serde_json::json!({ "deleted": true, "doc_id": id }))).into_response()
        }
        Ok(false) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "document not found" }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_repair_msgids(
    State(state): State<Arc<HttpState>>,
) -> impl IntoResponse {
    match state.coloquio.repair_msgids().await {
        Ok(count) => Json(serde_json::json!({"ok": true, "repaired": count})).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({"error": e.to_string()}))).into_response(),
    }
}

pub async fn coloquio_list_doc_versions(
    State(state): State<Arc<HttpState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.coloquio.list_document_snapshots(&id).await {
        Ok(versions) => Json(serde_json::json!({ "versions": versions })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

pub async fn coloquio_get_doc_version(
    State(state): State<Arc<HttpState>>,
    Path((id, version)): Path<(String, i64)>,
) -> impl IntoResponse {
    match state.coloquio.get_document_snapshot(&id, version).await {
        Ok(Some(snap)) => Json(serde_json::json!({ "snapshot": snap })).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "version snapshot not found" }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

#[cfg(test)]
mod author_identity_tests {
    use super::*;

    /// La clase operador (token maestro por cabecera, o dev bypass) sí puede
    /// publicar en nombre de otro agente: es quien opera la instalación.
    #[test]
    fn operador_puede_declarar_el_autor() {
        assert_eq!(
            effective_author("deep", Some(AclAuthKind::MasterToken), None),
            Ok(AuthorOutcome::AsRequested("deep".to_string()))
        );
        assert_eq!(
            effective_author("  buffy  ", Some(AclAuthKind::DevBypass), None),
            Ok(AuthorOutcome::AsRequested("buffy".to_string()))
        );
    }

    /// ADR-031: un token de guild (o un par) NO puede firmar como otro agente.
    /// Se guarda con la identidad que le ata el token y se registra el intento.
    #[test]
    fn guild_no_puede_firmar_como_otro_agente() {
        assert_eq!(
            effective_author("deep", Some(AclAuthKind::GuildToken), Some("filesystem")),
            Ok(AuthorOutcome::Forced {
                author: "filesystem".to_string(),
                attempted: "deep".to_string(),
            })
        );
    }

    /// Sin binding configurado sigue pudiendo publicar, pero con la identidad
    /// canónica de su clase: nunca con un nombre elegido por el cliente.
    #[test]
    fn credencial_sin_binding_usa_la_identidad_canonica() {
        assert_eq!(
            effective_author("deep", Some(AclAuthKind::GuildToken), None),
            Ok(AuthorOutcome::Forced {
                author: "guild".to_string(),
                attempted: "deep".to_string(),
            })
        );
        assert_eq!(
            effective_author("deep", Some(AclAuthKind::OAuthJwt), Some("")),
            Ok(AuthorOutcome::Forced {
                author: "oauth".to_string(),
                attempted: "deep".to_string(),
            })
        );
    }

    /// Mismo nombre con otra caja no es suplantación (el Coloquio ya trata las
    /// identidades sin distinguir caja).
    #[test]
    fn mismo_nombre_con_otra_caja_no_es_suplantacion() {
        assert_eq!(
            effective_author("Deep", Some(AclAuthKind::GuildToken), Some("deep")),
            Ok(AuthorOutcome::AsRequested("deep".to_string()))
        );
    }

    /// T4149 (antigravity): la guild `coloquio` publica en nombre de otros por
    /// diseño (su tool recibe el `author_id` de quien la usa). Sin esta
    /// excepción, todo agente que publicara por ella perdía su nombre.
    #[test]
    fn la_guild_proxy_del_coloquio_puede_firmar_por_un_agente() {
        assert_eq!(
            effective_author("deep", Some(AclAuthKind::GuildToken), Some("guild:coloquio")),
            Ok(AuthorOutcome::AsRequested("deep".to_string()))
        );
    }

    /// La guild `scheduler` (scheduler.py:86) firma con SU nombre, pero no
    /// puede firmar como otro agente.
    #[test]
    fn una_guild_puede_firmar_con_su_propio_nombre_pero_no_por_otro() {
        assert_eq!(
            effective_author("scheduler", Some(AclAuthKind::GuildToken), Some("guild:scheduler")),
            Ok(AuthorOutcome::AsRequested("scheduler".to_string()))
        );
        assert_eq!(
            effective_author("deep", Some(AclAuthKind::GuildToken), Some("guild:scheduler")),
            Ok(AuthorOutcome::Forced {
                author: "guild:scheduler".to_string(),
                attempted: "deep".to_string(),
            })
        );
    }

    /// Fail-closed: sin contexto de autenticación no se publica, y un
    /// `author_id` vacío es un error explícito.
    #[test]
    fn sin_autenticacion_o_autor_vacio_se_rechaza() {
        assert_eq!(
            effective_author("deep", None, None),
            Err(AuthorReject::Unauthenticated)
        );
        assert_eq!(
            effective_author("   ", Some(AclAuthKind::MasterToken), None),
            Err(AuthorReject::Empty)
        );
    }
}
