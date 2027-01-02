//! Node CRUD, embeddings, state mutations, and listing operations.
//! M17-4: Drift Guard — summary/synthesis/agent_summary cannot be created
//! through the public API. Internal modules (graph_rag, consensus, agent_memory)
//! use allow_drift=true to bypass.

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use tracing::{debug, info, warn};
use chrono::Utc;
use std::collections::HashMap;
use crate::memory::louvain::WeightedGraph;
use super::{GraphNode, NodeTrace};

/// Per-node recall metadata fetched by `SilvaDB::get_confidence_and_source_batch`:
/// (confidence, source, author, evidence_url). Defaults for ids with no row:
/// (1.0, None, None, None) — same fallback as the per-id getters.
pub type ConfidenceSourceRow = (f64, Option<String>, Option<String>, Option<String>);

/// Fila de autoridad de un padre de linaje (oleada 1.5).
type ParentAuthorityRow = (String, i64, Option<String>, Option<String>, Option<String>, i64, Option<String>);
/// Fila de autoridad del nodo existente en un upsert (oleada 1.5/1.6).
type ExistingAuthorityRow = (String, i64, Option<String>, Option<String>, Option<String>, i64, Option<String>, Option<i64>, Option<i64>);
/// Fila de autoridad/vigencia en `update_node_content` (oleada 1.6).
type UpdateAuthorityRow = (i64, Option<String>, Option<String>, i64, Option<i64>, Option<i64>, Option<String>);

/// One quarantined node as the operator panel sees it (D-12).
/// `created_at` is already epoch seconds: the column is TEXT, the contract is int.
pub struct QuarantinedNodeRow {
    pub id: String,
    pub content: String,
    pub quarantine_reason: String,
    pub provenance: String,
    pub agent_id: Option<String>,
    pub created_at: i64,
}

/// U-REINDEX-FK: ¿es un fallo de FOREIGN KEY de SQLite?
/// Extended code 787 = SQLITE_CONSTRAINT_FOREIGNKEY (19 | 3<<8); el
/// mensaje es respaldo por si un build futuro no trae el extended code.
/// El skip además exige que el nodo no exista, así que un falso positivo
/// aquí nunca traga un error con el nodo presente.
fn es_error_fk(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(f, _) if f.extended_code.get() == 787)
        || e.to_string().contains("FOREIGN KEY")
}

fn read_timestamp(row: &rusqlite::Row, idx: usize) -> rusqlite::Result<Option<String>> {
    match row.get::<_, rusqlite::types::Value>(idx)? {
        rusqlite::types::Value::Text(s) => Ok(Some(s)),
        rusqlite::types::Value::Integer(i) => {
            let secs = if i > 1_000_000_000_000 { i / 1000 } else { i };
            Ok(Some(chrono::DateTime::from_timestamp(secs, 0)
                .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
                .unwrap_or_else(|| secs.to_string())))
        }
        rusqlite::types::Value::Null => Ok(None),
        _ => Ok(None),
    }
}

/// Options for node writes that go beyond the basic upsert.
pub struct NodeWriteOptions<'a> {
    pub valid_from: Option<i64>,
    pub valid_until: Option<i64>,
    pub allow_drift: bool,
    pub provenance: &'a str,
    /// J-8: hierarchical scope tag, e.g. "user:alice/session:s1/agent:claude".
    /// None = unscoped (visible regardless of scope filtering).
    pub owner_scope: Option<&'a str>,
    /// M40-P4: explicit source — where the knowledge originated
    /// (e.g. "user_conversation", "documentation", "observation").
    pub source: Option<&'a str>,
    /// M40-P4: explicit author — which agent/user created this
    /// (e.g. "tylluan", "agent:deep", "user:forja").
    pub author: Option<&'a str>,
    /// M40-P4: link to original evidence (URL, file path, commit hash).
    pub evidence_url: Option<&'a str>,
    /// ADR-019 step 2: this write came from a federation peer. On conflict the
    /// upsert must NEVER change `protected` nor the weight of the existing
    /// node (a peer-approved node cannot unprotect or boost local rows).
    pub federation_ingest: bool,
    /// Oleada 1.5: credencial de canal autenticado. Solo la pone código
    /// del kernel (`with_credential` es pub(crate)); si está, la autoridad
    /// sale de su techo y no de la etiqueta `provenance`.
    pub(crate) channel_credential: Option<crate::memory::authority::ChannelCredential>,
    /// Oleada 1.5: padres de linaje si es una derivación. Derivar nunca
    /// eleva: autoridad = min(techo, padres).
    pub(crate) parents: Vec<String>,
    /// T-DSH-166: un re-upsert (p. ej. relectura del flywheel de Coloquio) no
    /// debe cambiar el peso de un nodo ya existente. A diferencia de
    /// `federation_ingest`, es para escrituras locales internas que reescriben
    /// el mismo id sin querer revivir su decaimiento.
    pub preserve_weight: bool,
    /// Paso 1, mejoras medias TL 28-dic: revive del operador y guardar
    /// en la MISMA transaccion. Solo lo pone codigo del kernel tras su
    /// puerta de operador (`pub(crate)`): quita solo la marca del id
    /// (las `#vN` quedan) y si el guardar falla, la marca no se pierde.
    pub(crate) operator_revive: bool,
}

impl<'a> NodeWriteOptions<'a> {
    pub fn new(provenance: &'a str) -> Self {
        Self { valid_from: None, valid_until: None, allow_drift: false, provenance, owner_scope: None, source: None, author: None, evidence_url: None, federation_ingest: false, preserve_weight: false, operator_revive: false, channel_credential: None, parents: Vec::new() }
    }
    pub fn drift_allowed(mut self, yes: bool) -> Self {
        self.allow_drift = yes;
        self
    }
    pub fn valid_until(mut self, until: Option<i64>) -> Self {
        self.valid_until = until;
        self
    }

    pub fn valid_from(mut self, from: Option<i64>) -> Self {
        self.valid_from = from;
        self
    }
    pub fn owner_scope(mut self, scope: Option<&'a str>) -> Self {
        self.owner_scope = scope;
        self
    }
    /// M40-P4: set explicit source (where knowledge originated).
    pub fn source(mut self, s: Option<&'a str>) -> Self {
        self.source = s;
        self
    }
    /// M40-P4: set explicit author (which agent/user created this).
    pub fn author(mut self, a: Option<&'a str>) -> Self {
        self.author = a;
        self
    }
    /// M40-P4: set evidence URL (link to original evidence).
    pub fn evidence_url(mut self, url: Option<&'a str>) -> Self {
        self.evidence_url = url;
        self
    }
    /// ADR-019 step 2: mark this write as federation peer ingestion.
    pub fn federation_ingest(mut self) -> Self {
        self.federation_ingest = true;
        self
    }
    pub(crate) fn with_credential(mut self, cred: crate::memory::authority::ChannelCredential) -> Self {
        self.channel_credential = Some(cred);
        self
    }
    pub(crate) fn with_parents(mut self, parents: Vec<String>) -> Self {
        self.parents = parents;
        self
    }
    /// T-DSH-166: no tocar el peso de un nodo existente en el ON CONFLICT.
    pub fn preserve_weight(mut self, yes: bool) -> Self {
        self.preserve_weight = yes;
        self
    }
    /// Revive + guardar atomico (ver campo). Solo kernel: la puerta de
    /// operador la pone el llamador antes de construir las opciones.
    pub(crate) fn operator_revive(mut self, yes: bool) -> Self {
        self.operator_revive = yes;
        self
    }
}

/// Group of edges by (source, type) — used in supersession logic.
type EdgeGroupMap = std::collections::HashMap<(String, String), Vec<(String, Option<i64>)>>;

/// Node types that are generated by internal cognitive modules (GraphRAG, Consensus, AgentMemory).
/// These MUST NOT be created through the public API (HTTP ingest, tylluan_remember, guilds)
/// to prevent "drift de consolidación" — auto-generated summaries being re-ingested as facts.
pub const DRIFT_SENSITIVE_TYPES: &[&str] = &["summary", "synthesis", "agent_summary"];

/// Explicit marker for vectors produced before engine traceability existed
/// (TL decision 2026-10-05: NEVER invent provenance). The boot migration in
/// schema.rs stamps every NULL `model_hash` with this value, and
/// `get_stale_embeddings` deliberately does NOT count it as a hash mismatch —
/// unknown rows stay unknown until something else (model_name change, missing
/// sparse signature) legitimately makes them stale.
pub const MODEL_HASH_UNKNOWN: &str = "unknown-pre-hash";
impl super::SilvaDB {
    fn normalize_topic_key(&self, topic: &str) -> String {
        topic.trim()
            .replace("\\\"", "")
            .replace("\"", "")
            .to_string()
    }

    /// Upsert a node through the PUBLIC API (drift-guarded).
    /// Rejects drift-sensitive types (summary, synthesis, agent_summary).
    /// Internal cognitive modules call `upsert_node_with_validity` directly with allow_drift=true.
    pub async fn upsert_node(
        &self,
        id: &str,
        node_type: &str,
        content: &str,
        metadata: &str,
    ) -> Result<()> {
        self.upsert_node_with_validity(id, node_type, content, metadata, NodeWriteOptions::new("unverified")).await
    }

    /// Upsert a node with explicit provenance marking.
    /// Provenance values: "user_direct", "agent_generated", "federation_peer", "guild_output", "unverified"
    pub async fn upsert_node_with_provenance(
        &self,
        id: &str,
        node_type: &str,
        content: &str,
        metadata: &str,
        provenance: &str,
    ) -> Result<()> {
        self.upsert_node_with_validity(id, node_type, content, metadata, NodeWriteOptions::new(provenance)).await
    }

    /// Upsert a node with optional temporal validity and drift guard bypass.
    /// - `opts.allow_drift = false` (default for public API): rejects summary/synthesis/agent_summary
    /// - `opts.allow_drift = true` (internal modules only): allows all types
    /// - `opts.provenance` marks the origin of this node for trust-at-read filtering (M34-P0)
    pub async fn upsert_node_with_validity(
        &self,
        id: &str,
        node_type: &str,
        content: &str,
        metadata: &str,
        opts: NodeWriteOptions<'_>,
    ) -> Result<()> {
        let NodeWriteOptions { valid_from, valid_until, allow_drift, provenance, owner_scope, source, author, evidence_url, federation_ingest, preserve_weight, operator_revive, channel_credential, parents } = opts;
        if !allow_drift && DRIFT_SENSITIVE_TYPES.contains(&node_type) {
            anyhow::bail!(
                "DRIFT GUARD: node type '{node_type}' is drift-sensitive and cannot be created through the public API. \
                 Use allow_drift=true for internal paths (graph_rag, consensus, agent_memory)."
            );
        }

        let parsed_meta = match serde_json::from_str::<serde_json::Value>(metadata) {
            Ok(value) => Some(value),
            Err(error) => {
                // T-DSH-79: metadata ilegible no debe perderse en silencio
                // (implicaría guardar el nodo sin federation_source/topic).
                let trimmed = metadata.trim();
                if !trimmed.is_empty() && trimmed != "{}" {
                    tracing::warn!(
                        node_id = %id,
                        error = %error,
                        "upsert_node: metadata JSON inválida; se guarda sin federation_source/topic"
                    );
                }
                None
            }
        };
        let topic_key: Option<String> = if metadata.trim().starts_with('{') {
            parsed_meta.as_ref().and_then(|v| v.get("topic").and_then(|t| t.as_str().map(|s| self.normalize_topic_key(s))))
        } else if metadata.trim().starts_with('"') {
            if let Ok(s) = serde_json::from_str::<String>(metadata) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                    v.get("topic").and_then(|t| t.as_str().map(|s| self.normalize_topic_key(s)))
                } else { None }
            } else { None }
        } else { None };
        // MEM-3 v2 (T3031): una nota de estado sin `topic` tambien tiene identidad:
        // `state:<space>`. Se guarda en la misma columna indexada `topic_key` para
        // que la sustitucion se resuelva por clave exacta y no por parecido.
        let topic_key = topic_key.or_else(|| {
            let v = parsed_meta.as_ref()?;
            let es_estado = v
                .get("kind")
                .and_then(|k| k.as_str())
                .map(|k| k.eq_ignore_ascii_case("state"))
                .unwrap_or(false);
            if !es_estado {
                return None;
            }
            let space = v.get("space").and_then(|s| s.as_str())?.trim();
            if space.is_empty() {
                return None;
            }
            Some(format!("state:{}", self.normalize_topic_key(space)))
        });
        // Extract federation_source from metadata to store in the proper SQL column (M11-C)
        let federation_source: Option<String> = parsed_meta
            .as_ref()
            .and_then(|v| v.get("federation_source").and_then(|s| s.as_str().map(String::from)));

        tokio::task::block_in_place(|| {
            let mut conn = self.conn_timed();
            // Compute deterministic content hash (SHA-256) for SH-conflict detection (paper 1.3)
            use sha2::Digest;
            let content_hash = format!("{:x}", sha2::Sha256::digest(content.as_bytes()));
            // Default valid_from to now if not explicitly set
            let vf = valid_from.unwrap_or_else(|| Utc::now().timestamp());
            // M31 audit fix: the node row and its FTS5 mirror were two separate
            // execute() calls with no transaction -- a crash between them left
            // the FTS index permanently out of sync with the real node content.
            let tx = conn.transaction()?;
            // ── Oleada 1.6: tumba ──────────────────────────────────────
            // Lo olvidado no vuelve: mismo id siempre rechazado; mismo
            // contenido bajo otro id, rechazado salvo canal operador.
            {
                // Paso 1, mejoras medias TL 28-dic: con `operator_revive`
                // la marca del id se quita DENTRO de esta transaccion
                // (si el guardar falla, rollback y la marca sigue) y
                // SOLO esa: las marcas por hash de las versiones
                // (`{id}#vN`) quedan, asi el texto borrado no vuelve
                // con otro id. Guardar el mismo contenido con el mismo
                // id si vale: es la decision explicita del operador.
                if operator_revive {
                    tx.execute(
                        "DELETE FROM node_tombstones WHERE id = ?1",
                        params![id],
                    )?;
                }
                let tomb_id: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM node_tombstones WHERE id = ?1",
                    params![id], |r| r.get(0),
                ).unwrap_or(0);
                if tomb_id > 0 {
                    anyhow::bail!("tumba: '{id}' fue olvidado; no resucita sin revive explícito del operador");
                }
                let es_operador = matches!(
                    channel_credential.as_ref().map(|c| c.channel()),
                    Some(crate::memory::authority::Channel::Operator)
                );
                if !es_operador {
                    // Con revive, las marcas `#vN` de ESTE id no bloquean
                    // guardar con este id; las de cualquier otro si.
                    let escaped = id.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
                    let tomb_hash: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM node_tombstones \
                         WHERE content_hash = ?1 AND content_hash != '' \
                         AND NOT (?3 AND id LIKE ?2 ESCAPE '\\')",
                        params![content_hash, format!("{escaped}#v%"), operator_revive as i64], |r| r.get(0),
                    ).unwrap_or(0);
                    if tomb_hash > 0 {
                        anyhow::bail!("tumba: este contenido fue olvidado; no resucita con otro id");
                    }
                }
            }
            // ── Oleada 1.5: autoridad no maleable ──────────────────────
            // Techo por credencial de canal si la hay; si no, techo
            // conservador de la etiqueta provenance (código interno).
            // metadata untrusted_content fuerza Untrusted siempre.
            use crate::memory::authority::{Authority, Channel};
            let (mut ceiling, channel) = match &channel_credential {
                Some(cred) => (cred.channel().ceiling(), cred.channel()),
                None => crate::memory::authority::provenance_ceiling(provenance),
            };
            if crate::security::trust::is_untrusted_metadata(metadata) {
                ceiling = Authority::Untrusted;
            }
            let origin: String = match &channel_credential {
                Some(cred) => cred.origin().to_string(),
                None => author.unwrap_or(provenance).to_string(),
            };
            // Padres: deben existir con firma válida; derivar nunca eleva
            // y derivar de revocado nace revocado.
            let mut parent_revoked = false;
            for parent in &parents {
                let prow: Option<ParentAuthorityRow> = tx
                    .query_row(
                        "SELECT content_hash, authority, origin, channel, confirmed_by, auth_revoked, auth_signature
                         FROM nodes WHERE id = ?1",
                        params![parent],
                        |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                    )
                    .optional()?;
                let Some((phash, pauth, porigin, pchannel, pconfirmed, prevoked, psig)) = prow else {
                    anyhow::bail!("derive: padre {parent} no existe; sin linaje no hay derivación");
                };
                let pparents: Vec<String> = {
                    let mut stmt = tx.prepare(
                        "SELECT parent_id FROM node_lineage WHERE child_id = ?1 ORDER BY parent_id",
                    )?;
                    let rows = stmt.query_map(params![parent], |r| r.get::<_, String>(0))?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                };
                let expected = crate::memory::authority::sign_record(
                    &self.authority_key, parent, &phash, Authority::from_i64(pauth),
                    porigin.as_deref().unwrap_or(""), pchannel.as_deref().unwrap_or(""),
                    pconfirmed.as_deref(), prevoked != 0, &pparents,
                );
                if psig.as_deref() != Some(expected.as_str()) {
                    anyhow::bail!("derive: padre {parent} con firma inválida o ausente; no se deriva de un registro no verificable");
                }
                ceiling = ceiling.min(Authority::from_i64(pauth));
                parent_revoked |= prevoked != 0;
            }
            // Existente: reescribir el mismo id nunca eleva (min con lo
            // que había) y cambiar el contenido pierde la confirmación.
            // Mismo contenido sin padres nuevos: idempotente, conserva
            // autoridad/firma/confirmación tal cual.
            let existing: Option<ExistingAuthorityRow> = tx
                .query_row(
                    "SELECT content_hash, authority, origin, channel, confirmed_by, auth_revoked, auth_signature, valid_from, valid_until
                     FROM nodes WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
                )
                .optional()?;
            // Bitemporal: reescribir sin valid_from explícito no mueve el
            // inicio de validez (antes saltaba a "ahora" en cada upsert).
            let vf = if valid_from.is_none() {
                existing.as_ref().and_then(|e| e.7).unwrap_or(vf)
            } else {
                vf
            };
            // Bitemporal: declarar un valid_from nuevo sin valid_until abre
            // el intervalo (la versión nueva no hereda el fin de la vieja);
            // sin declarar nada, se conserva la vigencia existente.
            let final_valid_until = match (valid_until, valid_from) {
                (Some(u), _) => Some(u),
                (None, Some(_)) => None,
                (None, None) => existing.as_ref().and_then(|e| e.8),
            };
            let source_revoked: bool = tx
                .query_row("SELECT COUNT(*) FROM revoked_sources WHERE origin = ?1", params![origin], |r| r.get::<_, i64>(0))
                .map(|n| n > 0)
                .unwrap_or(false);
            let (final_authority, final_origin, final_channel, final_confirmed_by, final_revoked) =
                match &existing {
                    Some((ehash, eauth, eorigin, echannel, econfirmed, erevoked, esig, _, _))
                        if *ehash == content_hash && parents.is_empty() && esig.is_some() =>
                    {
                        (
                            Authority::from_i64(*eauth),
                            eorigin.clone().unwrap_or_else(|| origin.clone()),
                            echannel.clone().unwrap_or_else(|| channel.as_str().to_string()),
                            econfirmed.clone(),
                            *erevoked != 0 || source_revoked,
                        )
                    }
                    Some((_, eauth, eorigin, _, _, erevoked, _, _, _)) => {
                        // Lavado por reescritura bloqueado: min con lo previo.
                        // Revocación pegajosa si la fuente vieja o la nueva
                        // están revocadas o el nodo ya lo estaba.
                        let old_origin_revoked = match eorigin {
                            Some(o) => tx
                                .query_row("SELECT COUNT(*) FROM revoked_sources WHERE origin = ?1", params![o], |r| r.get::<_, i64>(0))
                                .map(|n| n > 0)
                                .unwrap_or(false),
                            None => false,
                        };
                        (
                            ceiling.min(Authority::from_i64(*eauth)),
                            origin.clone(),
                            channel.as_str().to_string(),
                            None,
                            *erevoked != 0 || source_revoked || old_origin_revoked || parent_revoked,
                        )
                    }
                    None => (
                        ceiling,
                        origin.clone(),
                        channel.as_str().to_string(),
                        // Escritura directa del operador = confirmado por él.
                        if channel == Channel::Operator && channel_credential.is_some() {
                            Some(origin.clone())
                        } else {
                            None
                        },
                        source_revoked || parent_revoked,
                    ),
                };
            // Linaje final (existente ∪ nuevos) para firmar sobre él.
            let mut all_parents: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT parent_id FROM node_lineage WHERE child_id = ?1 ORDER BY parent_id",
                )?;
                let rows = stmt.query_map(params![id], |r| r.get::<_, String>(0))?;
                rows.collect::<std::result::Result<Vec<_>, _>>()?
            };
            for parent in &parents {
                if !all_parents.contains(parent) {
                    all_parents.push(parent.clone());
                }
            }
            all_parents.sort();
            let auth_signature = crate::memory::authority::sign_record(
                &self.authority_key,
                id,
                &content_hash,
                final_authority,
                &final_origin,
                &final_channel,
                final_confirmed_by.as_deref(),
                final_revoked,
                &all_parents,
            );

            // ADR-019 step 2 hardening: a peer-ingested write must never change
            // `protected` nor the weight of an EXISTING node. All other callers
            // keep the standard semantics (weight floor raise / excluded.protected).
            // Paso 1 MEDIA TL 27-dic: reescribir un archivado con
            // contenido NUEVO es una escritura real y no puede quedar
            // oculta; reescribir el mismo contenido es housekeeping
            // idempotente y conserva el estado (T160). Ojo: las columnas
            // de ciclo de vida van OMITIDAS en el INSERT, pero SQLite
            // pone en `excluded` el DEFAULT ('active'/0), no NULL: el
            // COALESCE anterior resucitaba archivados y borraba
            // last_agent_access/reactivation_count en cada re-upsert.
            // Conservar es referenciar `nodes.` directamente.
            // Un par federado nunca reactiva: lo archivado aquí sigue archivado.
            // Paso 1 media TL 28-dic 18:11 (2): el guardar explicito
            // del operador (`operator_revive`, @skill:save tras su
            // puerta) tambien revive lo archivado aunque el contenido
            // sea el mismo; antes decia "saved" y seguia invisible.
            // El housekeeping sin esa bandera conserva el estado.
            let contenido_nuevo = !federation_ingest
                && existing
                    .as_ref()
                    .map(|e| e.0 != content_hash || operator_revive)
                    .unwrap_or(false);
            let lifecycle_set = if contenido_nuevo {
                "CASE WHEN nodes.lifecycle_state = 'archived' THEN 'active' ELSE nodes.lifecycle_state END"
            } else {
                "nodes.lifecycle_state"
            };
            let reactivation_set = if contenido_nuevo {
                "CASE WHEN nodes.lifecycle_state = 'archived' THEN nodes.reactivation_count + 1 ELSE nodes.reactivation_count END"
            } else {
                "nodes.reactivation_count"
            };
            // Medio TL 30-dic 02:41 (4): revivir conservaba el
            // last_agent_access viejo y el mantenimiento podia
            // volver a archivar lo revivido en el siguiente ciclo,
            // deshaciendo el guardar del operador. Revivir cuenta
            // como acceso de ahora (nunca hacia atras).
            let acceso_set = if contenido_nuevo {
                "MAX(nodes.last_agent_access, CAST(strftime('%s', 'now') AS INTEGER))"
            } else {
                "nodes.last_agent_access"
            };
            let (weight_set, protected_set) = if federation_ingest || preserve_weight {
                ("nodes.weight", "nodes.protected")
            } else {
                (
                    "CASE WHEN nodes.type = 'identity' OR nodes.protected = 1 THEN nodes.weight ELSE MAX(nodes.weight, excluded.weight) END",
                    "excluded.protected",
                )
            };
            let upsert_sql = format!(
                "INSERT INTO nodes (id, type, content, metadata, weight, protected, conflicted, topic_key, updated_at, valid_from, valid_until, shareable, federation_source, content_hash, provenance, owner_scope, source, author, evidence_url, authority, origin, channel, confirmed_by, auth_revoked, auth_signature, auth_key_id)
                 VALUES (?1, ?2, ?3, ?4, 1.0, 0, 0, ?5, CURRENT_TIMESTAMP, ?6, ?7, 0, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
                 ON CONFLICT(id) DO UPDATE SET
                    content = excluded.content,
                    metadata = excluded.metadata,
                    weight = {weight_set},
                    protected = {protected_set},
                    topic_key = COALESCE(excluded.topic_key, nodes.topic_key),
                    valid_from = COALESCE(excluded.valid_from, nodes.valid_from),
                    valid_until = excluded.valid_until,
                    shareable = excluded.shareable,
                    federation_source = COALESCE(excluded.federation_source, nodes.federation_source),
                    content_hash = COALESCE(excluded.content_hash, nodes.content_hash),
                    provenance = excluded.provenance,
                    owner_scope = COALESCE(excluded.owner_scope, nodes.owner_scope),
                    source = COALESCE(excluded.source, nodes.source),
                    author = COALESCE(excluded.author, nodes.author),
                    evidence_url = COALESCE(excluded.evidence_url, nodes.evidence_url),
                    lifecycle_state = {lifecycle_set},
                    last_agent_access = {acceso_set},
                    reactivation_count = {reactivation_set},
                    authority = excluded.authority,
                    origin = excluded.origin,
                    channel = excluded.channel,
                    confirmed_by = excluded.confirmed_by,
                    auth_revoked = excluded.auth_revoked,
                    auth_signature = excluded.auth_signature,
                    auth_key_id = excluded.auth_key_id,
                    updated_at = CURRENT_TIMESTAMP",
            );
            tx.execute(
                &upsert_sql,
                // ADR-012 Fase 1: lifecycle columns intentionally OMITTED from INSERT.
                // New nodes -> SQL DEFAULTs (lifecycle_state='active', last_agent_access=0,
                // reactivation_count=0). Existing nodes -> ON CONFLICT references nodes.*
                // directly (excluded.* would carry the DEFAULT, not NULL: paso 1 media).
                params![id, node_type, content, metadata, topic_key, vf, final_valid_until, federation_source, content_hash, provenance, owner_scope, source, author, evidence_url, final_authority.as_i64(), final_origin, final_channel, final_confirmed_by, final_revoked as i64, auth_signature, self.authority_key.key_id],
            )?;
            // Sync FTS5 index within the same transaction
            if let Ok(rowid) = tx.query_row("SELECT rowid FROM nodes WHERE id = ?1", params![id], |r| r.get::<_, i64>(0)) {
                let _ = tx.execute(
                    "INSERT INTO nodes_fts(rowid, id, content, metadata) VALUES (?1, ?2, ?3, ?4)",
                    // D5: índice pre-tokenizado (CJK bigramas, hindi entero).
                    params![
                        rowid,
                        id,
                        tylluan_common::text_tokenizer::fts_index_text(content),
                        tylluan_common::text_tokenizer::fts_index_text(metadata)
                    ],
                );
            }
            for parent in &parents {
                tx.execute(
                    "INSERT OR IGNORE INTO node_lineage (child_id, parent_id) VALUES (?1, ?2)",
                    params![id, parent],
                )?;
            }
            // ── Oleada 1.6: versión bitemporal ─────────────────────────
            // Solo si cambia contenido o vigencia; reescribir lo mismo
            // no crea versión. La versión anterior se cierra en el eje
            // de registro, nunca se reescribe.
            {
                let changed = match &existing {
                    None => true,
                    Some(e) => e.0 != content_hash || e.7 != Some(vf) || e.8 != final_valid_until,
                };
                if changed {
                    let now = Utc::now().timestamp();
                    tx.execute(
                        "UPDATE node_history SET recorded_until = ?1
                         WHERE node_id = ?2 AND recorded_until IS NULL",
                        params![now, id],
                    )?;
                    let next_version: i64 = tx.query_row(
                        "SELECT COALESCE(MAX(version), 0) + 1 FROM node_history WHERE node_id = ?1",
                        params![id], |r| r.get(0),
                    )?;
                    tx.execute(
                        "INSERT INTO node_history
                         (node_id, version, content, content_hash, valid_from, valid_until,
                          recorded_from, recorded_until, authority, origin)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9)",
                        params![id, next_version, content, content_hash, vf, final_valid_until,
                                now, final_authority.as_i64(), final_origin],
                    )?;
                }
            }
            tx.commit()?;
            Ok::<(), anyhow::Error>(())
        })?;
        // D-18/T-DSH-13 (C2): si esta escritura deja el nodo marcado como
        // `untrusted_content`, los resúmenes que YA citaban su contenido
        // (creados antes de la marca) deben heredar la desconfianza: la
        // herencia de D-18 solo cubría el momento de la consolidación, así que
        // un flag posterior dejaba el texto verbatim en el resumen sin marca.
        if crate::security::trust::is_untrusted_metadata(metadata) {
            let marked =
                crate::security::trust::propagate_untrusted_to_summaries(self, id).await;
            if marked > 0 {
                tracing::info!(
                    "🔒 untrusted_content: {} resumen(es) re-marcado(s) tras marcar '{}'",
                    marked,
                    id
                );
            }
        }
        Ok(())
    }

    /// T-DSH-95: reemplaza el `content` de un nodo existente (fusión DCR).
    /// Recalcula `content_hash` y refresca `updated_at`; no toca peso, metadata
    /// ni procedencia. Devuelve error si el nodo no existe.
    ///
    /// T-DSH-153: el `UPDATE` y el refresco de `nodes_fts` van en la MISMA
    /// transacción. Antes solo se actualizaba `nodes`, así que BM25 seguía
    /// viendo el texto viejo del nodo fusionado y lo añadido no era buscable.
    pub async fn update_node_content(&self, id: &str, content: &str) -> Result<()> {
        use sha2::Digest as _;
        let content_hash = format!("{:x}", sha2::Sha256::digest(content.as_bytes()));
        tokio::task::block_in_place(|| {
            let mut conn = self.conn_timed();
            let tx = conn.transaction()?;
            // nodes_fts es FTS5 de contenido externo (content=nodes): para
            // reindexar hay que borrar con el comando 'delete' usando los
            // valores VIEJOS, así que se leen antes del UPDATE.
            let old = tx.query_row(
                "SELECT rowid, id, content, metadata FROM nodes WHERE id = ?1",
                rusqlite::params![id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
            );
            let (rowid, old_id, old_content, old_metadata) = match old {
                Ok(v) => v,
                Err(rusqlite::Error::QueryReturnedNoRows) => {
                    anyhow::bail!("Node not found: {id}");
                }
                Err(e) => return Err(e.into()),
            };
            // Oleada 1.5: contenido nuevo = autoridad nueva. La fusión
            // interna no hereda confirmación ni autoridad de hogar:
            // techo Agent, confirmed_by limpio y re-firmado en la misma tx.
            let (eauth, eorigin, echannel, erevoked, evalid_from, evalid_until, ehash):
                UpdateAuthorityRow =
                tx.query_row(
                    "SELECT authority, origin, channel, auth_revoked, valid_from, valid_until, content_hash
                     FROM nodes WHERE id = ?1",
                    rusqlite::params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                )?;
            // Revisión F (1.6): la fusión respeta tumbas igual que el
            // upsert — ni el id olvidado ni contenido olvidado vuelven
            // por esta puerta lateral.
            {
                let tomb: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM node_tombstones
                     WHERE id = ?1 OR (content_hash = ?2 AND content_hash != '')",
                    rusqlite::params![id, content_hash],
                    |r| r.get(0),
                ).unwrap_or(0);
                if tomb > 0 && ehash.as_deref() != Some(content_hash.as_str()) {
                    anyhow::bail!(
                        "tumba: '{id}' o este contenido fue olvidado; update_node_content no resucita"
                    );
                }
            }
            let new_authority = crate::memory::authority::Authority::from_i64(eauth)
                .min(crate::memory::authority::Authority::Agent);
            let parents: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT parent_id FROM node_lineage WHERE child_id = ?1 ORDER BY parent_id",
                )?;
                let rows = stmt.query_map(rusqlite::params![id], |r| r.get::<_, String>(0))?;
                rows.collect::<std::result::Result<Vec<_>, _>>()?
            };
            let signature = crate::memory::authority::sign_record(
                &self.authority_key, id, &content_hash, new_authority,
                eorigin.as_deref().unwrap_or(""), echannel.as_deref().unwrap_or(""),
                None, erevoked != 0, &parents,
            );
            tx.execute(
                "UPDATE nodes SET content = ?1, content_hash = ?2, authority = ?3, confirmed_by = NULL,                  auth_signature = ?4, auth_key_id = ?5, updated_at = datetime('now') WHERE id = ?6",
                rusqlite::params![content, content_hash, new_authority.as_i64(), signature, self.authority_key.key_id, id],
            )?;
            // D5: el 'delete' lleva los valores tal como se indexaron
            // (pre-tokenizados), no el texto crudo.
            tx.execute(
                "INSERT INTO nodes_fts(nodes_fts, rowid, id, content, metadata) \
                 VALUES ('delete', ?1, ?2, ?3, ?4)",
                rusqlite::params![
                    rowid,
                    old_id,
                    tylluan_common::text_tokenizer::fts_index_text(&old_content),
                    tylluan_common::text_tokenizer::fts_index_text(&old_metadata)
                ],
            )?;
            tx.execute(
                "INSERT INTO nodes_fts(rowid, id, content, metadata) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    rowid,
                    id,
                    tylluan_common::text_tokenizer::fts_index_text(content),
                    tylluan_common::text_tokenizer::fts_index_text(&old_metadata)
                ],
            )?;
            // Revisión F (1.6): la fusión DCR también es una versión
            // bitemporal — antes cambiaba el contenido sin dejar versión
            // y la historia mentía sobre qué se creyó y cuándo.
            if ehash.as_deref() != Some(content_hash.as_str()) {
                let now = Utc::now().timestamp();
                tx.execute(
                    "UPDATE node_history SET recorded_until = ?1
                     WHERE node_id = ?2 AND recorded_until IS NULL",
                    rusqlite::params![now, id],
                )?;
                let next_version: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(version), 0) + 1 FROM node_history WHERE node_id = ?1",
                    rusqlite::params![id],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "INSERT INTO node_history
                     (node_id, version, content, content_hash, valid_from, valid_until,
                      recorded_from, recorded_until, authority, origin)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9)",
                    rusqlite::params![
                        id, next_version, content, content_hash,
                        evalid_from, evalid_until, now,
                        new_authority.as_i64(), eorigin
                    ],
                )?;
            }
            tx.commit()?;
            Ok::<(), anyhow::Error>(())
        })
    }

    /// Get a node by ID. Applies lazy weight decay before returning.
    pub async fn get_node(&self, id: &str) -> Result<Option<GraphNode>> {
        match self.apply_node_decay(id).await {
            Ok(_) => {}
            Err(e) if e.to_string().starts_with("Node not found:") => {
                tracing::debug!("node_decay skipped for '{}': {}", id, e);
            }
            Err(e) => warn!("🌲 node_decay failed for '{}': {}", id, e),
        }
        let found = tokio::task::block_in_place(|| {
            let conn = self.conn_timed();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let _ = conn.execute(
                "UPDATE nodes SET access_count = access_count + 1, last_accessed = ?1 WHERE id = ?2",
                params![now, id],
            );
            self.get_node_sync(id, &conn)
        })?;
        // 4.3: lo privado de otro agente es como si no existiera.
        let mut visible: Vec<GraphNode> = found.into_iter().collect();
        self.retain_visible_to_request(&mut visible, |n| n.id.as_str()).await;
        Ok(visible.pop())
    }

    /// M40-P4: read a node's confidence score (default 1.0, fully confident, for
    /// nodes written before this column existed or missing entirely). Deliberately
    /// NOT added to `GraphNode` itself -- that struct is constructed at ~20 call
    /// sites across silva/*.rs, and confidence only matters where an agent-facing
    /// consumer (tylluan_recall) needs to explain "why do you believe this", not
    /// every internal graph traversal. Fetched on demand instead.
    pub async fn get_confidence(&self, id: &str) -> f64 {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.query_row("SELECT confidence FROM nodes WHERE id = ?1", params![id], |r| r.get(0))
                .unwrap_or(1.0)
        })
    }

    /// M40-P4 (second cut): read a node's explicit source/author/evidence.
    /// Same rationale as `get_confidence` — fetched on demand where an
    /// agent-facing consumer needs to explain provenance, not at every
    /// internal graph traversal. Returns (source, author, evidence_url),
    /// all None for nodes written before v20 or without these fields set.
    pub async fn get_source_info(&self, id: &str) -> (Option<String>, Option<String>, Option<String>) {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.query_row(
                "SELECT source, author, evidence_url FROM nodes WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).unwrap_or((None, None, None))
        })
    }

    /// Batch variant of `get_confidence` + `get_source_info` for the recall hot
    /// path: both call sites in handler_recall.rs used to loop over results
    /// issuing 2 per-id queries each (2N round-trips, 2N mutex acquisitions
    /// contending with every other writer). Confidence and provenance live on
    /// the same `nodes` row, so one `IN` query + one `conn_timed()`
    /// acquisition covers all of them. Same fallback semantics as the per-id
    /// getters: every requested id is present in the returned map, ids with no
    /// row (e.g. `hybrid:` synthetic nodes) keep the defaults
    /// (1.0, None, None, None), and a query error degrades to defaults for the
    /// ids not yet read instead of failing the whole recall summary. The
    /// per-id getters stay as the semantic contract (parity-tested).
    pub async fn get_confidence_and_source_batch(
        &self,
        ids: &[String],
    ) -> std::collections::HashMap<String, ConfidenceSourceRow> {
        let mut out: std::collections::HashMap<String, ConfidenceSourceRow> =
            ids.iter().map(|id| (id.clone(), (1.0, None, None, None))).collect();
        if ids.is_empty() {
            return out;
        }
        self.confidence_source_batch_size
            .store(ids.len(), std::sync::atomic::Ordering::Relaxed);
        let placeholders: String = (1..=ids.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, confidence, source, author, evidence_url FROM nodes WHERE id IN ({placeholders})"
        );
        let _ = tokio::task::block_in_place(|| -> anyhow::Result<()> {
            let conn = self.conn_timed();
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(ids.iter()))?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let confidence: f64 = row.get(1)?;
                let source: Option<String> = row.get(2)?;
                let author: Option<String> = row.get(3)?;
                let evidence_url: Option<String> = row.get(4)?;
                out.insert(id, (confidence, source, author, evidence_url));
            }
            Ok(())
        });
        out
    }

    /// Synchronous internal helper to get a node by ID.
    pub(crate) fn get_node_sync(&self, id: &str, conn: &rusqlite::Connection) -> Result<Option<GraphNode>> {
        let mut stmt = conn.prepare(
            "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, valid_from, valid_until, shareable, content_hash, provenance FROM nodes WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(GraphNode {
                id: row.get(0)?,
                node_type: row.get(1)?,
                content: row.get(2)?,
                metadata: row.get(3)?,
                weight: row.get(4)?,
                protected: row.get::<_, i32>(5)? != 0,
                conflicted: row.get::<_, i32>(6)? != 0,
                topic_key: row.get(7)?,
                created_at: read_timestamp(row, 8)?,
                updated_at: read_timestamp(row, 9)?,
                valid_from: row.get(10)?,
                valid_until: row.get(11)?,
                shareable: row.get::<_, i32>(12)? != 0,
                content_hash: row.get::<_, String>(13).unwrap_or_default(),
                provenance: row.get::<_, String>(14).unwrap_or_default(),
                last_touched: Utc::now(),
            }))
        } else {
            Ok(None)
        }
    }

    /// Lightweight freshness info for deterministic conflict resolution (paper 1.3).
    /// Returns (content_hash, protected, updated_at) without loading the full node.
    pub async fn get_freshness_info(&self, id: &str) -> Result<Option<(String, bool, String)>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT content_hash, protected, COALESCE(updated_at, '') FROM nodes WHERE id = ?1",
            )?;
            let mut rows = stmt.query(params![id])?;
            if let Some(row) = rows.next()? {
                Ok(Some((
                    row.get::<_, String>(0).unwrap_or_default(),
                    row.get::<_, i32>(1)? != 0,
                    row.get::<_, String>(2).unwrap_or_default(),
                )))
            } else {
                Ok(None)
            }
        })
    }

    /// Save an embedding for a node with model metadata.
    /// Estricto: un nodo inexistente es error (FK), como hasta ahora.
    pub async fn save_embedding(&self, node_id: &str, embedding: &[f32], model_name: &str, model_hash: Option<&str>) -> Result<()> {
        if !self.save_embedding_o_skip_si_borrado(node_id, embedding, model_name, model_hash).await? {
            anyhow::bail!("FOREIGN KEY constraint failed: nodo inexistente {node_id}");
        }
        Ok(())
    }

    /// U-REINDEX-FK: variante para reindex/re-embed. Si el nodo se borró
    /// entre la lectura del lote y este guardado (poda/merge), el INSERT
    /// falla con FK: carrera benigna, no error ruidoso ni fallo del lote.
    /// Devuelve `Ok(false)` (skip, log a debug, sin fila huérfana) solo si
    /// el error es de FK Y el nodo ya no existe en la misma conexión;
    /// cualquier otro error —o FK con el nodo presente— sigue siendo `Err`.
    /// `Ok(true)` = embedding guardado.
    pub async fn save_embedding_o_skip_si_borrado(&self, node_id: &str, embedding: &[f32], model_name: &str, model_hash: Option<&str>) -> Result<bool> {
        let guardado = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let bytes: Vec<u8> = embedding.iter().flat_map(|f| f.to_le_bytes().to_vec()).collect();
            let dimensions = embedding.len() as i32;
            match conn.execute(
                "INSERT INTO node_embeddings (node_id, embedding, model_name, model_hash, dimensions)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(node_id) DO UPDATE SET
                    embedding = excluded.embedding,
                    model_name = excluded.model_name,
                    model_hash = excluded.model_hash,
                    dimensions = excluded.dimensions",
                params![node_id, bytes, model_name, model_hash, dimensions],
            ) {
                Ok(_) => Ok::<bool, anyhow::Error>(true),
                Err(e) if es_error_fk(&e) => {
                    // Misma conexión que el INSERT: sin la carrera de un
                    // get_node posterior (nodo recreado o error de lectura
                    // disfrazado de "borrado").
                    let existe: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM nodes WHERE id = ?1)",
                        params![node_id],
                        |r| r.get(0),
                    )?;
                    if existe {
                        Err(e.into())
                    } else {
                        debug!(node_id, "save_embedding skip: nodo borrado a mitad de lote (FK, carrera benigna)");
                        Ok(false)
                    }
                }
                Err(e) => Err(e.into()),
            }
        })?;
        if !guardado {
            return Ok(false);
        }
        // Learned-sparse sidecar (opt-in): single choke point so every dense
        // write also refreshes the sparse signature. Best-effort — a sparse
        // failure must never fail the dense write.
        if let Some(engine) = self.sparse_engine_ref()
            && let Some(Some(node)) = self.get_node(node_id).await.ok()
        {
            // Stored text: `embed_passage` waits its turn, so a busy inference
            // path cannot cost the node its sparse signature.
            let saved = match tokio::task::block_in_place(|| engine.embed_passage(&node.content)) {
                Ok(sv) => self.save_sparse_embedding(node_id, &sv).await,
                Err(e) => Err(e),
            };
            if let Err(error) = saved {
                // T-DSH-94: best-effort, pero un fallo degrada el recall
                // híbrido de ese nodo y ya no se pierde en silencio.
                tracing::warn!(
                    error = %error,
                    node_id = %node_id,
                    "sparse embedding: no se pudo persistir la firma dispersa"
                );
            }
        }
        Ok(true)
    }

    /// Overwrite a node's metadata JSON without touching any other column
    /// (weight, content, protected, provenance all preserved). Used by the
    /// M22 distill pass to mark nodes already distilled — the marker lives
    /// in metadata, never in `model_name` (a synthetic model_name would
    /// keep the node permanently stale to the Agnostic Reindexer).
    pub async fn update_node_metadata(&self, node_id: &str, metadata: &str) -> Result<()> {
        let node_id = node_id.to_string();
        let metadata = metadata.to_string();
        tokio::task::block_in_place(move || {
            let mut conn = self.conn.blocking_lock();
            // T-DSH-153: metadata también está indexada en nodes_fts
            // (id, content, metadata). FTS5 de contenido externo: se borra con
            // el comando 'delete' y los valores VIEJOS, leídos antes del UPDATE.
            let tx = conn.transaction()?;
            let old = tx.query_row(
                "SELECT rowid, id, content, metadata FROM nodes WHERE id = ?1",
                params![node_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)),
            );
            let (rowid, old_id, old_content, old_metadata) = match old {
                Ok(v) => v,
                // Misma semántica que antes: un id inexistente no es error.
                Err(rusqlite::Error::QueryReturnedNoRows) => {
                    tx.commit()?;
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            };
            tx.execute(
                "UPDATE nodes SET metadata = ?1, updated_at = CURRENT_TIMESTAMP WHERE id = ?2",
                params![metadata, node_id],
            )?;
            // D5: valores pre-tokenizados, como se indexaron.
            tx.execute(
                "INSERT INTO nodes_fts(nodes_fts, rowid, id, content, metadata) \
                 VALUES ('delete', ?1, ?2, ?3, ?4)",
                params![
                    rowid,
                    old_id,
                    tylluan_common::text_tokenizer::fts_index_text(&old_content),
                    tylluan_common::text_tokenizer::fts_index_text(&old_metadata)
                ],
            )?;
            tx.execute(
                "INSERT INTO nodes_fts(rowid, id, content, metadata) VALUES (?1, ?2, ?3, ?4)",
                params![
                    rowid,
                    node_id,
                    tylluan_common::text_tokenizer::fts_index_text(&old_content),
                    tylluan_common::text_tokenizer::fts_index_text(&metadata)
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Store a learned-sparse vector for a node (BLOB pair: u32 LE indices, f32 LE values).
    pub async fn save_sparse_embedding(&self, node_id: &str, sv: &crate::router::embeddings::SparseVec) -> Result<()> {
        use crate::router::embeddings::SparseEngine;
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let (idx, val) = sv.to_bytes();
            conn.execute(
                "INSERT INTO node_sparse_embeddings (node_id, indices, vals, model_id)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(node_id) DO UPDATE SET
                    indices = excluded.indices,
                    vals = excluded.vals,
                    model_id = excluded.model_id",
                params![node_id, idx, val, SparseEngine::MODEL_ID],
            )?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// Get embedding for a node.
    pub async fn get_node_embedding(&self, node_id: &str) -> Result<Option<Vec<f32>>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare("SELECT embedding FROM node_embeddings WHERE node_id = ?1")?;
            let mut rows = stmt.query(params![node_id])?;
            if let Some(row) = rows.next()? {
                let bytes: Vec<u8> = row.get(0)?;
                let vector: Vec<f32> = bytes.chunks_exact(4)
                    .map(|chunk| f32::from_le_bytes(chunk.try_into().expect("chunk should be exactly 4 bytes")))
                    .collect();
                return Ok(Some(vector));
            }
            Ok(None)
        })
    }

    /// Batch variant of `get_node_embedding` for the recall hot path: one
    /// `WHERE node_id IN (...)` round trip instead of N per-id queries
    /// (CoherenceGate used to issue one SELECT per candidate — P1-1). Returns
    /// ONLY the ids that have an embedding row; callers treat a missing id
    /// exactly as the old `Ok(None)` case. Duplicate ids in the input are
    /// harmless (last row wins in the map). Test-visible batch size is
    /// tracked in `embedding_fetch_batch_size` so the gate tests can prove
    /// the single-round-trip invariant.
    ///
    /// H-40 B1: `model_name` restricts rows to embeddings produced by that
    /// exact model. The coherence gate must never score a query against a
    /// stored embedding from a different model — cross-model cosine is noise,
    /// and 32 % of production rows (1.878 of 5.821: bge-m3-v2 1.087 +
    /// distill-v1 785 + bge-m3 6) predate the current mxbai engine. `None`
    /// keeps the legacy unfiltered behavior (compare-anything).
    /// See docs/internal/IMPL_H-40_diagnostico_mapa_mem_hermes.md.
    pub async fn get_node_embeddings_batch(
        &self,
        node_ids: &[String],
        model_name: Option<&str>,
    ) -> Result<std::collections::HashMap<String, Vec<f32>>> {
        if node_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        self.embedding_fetch_batch_size
            .store(node_ids.len(), std::sync::atomic::Ordering::Relaxed);
        let placeholders: String = (1..=node_ids.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let model_clause = if model_name.is_some() {
            format!(" AND model_name = ?{}", node_ids.len() + 1)
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT node_id, embedding FROM node_embeddings \
             WHERE node_id IN ({placeholders}){model_clause}"
        );
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(&sql)?;
            let model_owned = model_name.map(|m| m.to_string());
            let mut rows = stmt.query(rusqlite::params_from_iter(
                node_ids.iter().chain(model_owned.iter()),
            ))?;
            let mut out = std::collections::HashMap::with_capacity(node_ids.len());
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                let vector: Vec<f32> = bytes
                    .chunks_exact(4)
                    .map(|chunk| f32::from_le_bytes(chunk.try_into().expect("chunk should be exactly 4 bytes")))
                    .collect();
                out.insert(id, vector);
            }
            Ok(out)
        })
    }

    /// Get the embedding model_name for a node, if one exists.
    pub async fn get_node_embedding_model(&self, node_id: &str) -> Result<Option<String>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT model_name FROM node_embeddings WHERE node_id = ?1 LIMIT 1"
            )?;
            let mut rows = stmt.query(params![node_id])?;
            if let Some(row) = rows.next()? {
                let name: Option<String> = row.get(0)?;
                Ok(name)
            } else {
                Ok(None)
            }
        })
    }

    /// Get node IDs with missing or outdated embeddings.
    ///
    /// Hash semantics (TL 2026-10-05): a REAL stored hash that differs from
    /// the current engine fingerprint marks the row stale; the
    /// `unknown-pre-hash` sentinel and NULL never do — pre-traceability
    /// vectors are not re-processed just because tracing was added.
    ///
    /// When the learned-sparse engine is installed, nodes without a
    /// `node_sparse_embeddings` row also qualify: the periodic Agnostic
    /// Reindexer heals them through `save_embedding`, which refreshes the
    /// sparse signature at the same choke point. This is what makes
    /// `[silva] hybrid_sparse_enabled` safe to enable on an existing DB —
    /// signatures backfill automatically within one reindex tick.
    ///
    /// REEMBED-ARCHIVADOS (TL 29-dic, segunda pasada): los archivados quedan
    /// fuera del listado. main.rs (reindexador cada 600 s) y api_memory.rs
    /// (POST /memory/reindex) los re-vectorizaban en cada tick y el
    /// mantenimiento los purgaba otra vez; al reactivarlos
    /// (record_agent_access) vuelven a entrar solos.
    pub async fn get_stale_embeddings(
        &self,
        current_model: &str,
        current_hash: Option<&str>,
        skip_types: &[String],
    ) -> Result<Vec<String>> {
        let sparse_backfill = self.sparse_engine_ref().is_some();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let extra_missing_sparse = if sparse_backfill {
                " OR NOT EXISTS (SELECT 1 FROM node_sparse_embeddings s WHERE s.node_id = n.id)"
            } else {
                ""
            };
            // T-DSH-138 (C-1): tipos excluidos (lista vacia = consulta historica).
            let skip_clause = if skip_types.is_empty() {
                String::new()
            } else {
                let ph: Vec<String> = (0..skip_types.len()).map(|i| format!("?{}", i + 4)).collect();
                format!(" AND n.type NOT IN ({})", ph.join(", "))
            };
            // U-VECTORES: lo reciente primero. El reindexador toma solo los primeros de
            // cada vuelta y, sin orden, un recuerdo nuevo esperaba detras de miles.
            // REEMBED-ARCHIVADOS (TL 29-dic, segunda pasada): los archivados
            // quedan fuera del listado stale; el mantenimiento purga sus
            // vectores en cada ciclo y re-vectorizarlos era churn (medido en
            // produccion: 8.528 de 8.829 archivados entraban al barrido).
            // Mismo COALESCE que reembed.rs: un lifecycle_state NULL cuenta
            // como activo en vez de perderse con != (logica de tres valores).
            let sql = format!(
                "SELECT DISTINCT n.id FROM nodes n
                 LEFT JOIN node_embeddings e ON n.id = e.node_id
                 WHERE (e.node_id IS NULL
                    OR e.model_name != ?1
                    OR (e.model_hash IS NOT NULL AND e.model_hash != ?3 AND ?2 IS NOT NULL AND e.model_hash != ?2){extra_missing_sparse})
                    AND COALESCE(n.lifecycle_state, '') != 'archived'{skip_clause} \
                 ORDER BY n.created_at DESC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut all_params: Vec<Box<dyn rusqlite::ToSql>> = vec![
                Box::new(current_model.to_string()),
                Box::new(current_hash.map(|s| s.to_string())),
                Box::new(MODEL_HASH_UNKNOWN.to_string()),
            ];
            for t in skip_types {
                all_params.push(Box::new(t.clone()));
            }
            let params_ref: Vec<&dyn rusqlite::ToSql> = all_params.iter().map(|b| b.as_ref()).collect();
            let rows = stmt.query_map(params_ref.as_slice(), |row| row.get(0))?;
            let mut results = Vec::new();
            for res in rows { results.push(res?); }
            Ok(results)
        })
    }

    /// Get nodes with embeddings that are marked conflicted.
    pub async fn get_conflicted_embeddings(&self) -> Result<Vec<(String, Vec<f32>)>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT e.node_id, e.embedding FROM node_embeddings e
                 JOIN nodes n ON e.node_id = n.id WHERE n.conflicted = 1"
            )?;
            let rows = stmt.query_map([], |row| {
                let node_id: String = row.get(0)?;
                let bytes: Vec<u8> = row.get(1)?;
                let vector: Vec<f32> = bytes.chunks_exact(4)
                    .map(|chunk| f32::from_le_bytes(chunk.try_into().expect("chunk should be exactly 4 bytes")))
                    .collect();
                Ok((node_id, vector))
            })?;
            let mut results = Vec::new();
            for res in rows {
                let (node_id, vector) = res?;
                results.push((node_id, vector));
            }
            Ok(results)
        })
    }

    /// Search nodes by topic_key.
    pub async fn search_by_topic(&self, topic: &str) -> Result<Vec<GraphNode>> {
        let mut found = tokio::task::block_in_place(|| -> Result<Vec<_>> {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance
                 FROM nodes WHERE topic_key = ?1 ORDER BY weight DESC",
            )?;
            let rows = stmt.query_map(params![topic], |row| {
                Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for node in rows { results.push(node?); }
            Ok(results)
        })?;
        self.retain_visible_to_request(&mut found, |n| n.id.as_str()).await;
        Ok(found)
    }

    /// Página de nodos con `conflicted = 1`, paginada EN SQL (T1277-B2: el
    /// `LIMIT` va en la consulta — cargar todo y cortar después no escala con
    /// miles de conflictos) junto al `COUNT(*)` total de conflicto en la misma
    /// conexión. Orden: `updated_at` descendente (más reciente primero).
    /// Returns `(page, total_conflicted)`.
    pub async fn get_conflicted_page(&self, limit: usize) -> Result<(Vec<GraphNode>, i64)> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM nodes WHERE conflicted = 1",
                [],
                |r| r.get(0),
            )?;
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance
                 FROM nodes WHERE conflicted = 1 ORDER BY updated_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |row| {
                Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for node in rows { results.push(node?); }
            Ok((results, total))
        })
    }

    /// Mark a node as conflicted or resolved.
    pub async fn mark_conflicted(&self, id: &str, conflicted: bool) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let val = if conflicted { 1 } else { 0 };
            info!("SilvaDB: Marking node '{}' conflicted={}", id, conflicted);
            conn.execute(
                "UPDATE nodes SET conflicted = ?2, updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
                params![id, val],
            )?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// Set node protection status (immune to decay).
    pub async fn set_protected(&self, id: &str, protected: bool) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let val = if protected { 1 } else { 0 };
            info!("SilvaDB: Setting node '{}' protection={}", id, protected);
            conn.execute(
                "UPDATE nodes SET protected = ?2, updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
                params![id, val],
            )?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// Set node status metadata field.
    ///
    /// T-DSH-164: `metadata` esta indexada en `nodes_fts`; el UPDATE y el
    /// refresco del espejo FTS van en la MISMA transaccion (antes el status
    /// nuevo no era buscable por BM25 hasta un rebuild).
    pub async fn set_status(&self, id: &str, status: &str) -> Result<()> {
        tokio::task::block_in_place(|| {
            let mut conn = self.conn.blocking_lock();
            let tx = conn.transaction()?;
            let old = tx.query_row(
                "SELECT rowid, content, COALESCE(metadata, '{}') FROM nodes WHERE id = ?1",
                params![id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            );
            let Ok((rowid, old_content, old_metadata)) = old else {
                tx.commit()?;
                return Ok(());
            };
            tx.execute(
                "UPDATE nodes SET metadata = json_set(COALESCE(metadata, '{}'), '$.status', ?2) WHERE id = ?1",
                params![id, status],
            )?;
            super::fts::fts_refresh_row(&tx, rowid, id, &old_content, &old_metadata)?;
            tx.commit()?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// ADR-012 D3: mark previous durable summaries of the same agent as superseded.
    ///
    /// Called at summary/digest creation time (`AgentMemoryManager`):
    /// after a new `agent_summary` or `session_digest` node exists for an agent,
    /// every older summary/digest of the same agent gets `metadata.superseded_by`
    /// set to the new node id. This makes supersession-by-identity explicit
    /// (ADR-012 §2 Decision 3, Opción B-variante aplicación, Coloquio T176)
    /// without touching ConsensusEngine (content-based contradiction is a
    /// separate axis, handled by `deprecate_contradictions`).
    ///
    /// Reversible: metadata JSON only, never DELETEs. Zero read-path cost.
    pub async fn supersede_agent_summaries(&self, agent_id: &str, new_summary_id: &str) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // Fixed substring, not a pattern -- instr() avoids LIKE treating a
            // literal '%' or '_' inside agent_id as a wildcard, which could
            // otherwise widen the match to unrelated agents.
            let needle = format!("\"agent_id\":\"{}\"", agent_id.replace('"', ""));
            // T-DSH-164: metadata indexada por nodes_fts. Se leen las filas
            // afectadas ANTES del UPDATE (para el 'delete' con valores viejos)
            // y se refresca cada una en la MISMA transaccion.
            let mut conn = conn;
            let tx = conn.transaction()?;
            let rows: Vec<(i64, String, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT rowid, id, content, COALESCE(metadata, '{}') FROM nodes
                     WHERE id != ?2
                       AND type IN ('agent_summary', 'session_digest')
                       AND instr(COALESCE(metadata, ''), ?3) > 0
                       AND json_extract(COALESCE(metadata, '{}'), '$.superseded_by') IS NULL",
                )?;
                stmt.query_map(params![agent_id, new_summary_id, needle], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let updated = tx.execute(
                "UPDATE nodes SET metadata = json_set(COALESCE(metadata, '{}'), '$.superseded_by', ?2), updated_at = CURRENT_TIMESTAMP
                 WHERE id != ?2
                   AND type IN ('agent_summary', 'session_digest')
                   AND instr(COALESCE(metadata, ''), ?3) > 0
                   AND json_extract(COALESCE(metadata, '{}'), '$.superseded_by') IS NULL",
                params![agent_id, new_summary_id, needle],
            )?;
            for (rowid, nid, old_content, old_metadata) in rows {
                super::fts::fts_refresh_row(&tx, rowid, &nid, &old_content, &old_metadata)?;
            }
            tx.commit()?;
            if updated > 0 {
                tracing::info!("🌲 SilvaDB: superseded {} previous summaries of agent '{}' (new: {})", updated, agent_id, new_summary_id);
            }
            Ok(updated)
        })
    }

    /// Reinforce a node's weight (multiply, cap at 10.0).
    pub async fn reinforce_node(&self, id: &str, multiplier: f64) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.execute(
                "UPDATE nodes SET weight = MIN(weight * ?2, 10.0), conflicted = 0, updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
                params![id, multiplier],
            )?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// Set node weight directly.
    pub async fn set_weight(&self, id: &str, weight: f64) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.execute(
                "UPDATE nodes SET weight = ?2, updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
                params![id, weight],
            )?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// Manual weight decay using half-life exponential formula.
    /// T_half = 14 days = 1_209_600 seconds.
    /// Decay a node using FSRS retrievability.
    /// Weight is derived from retrievability: R=2^(-elapsed_days / fsrs_stability).
    /// The node's fsrs_stability is also slightly reduced (passive decay).
    pub async fn decay_node(&self, id: &str, elapsed_secs: i64) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let elapsed_days = (elapsed_secs as f64 / 86400.0).max(0.0);

            let result: Result<(f64, f64, i64), _> = conn.query_row(
                "SELECT fsrs_stability, fsrs_difficulty, fsrs_last_review FROM nodes WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            );
            if let Ok((stability, difficulty, last_review)) = result {
                let item = tylluan_fsrs::FsrsItem::with_params(stability, difficulty, last_review);
                let r = item.retrievability(elapsed_days);
                let new_weight = (r * 0.99 + 0.01).max(0.01);
                // Passive stability decay: -5% per 30 days
                let decayed_stability = (stability * 0.95_f64.powf(elapsed_days / 30.0))
                    .max(tylluan_fsrs::MIN_STABILITY_DAYS);
                conn.execute(
                    "UPDATE nodes SET weight = ?1, fsrs_stability = ?2, updated_at = CURRENT_TIMESTAMP WHERE id = ?3",
                    params![new_weight, decayed_stability, id],
                )?;
            }
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// Detect communities (Louvain) and persist to node_communities.
    pub async fn detect_communities(&self) -> Result<HashMap<String, usize>> {
        let nodes = self.get_nodes_limited(1000, 0.0).await?;
        let edges = self.get_all_edges().await?;
        let node_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let mut graph = WeightedGraph::new(node_ids);
        for edge in edges {
            let source = edge.get("source").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let target = edge.get("target").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let weight = edge.get("weight").and_then(|v| v.as_f64()).unwrap_or(1.0);
            if !source.is_empty() && !target.is_empty() {
                graph.add_edge(&source, &target, weight);
            }
        }
        let communities = graph.find_communities();
        tokio::task::block_in_place(|| {
            let mut conn = self.conn.blocking_lock();
            // M31 audit fix: node_communities and nodes.cluster_id are two
            // separate tables updated in a loop -- a crash mid-loop left them
            // inconsistent (some nodes tagged in one table, not the other).
            let tx = conn.transaction()?;
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO node_communities (node_id, cluster_id, updated_at)
                     VALUES (?1, ?2, CURRENT_TIMESTAMP)
                     ON CONFLICT(node_id) DO UPDATE SET cluster_id = excluded.cluster_id, updated_at = CURRENT_TIMESTAMP"
                )?;
                for (node_id, cluster_id) in &communities {
                    stmt.execute(params![node_id, *cluster_id as i64])?;
                }
                let mut stmt_node = tx.prepare("UPDATE nodes SET cluster_id = ?2 WHERE id = ?1")?;
                for (node_id, cluster_id) in &communities {
                    stmt_node.execute(params![node_id, *cluster_id as i64])?;
                }
            }
            tx.commit()?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(communities)
    }

    /// Get community ID for a node.
    pub async fn get_node_community(&self, node_id: &str) -> Result<Option<usize>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let res: Option<i64> = conn.query_row(
                "SELECT cluster_id FROM node_communities WHERE node_id = ?1",
                params![node_id], |r| r.get(0)
            ).ok();
            Ok(res.map(|c| c as usize))
        })
    }

    /// Returns true if two nodes have embedding cosine similarity >= threshold.
    pub async fn nodes_are_similar(&self, id_a: &str, id_b: &str, threshold: f64) -> Result<bool> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let emb_a: Option<Vec<u8>> = conn.query_row(
                "SELECT embedding FROM node_embeddings WHERE node_id = ?1 LIMIT 1",
                params![id_a], |r| r.get(0)
            ).ok();
            let emb_b: Option<Vec<u8>> = conn.query_row(
                "SELECT embedding FROM node_embeddings WHERE node_id = ?1 LIMIT 1",
                params![id_b], |r| r.get(0)
            ).ok();
            match (emb_a, emb_b) {
                (Some(a), Some(b)) => Ok(super::dream_cosine(&a, &b) >= threshold),
                _ => Ok(false),
            }
        })
    }

    /// Merge `src` into `dst`: re-point all edges, then ARCHIVE src
    /// (paso 1.1: la fusión automática de DreamCycle/GraphRAG borraba el
    /// nodo ligero sin lápida — 16 de los 86 perdidos en la prueba del TL).
    /// El id y el contenido quedan, fuera de recall, con transición
    /// `merge_node_into`. Si src ya está archivado es un no-op; fusionar
    /// HACIA un archivado es error (el superviviente debe estar vivo).
    pub async fn merge_node_into(&self, src: &str, dst: &str) -> Result<bool> {
        tokio::task::block_in_place(|| {
            let mut conn = self.conn.blocking_lock();
            let estado = |conn: &rusqlite::Connection, id: &str| -> Option<String> {
                conn.query_row(
                    "SELECT lifecycle_state FROM nodes WHERE id = ?1",
                    params![id], |r| r.get(0),
                ).ok()
            };
            // Paso 1 BAJA TL 27-dic: origen ya archivado (o inexistente)
            // es no-op y devuelve false para que dream_cycle/graph_rag
            // no lo vuelvan a contar como fusion nueva.
            match estado(&conn, src).as_deref() {
                Some("archived") | None => return Ok::<bool, anyhow::Error>(false),
                _ => {}
            }
            if estado(&conn, dst).as_deref() == Some("archived") {
                anyhow::bail!("merge_node_into: destino '{dst}' archivado; no se fusiona hacia un archivado");
            }
            // M31 audit fix: 6 sequential statements re-pointing edges then
            // deleting src -- a crash mid-sequence left a "phantom" node with
            // some edges re-pointed and others still dangling on the deleted id.
            let tx = conn.transaction()?;
            // OR IGNORE: dst may already hold an identical edge (PK source,target,type) —
            // without it one collision aborts the whole merge (root cause of dedup never merging).
            tx.execute("UPDATE OR IGNORE edges SET source = ?2 WHERE source = ?1 AND target != ?2", params![src, dst])?;
            tx.execute("UPDATE OR IGNORE edges SET target = ?2 WHERE target = ?1 AND source != ?2", params![src, dst])?;
            // Drop src edges that collided (left in place by OR IGNORE) plus self-loops
            tx.execute("DELETE FROM edges WHERE source = ?1 OR target = ?1", params![src])?;
            tx.execute("DELETE FROM edges WHERE source = target", params![])?;
            // Paso 1.1: src se archiva (conserva id, contenido y FTS, como
            // todo archivado de lifecycle); sus embeddings los purga el
            // helper. Ya no hay borrado de nodos en la fusión.
            super::archive_nodes_where(&tx, "id = ?1", &[&src], "merge_node_into")?;
            tx.commit()?;
            Ok::<bool, anyhow::Error>(true)
        })
    }

    /// Flag source nodes conflicted when they have >1 distinct target for the same predicate.
    /// M35: applies temporal supersession — the edge with the most recent valid_from is the
    /// current truth; older edges get valid_until set to the superseding edge's valid_from
    /// (they remain in the DB but are no longer "current"). If ≥2 edges have the same
    /// valid_from and it's the maximum for the group, that is a genuine tie and the node
    /// is marked conflicted = 1 for human/agent review.
    pub async fn flag_contradiction_nodes(&self) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();

            // Fetch all edges ordered by source, type, valid_from. Excludes
            // predicates that are intentionally one-to-many by design: `related_to`
            // (generic association), structural GraphRAG cluster summaries linking
            // to their members (`type = 'member_of' AND source LIKE 'graphrag_summary:%'`),
            // and structural agent identity nodes linking to remembered items
            // (`type = 'remembers' AND source LIKE 'agent_memory:%'`).
            // General semantic member_of edges (e.g. "capital of France") from
            // non-summary sources remain subject to contradiction checking and
            // temporal supersession (M35).
            let mut stmt = conn.prepare(
                "SELECT source, type, target, valid_from FROM edges
                 WHERE type != 'related_to'
                   AND source NOT IN (SELECT id FROM nodes WHERE lifecycle_state = 'archived')
                   AND NOT (type = 'member_of' AND source LIKE 'graphrag_summary:%')
                   AND NOT (type = 'remembers' AND source LIKE 'agent_memory:%')
                 ORDER BY source, type, valid_from ASC NULLS LAST"
            )?;
            let rows: Vec<(String, String, String, Option<i64>)> = stmt.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?.filter_map(|r| r.ok()).collect();

            // Group edges by (source, type)
            let mut groups: EdgeGroupMap = std::collections::HashMap::new();
            for (src, typ, tgt, vf) in &rows {
                groups.entry((src.clone(), typ.clone())).or_default().push((tgt.clone(), *vf));
            }

            let mut conflict_count = 0usize;

            for ((src, typ), edge_list) in &groups {
                // Only process groups with >1 distinct target
                let distinct_targets: std::collections::HashSet<&str> =
                    edge_list.iter().map(|(t, _)| t.as_str()).collect();
                if distinct_targets.len() <= 1 { continue; }

                // Find max valid_from (NULLs treated as lowest)
                let max_vf = edge_list.iter()
                    .filter_map(|(_, vf)| *vf)
                    .max();

                match max_vf {
                    None => {
                        // All NULL valid_from — no temporal signal, flag as conflicted
                        conn.execute(
                            "UPDATE nodes SET conflicted = 1, updated_at = CURRENT_TIMESTAMP WHERE id = ?1 AND conflicted = 0",
                            params![src],
                        )?;
                        conflict_count += 1;
                    }
                    Some(max) => {
                        // Count edges at max valid_from
                        let at_max_count = edge_list.iter()
                            .filter(|(_, vf)| *vf == Some(max))
                            .count();

                        if at_max_count > 1 {
                            // Genuine tie — two edges claim the same most-recent time
                            conn.execute(
                                "UPDATE nodes SET conflicted = 1, updated_at = CURRENT_TIMESTAMP WHERE id = ?1 AND conflicted = 0",
                                params![src],
                            )?;
                            conflict_count += 1;
                        }

                        // Supersede older edges (valid_from < max OR NULL) — set valid_until = max
                        for (tgt, vf) in edge_list {
                            if *vf != Some(max) {
                                conn.execute(
                                    "UPDATE edges SET valid_until = ?1
                                     WHERE source = ?2 AND target = ?3 AND type = ?4 AND valid_until IS NULL",
                                    params![max, src, tgt, typ],
                                )?;
                            }
                        }
                    }
                }
            }

            Ok::<usize, anyhow::Error>(conflict_count)
        })
    }

    /// Purge legacy nodes corrupted by the pre-2026-09-26 GraphRAG nesting
    /// bug: a node id that starts with `graphrag_summary:` and contains that
    /// same prefix a second time (e.g.
    /// `graphrag_summary:cluster:graphrag_summary:cluster:hub`). These are
    /// pure bug artifacts with no semantic value -- the 2026-08-30 guard in
    /// GraphRagManager::save_summary() stops new ones from being created,
    /// but never cleaned up the ones that already existed. Combined with the
    /// flag_contradiction_nodes false-positive, these legacy nodes were
    /// cycling through the conflict queue on every consensus pass, forever
    /// (2026-09-26 CPU-runaway incident, PID 44364, 84 CPU-days in 4 days).
    ///
    /// Idempotent: a second call with nothing matching returns (0, 0, 0) and
    /// does no writes. A valid single-level summary
    /// (`graphrag_summary:cluster:<hub>`) never matches the double-prefix
    /// pattern and always survives. Called once at kernel boot.
    ///
    /// Follows the same satellite-table contract as `delete_node()` — edges,
    /// node_traces, node_embeddings, node_sparse_embeddings, nodes, and
    /// nodes_fts are all cleaned up (node_embeddings has an `ON DELETE
    /// CASCADE` FK that IS enforced under the vendored SQLite build —
    /// SQLITE_DEFAULT_FOREIGN_KEYS=1, libsqlite3-sys build.rs:201, documented
    /// in tests.rs:1320-1324 — while node_sparse_embeddings has no FK at all,
    /// schema v24), plus the GraphRAG-specific cluster_summaries table.
    /// Everything except nodes_fts (which is keyed by rowid, not id) happens
    /// inside one transaction.
    /// Returns (nodes_deleted, edges_deleted, cluster_summaries_deleted).
    pub async fn purge_legacy_nested_graphrag_summaries(&self) -> Result<(usize, usize, usize)> {
        const NESTED_PATTERN: &str = "graphrag_summary:%graphrag_summary:%";
        // `find_clusters()` (graph_rag.rs) excludes any `graphrag_summary:%`-prefixed
        // id from the hub-candidate pool, so no *valid* cluster_id can ever contain
        // that substring — only corrupted ones can. A single occurrence is enough:
        // graph_rag.rs builds `node_id = format!("graphrag_summary:{cluster_id}")`,
        // i.e. one extra `graphrag_summary:` prefix on the node id vs. the
        // cluster_id it's keyed by, so a doubly-nested node id
        // (`graphrag_summary:cluster:graphrag_summary:cluster:X`) has a
        // cluster_id of `cluster:graphrag_summary:cluster:X` — containing the
        // marker only once.
        const CLUSTER_SUMMARY_PATTERN: &str = "%graphrag_summary:%";
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();

            let mut stmt = conn.prepare("SELECT id, rowid FROM nodes WHERE id LIKE ?1")?;
            let matches: Vec<(String, i64)> = stmt
                .query_map(params![NESTED_PATTERN], |r| Ok((r.get(0)?, r.get(1)?)))?
                .filter_map(|r| r.ok())
                .collect();
            drop(stmt);

            if matches.is_empty() {
                return Ok((0, 0, 0));
            }

            let tx = conn.unchecked_transaction()?;
            // Paso 1.1: ni en el arranque se borra un nodo solo. Los nodos
            // legacy corruptos se ARCHIVAN (id y contenido quedan, fuera de
            // recall y de los pools de mantenimiento); lo que sí sale es lo
            // que causaba el runaway: sus aristas, trazas, embeddings y las
            // filas de cluster_summaries. El FTS se conserva, como en todo
            // archivado de lifecycle.
            let edges_deleted = tx.execute(
                "DELETE FROM edges WHERE source LIKE ?1 OR target LIKE ?1",
                params![NESTED_PATTERN],
            )?;
            tx.execute(
                "DELETE FROM node_traces WHERE node_id LIKE ?1",
                params![NESTED_PATTERN],
            )?;
            tx.execute(
                "DELETE FROM node_embeddings WHERE node_id LIKE ?1",
                params![NESTED_PATTERN],
            )?;
            tx.execute(
                "DELETE FROM node_sparse_embeddings WHERE node_id LIKE ?1",
                params![NESTED_PATTERN],
            )?;
            // cluster_summaries rows keyed by a nested cluster_id (the summary
            // table counterpart of the corrupted node ids). GraphRAG-specific,
            // so delete_node() doesn't need to know about it.
            let cluster_summaries_deleted = tx.execute(
                "DELETE FROM cluster_summaries WHERE cluster_id LIKE ?1",
                params![CLUSTER_SUMMARY_PATTERN],
            )?;
            let nodes_deleted = super::archive_nodes_where(
                &tx, "id LIKE ?1", &[&NESTED_PATTERN],
                "purge_legacy_nested_graphrag_summaries",
            )?;
            tx.commit()?;

            info!(
                "🧹 SilvaDB: archived {} legacy nested graphrag_summary nodes (paso 1.1), removed {} edges, {} cluster_summaries rows",
                nodes_deleted, edges_deleted, cluster_summaries_deleted
            );

            Ok((nodes_deleted, edges_deleted, cluster_summaries_deleted))
        })
    }

    /// Mark a node as protected so it never decays or gets pruned.
    pub async fn protect_node(&self, id: &str) -> Result<()> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.execute(
                "UPDATE nodes SET protected = 1, updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
                params![id],
            )?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// U-SINTESIS-HUERFANA (buffy U-COHERENCIA, TL T6805): invariant — a
    /// `synthesis` node may stay `protected = 1` only while EVERY id in
    /// `metadata.sources` still exists in `nodes`. Deleting a source used to
    /// leave the citation stale: the synthesis kept protected=1, its reinforced
    /// weight and a dead id in `sources`, and `verified_coherent` had no consumer.
    ///
    /// This sweep strips dead ids from `metadata.sources`, records them in
    /// `metadata.orphaned_sources`, sets `verified_coherent=false` and unprotects
    /// the node so normal decay can reclaim it. Call it on a `&Connection` INSIDE
    /// the deletion transaction so the existence checks see the post-delete state
    /// (`rusqlite::Transaction` derefs to `Connection`). Metadata is indexed in
    /// nodes_fts, so each updated row refreshes its FTS entry in the same tx.
    /// Returns the number of synthesis nodes repaired.
    pub(crate) fn sweep_orphan_syntheses_tx(conn: &rusqlite::Connection) -> Result<usize> {
        let mut stmt = conn.prepare(
            "SELECT id, rowid, content, COALESCE(metadata, '{}') FROM nodes WHERE type = 'synthesis'",
        )?;
        let rows: Vec<(String, i64, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        let mut repaired = 0usize;
        for (id, rowid, content, old_metadata) in rows {
            let Ok(mut meta) = serde_json::from_str::<serde_json::Value>(&old_metadata) else {
                continue; // metadata ilegible: no tocar
            };
            if !meta.is_object() {
                continue;
            }
            let Some(sources) = meta.get("sources").and_then(|s| s.as_array()).cloned() else {
                continue;
            };
            let mut alive: Vec<serde_json::Value> = Vec::new();
            let mut dead: Vec<String> = Vec::new();
            for s in &sources {
                match s.as_str() {
                    Some(sid) => {
                        let exists = conn
                            .query_row("SELECT 1 FROM nodes WHERE id = ?1", params![sid], |r| r.get::<_, i64>(0))
                            .optional()?
                            .is_some();
                        if exists {
                            alive.push(s.clone());
                        } else {
                            dead.push(sid.to_string());
                        }
                    }
                    None => alive.push(s.clone()),
                }
            }
            if dead.is_empty() {
                continue;
            }
            {
                let obj = meta.as_object_mut().unwrap();
                obj.insert("sources".to_string(), serde_json::Value::Array(alive));
                let orph = obj
                    .entry("orphaned_sources".to_string())
                    .or_insert_with(|| serde_json::Value::Array(Vec::new()));
                if let Some(arr) = orph.as_array_mut() {
                    for d in &dead {
                        let v = serde_json::Value::String(d.clone());
                        if !arr.contains(&v) {
                            arr.push(v);
                        }
                    }
                }
                obj.insert("verified_coherent".to_string(), serde_json::Value::Bool(false));
            }
            let new_metadata = serde_json::to_string(&meta)?;
            conn.execute(
                "UPDATE nodes SET metadata = ?1, protected = 0, updated_at = CURRENT_TIMESTAMP WHERE id = ?2",
                params![new_metadata, id],
            )?;
            super::fts::fts_refresh_row(conn, rowid, &id, &content, &old_metadata)?;
            repaired += 1;
            warn!(
                "U-SINTESIS-HUERFANA: synthesis '{}' citaba {} fuente(s) borrada(s) {:?}: limpiada de metadata.sources, desprotegida y marcada unverified",
                id,
                dead.len(),
                dead
            );
        }
        Ok(repaired)
    }

    /// U-SINTESIS-HUERFANA: public transactional wrapper, called at boot
    /// (main.rs) to repair syntheses orphaned before this fix existed.
    pub async fn sweep_orphan_syntheses(&self) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let tx = conn.unchecked_transaction()?;
            let n = Self::sweep_orphan_syntheses_tx(&tx)?;
            tx.commit()?;
            Ok(n)
        })
    }

    /// Delete a node and all its edges/traces/embeddings. Returns false if protected.
    pub async fn delete_node(&self, id: &str) -> Result<bool> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let protected: bool = match conn.query_row(
                "SELECT protected FROM nodes WHERE id = ?1",
                params![id], |r| r.get(0),
            ) {
                Ok(protected) => protected,
                // Nodo inexistente: mismo comportamiento que antes (nada que borrar).
                Err(rusqlite::Error::QueryReturnedNoRows) => false,
                // T-DSH-79: cualquier otro error (DB bloqueada/corrupta/columna
                // rota) es fail-closed: no se borra y se avisa.
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        node_id = %id,
                        "delete_node: no se pudo leer 'protected'; fail-closed (no se borra)"
                    );
                    return Ok(false);
                }
            };
            if protected { return Ok(false); }
            let fts_rowid: Option<i64> = match conn.query_row(
                "SELECT rowid FROM nodes WHERE id = ?1",
                params![id], |r| r.get(0),
            ) {
                Ok(rowid) => Some(rowid),
                Err(rusqlite::Error::QueryReturnedNoRows) => None,
                // T-DSH-79: warn, pero NO abortar el borrado (D-23 solo quería
                // abortar si la limpieza FTS en sí falla).
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        node_id = %id,
                        "delete_node: no se pudo leer el rowid FTS; posible documento huérfano"
                    );
                    None
                }
            };
            let tx = conn.unchecked_transaction()?;
            tx.execute("DELETE FROM edges WHERE source = ?1 OR target = ?1", params![id])?;
            tx.execute("DELETE FROM node_traces WHERE node_id = ?1", params![id])?;
            tx.execute("DELETE FROM node_embeddings WHERE node_id = ?1", params![id])?;
            tx.execute("DELETE FROM node_sparse_embeddings WHERE node_id = ?1", params![id])?;
            // D-23: el índice FTS se limpia dentro de la misma transacción. Si
            // fallara, preferimos abortar el borrado entero a dejar un docid
            // huérfano (antes era best-effort y se lo tragaba en silencio).
            if let Some(rid) = fts_rowid {
                super::fts::fts_delete_rowids(&tx, &[rid])?;
            }
            let deleted = tx.execute("DELETE FROM nodes WHERE id = ?1", params![id])?;
            // U-SINTESIS-HUERFANA: repair syntheses that cited this node (same tx).
            Self::sweep_orphan_syntheses_tx(&tx)?;
            tx.commit()?;
            Ok(deleted > 0)
        })
    }

    /// Get list of protected nodes.
    pub async fn get_protected_nodes(&self, limit: usize) -> Result<Vec<GraphNode>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance
                 FROM nodes WHERE protected = 1 ORDER BY updated_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |row| {
                Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for node in rows { results.push(node?); }
            Ok(results)
        })
    }

    /// Apply lazy Ebbinghaus decay to a single node based on elapsed time.
    pub async fn apply_node_decay(&self, node_id: &str) -> Result<f64> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let result: std::result::Result<(f64, Option<i64>), rusqlite::Error> = conn.query_row(
                "SELECT weight, last_touched FROM nodes WHERE id = ?1",
                params![node_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            );
            let (weight, last_touched) = match result {
                Ok((w, Some(lt))) => (w, lt),
                Ok((w, None)) => return Ok(w),
                Err(rusqlite::Error::QueryReturnedNoRows) => {
                    return Err(anyhow::anyhow!("Node not found: {node_id}"));
                }
                Err(e) => {
                    return Err(anyhow::anyhow!("node_decay query failed for {node_id}: {e}"));
                }
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            let elapsed_secs = (now - last_touched) as f64;
            let hours = elapsed_secs / 3600.0;
            if hours < 1.0 { return Ok(weight); }

            let trace_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM node_traces WHERE node_id = ?1 AND touched_at >= ?2",
                params![node_id, now - 86400], |r| r.get(0),
            ).unwrap_or(0);
            let heat = (trace_count as f64 / 240.0).min(1.0);
            let lambda = 0.05;
            let in_degree: i64 = conn.query_row(
                "SELECT COUNT(*) FROM edges WHERE target = ?1",
                params![node_id], |r| r.get(0),
            ).unwrap_or(0);
            let protection = 1.0 / (1.0 + (in_degree as f64).ln().max(0.0));
            let mut lambda_eff = lambda * protection * (1.0 - 0.3 * heat);
            let rejected_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM node_traces WHERE node_id = ?1 AND trace_type = 'rejected' AND touched_at >= ?2",
                params![node_id, now - 86400], |r| r.get(0),
            ).unwrap_or(0);
            if rejected_count > 5 { lambda_eff *= 3.0; }
            // Adaptive decay by node type prefix
            let type_multiplier: f64 = if node_id.starts_with("lesson:intent:") { 3.0 }
                else if node_id.starts_with("concept:") { 0.33 }
                else { 1.0 };
            lambda_eff *= type_multiplier;
            let new_weight = weight * (-lambda_eff * hours).exp();
            let salience = new_weight * (1.0 + (trace_count as f64 + 1.0).ln() * 0.1);
            // Hallazgo #2 (auditoría 2026-09-30): el UPDATE NO movía
            // `last_touched`, así que CADA lectura posterior re-aplicaba el
            // decay del MISMO intervalo congelado (10h congeladas = 10h de
            // decay por cada lectura), acelerando artificialmente la pérdida
            // de peso de los nodos más leídos — justo los que más importan.
            // Mover el ancla a `now` hace el decay idempotente entre lecturas:
            // cada aplicación solo descuenta el tiempo REAL transcurrido desde
            // la aplicación anterior.
            conn.execute(
                "UPDATE nodes SET weight = ?1, salience_score = ?2, last_touched = ?3 WHERE id = ?4",
                params![new_weight, salience, now, node_id],
            )?;
            Ok(new_weight)
        })
    }

    /// Read side of the ASI06 quarantine (D-12), for the operator panel.
    ///
    /// `created_at` is a `DATETIME` stored as TEXT, but the frozen API contract
    /// with the dashboard says integer epoch seconds — so it is cast here, not
    /// in the handler, to keep one source of truth for the shape.
    ///
    /// `agent_id` lives inside the `metadata` JSON blob; corrupt or missing
    /// metadata degrades to `None` instead of failing the whole page.
    pub async fn list_quarantined(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<(i64, Vec<QuarantinedNodeRow>)> {
        let conn = self.conn.lock().await;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM nodes WHERE quarantined = 1",
            [],
            |row| row.get(0),
        )?;
        let mut stmt = conn.prepare(
            "SELECT id, content, quarantine_reason, provenance, metadata,
                    CAST(strftime('%s', created_at) AS INTEGER)
             FROM nodes
             WHERE quarantined = 1
             ORDER BY created_at DESC, id ASC
             LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt
            .query_map(params![limit, offset], |row| {
                let metadata: Option<String> = row.get(4)?;
                let agent_id = metadata
                    .as_deref()
                    .and_then(|m| serde_json::from_str::<serde_json::Value>(m).ok())
                    .and_then(|v| v.get("agent_id").and_then(|a| a.as_str()).map(str::to_string));
                Ok(QuarantinedNodeRow {
                    id: row.get(0)?,
                    content: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    quarantine_reason: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    provenance: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    agent_id,
                    created_at: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((total, rows))
    }

    /// Lift a node out of ASI06 quarantine.
    ///
    /// `Ok(false)` means "there was nothing to release" — unknown id, or a node
    /// that was never quarantined — which the endpoint renders as the same 404.
    /// Clearing `quarantine_reason` matters: leaving a stale reason behind would
    /// let a later bug re-quarantine with an unrelated explanation.
    pub async fn release_quarantine(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().await;
        let changed = conn.execute(
            "UPDATE nodes SET quarantined = 0, quarantine_reason = NULL
             WHERE id = ?1 AND quarantined = 1",
            params![id],
        )?;
        Ok(changed > 0)
    }

    /// MEM-3 v2: caduca la version viva de una nota de estado con esta clave.
    ///
    /// NO borra: marca `valid_until = ahora`, asi que el texto anterior sigue en la
    /// base (auditable, recuperable) pero deja de ser la version vigente de la clave.
    /// Devuelve el id caducado, si habia uno vivo.
    ///
    /// v4 (T3038): solo caduca nodos que **sean** de estado
    /// (`json_extract(metadata,'$.kind') = 'state'`). Sin ese filtro, un nodo normal
    /// cuyo `metadata.topic` coincidiera con la clave de un estado se caducaria por
    /// error. Y excluye el nodo recien escrito (`nuevo_id`), que es la version nueva.
    pub async fn expire_live_state_by_key_excluding(
        &self,
        topic_key: &str,
        now: i64,
        nuevo_id: &str,
    ) -> Result<Option<String>> {
        let conn = self.conn.lock().await;
        let previo: Option<String> = conn
            .query_row(
                "SELECT id FROM nodes
                 WHERE topic_key = ?1
                   AND lower(coalesce(json_extract(metadata, '$.kind'), '')) = 'state'
                   AND id <> ?3
                   AND (valid_until IS NULL OR valid_until > ?2)
                 ORDER BY updated_at DESC LIMIT 1",
                params![topic_key, now, nuevo_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(ref id) = previo {
            conn.execute(
                "UPDATE nodes SET valid_until = ?2 WHERE id = ?1",
                params![id, now],
            )?;
        }
        Ok(previo)
    }

    /// Get node access traces (stigmergy).
    pub async fn get_node_traces(&self, node_id: &str, limit: usize) -> Result<Vec<NodeTrace>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT node_id, agent_id, touched_at, trace_type FROM node_traces WHERE node_id = ?1 ORDER BY touched_at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![node_id, limit as i64], |row| {
                Ok(NodeTrace {
                    node_id: row.get(0)?, agent_id: row.get(1)?,
                    touched_at: row.get(2)?, trace_type: row.get(3)?,
                })
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })
    }

    /// ASI06 (D-9/H5): de `ids`, cuáles están en cuarentena (`quarantined = 1`).
    ///
    /// Un solo `SELECT ... IN (...)` en vez de N consultas: la consolidación
    /// filtra hasta 15 candidatos y no queremos 15 round-trips bajo el mismo
    /// mutex. Devuelve solo los que están marcados; el llamante resta.
    pub async fn quarantined_subset(&self, ids: &[String]) -> Vec<String> {
        if ids.is_empty() {
            return Vec::new();
        }
        let placeholders = ids
            .iter()
            .enumerate()
            .map(|(i, _)| format!("?{}", i + 1))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT id FROM nodes WHERE quarantined = 1 AND id IN ({placeholders})"
        );
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = match conn.prepare(&sql) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("quarantined_subset: prepare failed: {e}");
                    return Vec::new();
                }
            };
            let params_vec: Vec<&dyn rusqlite::ToSql> =
                ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            match stmt.query_map(params_vec.as_slice(), |row| row.get::<_, String>(0)) {
                Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
                Err(e) => {
                    tracing::warn!("quarantined_subset: query failed: {e}");
                    Vec::new()
                }
            }
        })
    }

    /// Count traces for a node since the given unix timestamp.
    pub async fn get_trace_count_since(&self, node_id: &str, since_unix: i64) -> Result<u32> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM node_traces WHERE node_id = ?1 AND touched_at >= ?2",
                params![node_id, since_unix], |row| row.get(0),
            )?;
            Ok(count as u32)
        })
    }

    /// Count traces of a specific type for a node since a unix timestamp.
    pub async fn get_trace_count_by_type(&self, node_id: &str, trace_type: &str, since_unix: i64) -> Result<u32> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM node_traces WHERE node_id = ?1 AND trace_type = ?2 AND touched_at >= ?3",
                params![node_id, trace_type, since_unix], |row| row.get(0),
            )?;
            Ok(count as u32)
        })
    }

    /// Right to be forgotten: delete all nodes and edges for an agent.
    pub async fn forget_agent(&self, agent_id: &str) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let pattern = format!("%\"agent\":\"{}\"%", agent_id);
            let tx = conn.unchecked_transaction()?;
            // Paso 1.1: borrar lo pide una persona y deja lápida. Como
            // forget_memory: tumba por id y por hash de cada versión, y
            // purga de node_history, para que lo olvidado no resucite ni
            // siga legible por la historia.
            let victimas: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT id, COALESCE(content_hash, '') FROM nodes WHERE metadata LIKE ?1",
                )?;
                let rows = stmt.query_map(params![pattern], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
                rows.collect::<std::result::Result<Vec<_>, _>>()?
            };
            for (id, hash) in &victimas {
                tx.execute(
                    "INSERT OR REPLACE INTO node_tombstones (id, content_hash, reason, forgotten_at) \
                     VALUES (?1, ?2, ?3, strftime('%s','now'))",
                    params![id, hash, format!("forget_agent:{agent_id}")],
                )?;
                let versiones: Vec<(i64, String)> = {
                    let mut stmt = tx.prepare(
                        "SELECT version, content_hash FROM node_history WHERE node_id = ?1",
                    )?;
                    let rows = stmt.query_map(params![id], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                };
                for (version, vhash) in &versiones {
                    if !vhash.is_empty() {
                        tx.execute(
                            "INSERT OR REPLACE INTO node_tombstones \
                             (id, content_hash, reason, forgotten_at) \
                             VALUES (?1, ?2, ?3, strftime('%s','now'))",
                            params![format!("{id}#v{version}"), vhash, format!("forget_agent:{agent_id}")],
                        )?;
                    }
                }
                tx.execute("DELETE FROM node_history WHERE node_id = ?1", params![id])?;
            }
            let deleted = super::fts::delete_nodes_where(&tx, "metadata LIKE ?", &[&pattern])?;
            tx.execute(
                "DELETE FROM edges WHERE source NOT IN (SELECT id FROM nodes) OR target NOT IN (SELECT id FROM nodes)",
                [],
            )?;
            // U-SINTESIS-HUERFANA: right-to-be-forgotten also orphans syntheses
            // citing the removed agent nodes (same tx, post-delete state).
            Self::sweep_orphan_syntheses_tx(&tx)?;
            tx.commit()?;
            info!("SilvaDB: Right to be forgotten. Agent '{}' removed {} nodes.", agent_id, deleted);
            Ok(deleted)
        })
    }

    /// Mark node as private (not shared in collective memory).
    ///
    /// T-DSH-164: `metadata` esta indexada en `nodes_fts`; UPDATE + refresco
    /// del espejo en la misma transaccion.
    pub async fn make_private(&self, node_id: &str) -> Result<()> {
        tokio::task::block_in_place(|| {
            let mut conn = self.conn.blocking_lock();
            let tx = conn.transaction()?;
            let old = tx.query_row(
                "SELECT rowid, content, COALESCE(metadata, '{}') FROM nodes WHERE id = ?1",
                params![node_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            );
            let Ok((rowid, old_content, old_metadata)) = old else {
                tx.commit()?;
                return Ok(());
            };
            tx.execute(
                "UPDATE nodes SET metadata = json_set(COALESCE(metadata, '{}'), '$.private', true) WHERE id = ?1",
                params![node_id],
            )?;
            super::fts::fts_refresh_row(&tx, rowid, node_id, &old_content, &old_metadata)?;
            tx.commit()?;
            Ok::<(), anyhow::Error>(())
        })?;
        Ok(())
    }

    /// Get total node count.
    pub async fn node_count(&self) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0))?;
            Ok(count as usize)
        })
    }

    /// Count nodes by type. Used by drift guard probe.
    pub async fn count_by_type(&self, node_type: &str) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM nodes WHERE type = ?1",
                params![node_type],
                |row| row.get(0),
            )?;
            Ok(count as usize)
        })
    }

    /// Count nodes by type, EXCLUDING nodes superseded by a newer node
    /// (metadata.superseded_by set). Used by the drift_guard canary: the
    /// superseded summaries are already replaced by a newer one and nobody
    /// recalls them, so counting them makes the synthetic/factual ratio look
    /// far worse than reality (drift_ratio=4.56 incident, 2026-09).
    pub async fn count_active_by_type(&self, node_type: &str) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM nodes \
                 WHERE type = ?1 \
                   AND json_extract(COALESCE(metadata, '{}'), '$.superseded_by') IS NULL",
                params![node_type],
                |row| row.get(0),
            )?;
            Ok(count as usize)
        })
    }

    /// Count superseded nodes of a type older than `min_age_days`, i.e. the
    /// pruning candidates for the night consolidation (they were already
    /// replaced by a newer node and nobody recalls them).
    pub async fn count_prunable_superseded(&self, node_type: &str, min_age_days: u32) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM nodes \
                 WHERE type = ?1 \
                   AND lifecycle_state != 'archived' \
                   AND json_extract(COALESCE(metadata, '{}'), '$.superseded_by') IS NOT NULL \
                   AND updated_at < datetime('now', ?2)",
                params![node_type, format!("-{min_age_days} days")],
                |row| row.get(0),
            )?;
            Ok(count as usize)
        })
    }

    /// Archive superseded nodes of a type older than `min_age_days`
    /// (paso 1.1: antes los BORRABA — 70 de los 86 perdidos en la prueba
    /// del TL y los 1.941 resúmenes de la copia real; la enmienda de
    /// ADR-012 que lo justificaba como «recolección de basura» queda
    /// revertida). Solo toca nodos que (a) son de un tipo resumen,
    /// (b) llevan metadata.superseded_by y (c) pasaron la gracia. Nunca
    /// toca resúmenes activos, memoria factual ni identidad, y un ya
    /// archivado no vuelve a contar.
    pub async fn prune_superseded(&self, node_type: &str, min_age_days: u32) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let age = format!("-{min_age_days} days");
            let deleted = super::archive_nodes_where(
                &conn,
                "type = ?1 \
                   AND json_extract(COALESCE(metadata, '{}'), '$.superseded_by') IS NOT NULL \
                   AND updated_at < datetime('now', ?2)",
                &[&node_type, &age],
                "prune_superseded",
            )?;
            if deleted > 0 {
                tracing::info!("🌲 SilvaDB: archived {deleted} superseded '{node_type}' nodes older than {min_age_days} days (paso 1.1: nada se borra solo)");
            }
            Ok(deleted)
        })
    }

    /// Fetch nodes matching any of the given types, ordered by weight DESC.
    pub async fn get_nodes_by_types(&self, types: &[&str], limit: usize) -> Result<Vec<GraphNode>> {
        let placeholders: String = types.iter().enumerate()
            .map(|(i, _)| format!("?{}", i + 1))
            .collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, \
             created_at, updated_at, shareable, valid_from, valid_until, provenance \
             FROM nodes WHERE type IN ({placeholders}) AND lifecycle_state != 'archived' ORDER BY weight DESC LIMIT {limit}"
        );
        let mut found = tokio::task::block_in_place(|| -> Result<Vec<GraphNode>> {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(
                rusqlite::params_from_iter(types.iter()),
                |row| Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                }),
            )?;
            rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
        })?;
        self.retain_visible_to_request(&mut found, |n| n.id.as_str()).await;
        Ok(found)
    }

    /// Count nodes that have a non-empty topic_key.
    pub async fn count_nodes_with_topic_key(&self) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM nodes WHERE topic_key IS NOT NULL AND topic_key != ''",
                [], |row| row.get(0),
            )?;
            Ok(count as usize)
        })
    }

    /// Count nodes that have a stored embedding in node_embeddings table.
    pub async fn count_nodes_with_embedding(&self) -> Result<usize> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let count: i64 = conn.query_row(
                "SELECT COUNT(DISTINCT node_id) FROM node_embeddings",
                [], |row| row.get(0),
            )?;
            Ok(count as usize)
        })
    }

    /// Reactivate a node reached through an explicit agent recall/ingest path.
    /// Quarantined nodes do not advance. Only archived rows increment the
    /// reactivation counter; ordinary accesses update the timestamp only.
    pub async fn record_agent_access(&self, node_id: &str, timestamp: i64) -> Result<()> {
        let was_archived = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // Memoria explicable: capture prior state so the reactivation
            // transition carries actor-class (agent) and reason.
            let prior: String = conn
                .query_row(
                    "SELECT lifecycle_state FROM nodes WHERE id = ?1 AND quarantined = 0",
                    params![node_id],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            conn.execute(
                "UPDATE nodes
                 SET lifecycle_state = CASE
                         WHEN lifecycle_state = 'archived' THEN 'active'
                         ELSE lifecycle_state
                     END,
                     reactivation_count = CASE
                         WHEN lifecycle_state = 'archived' THEN reactivation_count + 1
                         ELSE reactivation_count
                     END,
                     last_agent_access = CASE
                         WHEN last_agent_access < ?1 THEN ?1
                         ELSE last_agent_access
                     END
                 WHERE id = ?2 AND quarantined = 0",
                params![timestamp, node_id],
            )?;
            Ok::<bool, anyhow::Error>(prior == "archived")
        })?;
        if was_archived {
            tokio::task::block_in_place(|| {
                let conn = self.conn.blocking_lock();
                conn.execute(
                    "INSERT INTO node_transitions (node_id, ts, kind, from_state, to_state, reason) \
                     VALUES (?1, ?2, 'agent', 'archived', 'active', 'reactivated-by-agent-recall')",
                    params![node_id, timestamp],
                )
            })?;
        }
        Ok(())
    }

    /// Create or update agent identity node.
    pub async fn update_agent_identity(&self, agent_id: &str, agent_name: &str, session_count: usize, first_seen: &str) -> Result<()> {
        let node_id = format!("agent:{agent_id}");
        let metadata = serde_json::json!({
            "agent": agent_id, "name": agent_name,
            "sessions": session_count, "first_seen": first_seen,
            "last_active": chrono::Utc::now().to_rfc3339()
        }).to_string();
        self.upsert_node(&node_id, "identity", &format!("Agent {agent_name} ({session_count} sessions)"), &metadata).await?;
        info!("SilvaDB: Agent identity updated for '{}' ({} sessions)", agent_name, session_count);
        Ok(())
    }

    /// Get agent identity node by agent_id.
    pub async fn get_agent_identity(&self, agent_id: &str) -> Result<Option<GraphNode>> {
        let node_id = format!("agent:{agent_id}");
        self.get_node(&node_id).await
    }

    /// Get N most recently updated nodes.
    pub async fn get_recent_nodes(&self, limit: usize) -> Result<Vec<GraphNode>> {
        let mut found = tokio::task::block_in_place(|| -> Result<Vec<_>> {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance
                 FROM nodes ORDER BY updated_at DESC LIMIT ?1"
            )?;
            let rows = stmt.query_map(params![limit as i64], |row| {
                Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })?;
        self.retain_visible_to_request(&mut found, |n| n.id.as_str()).await;
        Ok(found)
    }

    /// Get all nodes (for export/visualization).
    pub async fn get_all_nodes(&self) -> Result<Vec<GraphNode>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance FROM nodes"
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })
    }

    /// Get top-N nodes by weight above a minimum threshold.
    /// Paso 1.1: los archivados quedan fuera de los pools de
    /// mantenimiento (dedup/decay/autolink/grafo): ya están fuera de
    /// recall y re-fusionarlos o re-decaerlos sería trabajo fantasma.
    pub async fn get_nodes_limited(&self, limit: usize, min_weight: f64) -> Result<Vec<GraphNode>> {
        self.select_nodes(
            "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance \
             FROM nodes WHERE weight >= ?1 AND lifecycle_state != 'archived' ORDER BY weight DESC, id DESC LIMIT ?2",
            vec![min_weight.into(), (limit as i64).into()],
        )
        .await
    }

    /// Muestra variada para el panel: lo mas reciente de cada tipo, por turnos.
    /// Por peso salen casi solo sintesis automaticas.
    pub async fn get_nodes_varied(&self, limit: usize, min_weight: f64) -> Result<Vec<GraphNode>> {
        self.select_nodes(
            "SELECT n.id, n.type, n.content, n.metadata, n.weight, n.protected, n.conflicted, n.topic_key, n.created_at, n.updated_at, n.shareable, n.valid_from, n.valid_until, n.provenance \
             FROM (SELECT id, type, ROW_NUMBER() OVER (PARTITION BY type ORDER BY updated_at DESC, id) AS turno FROM nodes \
                   WHERE weight >= ?1 AND lifecycle_state != 'archived' \
                   AND type NOT IN ('routing_anchor', 'routing_anchor_archived', 'agent_reputation', 'system', 'test', 'canvas_state') AND quarantined = 0 AND auth_revoked = 0) t \
             JOIN nodes n ON n.id = t.id ORDER BY t.turno, t.type LIMIT ?2",
            vec![min_weight.into(), (limit as i64).into()],
        )
        .await
    }

    /// Los nodos pedidos, sin decaimiento ni contar acceso: para vistas que sondean.
    pub async fn peek_nodes(&self, ids: &[String]) -> Result<Vec<GraphNode>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let huecos = vec!["?"; ids.len()].join(",");
        let sql = format!(
            "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance \
             FROM nodes WHERE id IN ({huecos}) AND lifecycle_state != 'archived' AND quarantined = 0 AND auth_revoked = 0"
        );
        self.select_nodes(&sql, ids.iter().map(|i| i.clone().into()).collect()).await
    }

    async fn select_nodes(&self, sql: &str, args: Vec<rusqlite::types::Value>) -> Result<Vec<GraphNode>> {
        let mut found = tokio::task::block_in_place(|| -> Result<Vec<_>> {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args), |row| {
                Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })?;
        self.retain_visible_to_request(&mut found, |n| n.id.as_str()).await;
        Ok(found)
    }

    /// J-8: fetch lightweight (id, type, content, owner_scope) rows whose owner_scope starts
    /// with `scope_prefix` (hierarchical prefix match — e.g. "user:alice" matches
    /// "user:alice/session:s1/agent:claude"). Returns tuples instead of `GraphNode` to avoid
    /// widening the struct's ~20 existing construction sites for this one filtered view.
    pub async fn get_nodes_by_scope_prefix(
        &self,
        scope_prefix: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, String, Option<String>)>> {
        let mut found = tokio::task::block_in_place(|| -> Result<Vec<_>> {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, type, content, owner_scope FROM nodes \
                 WHERE owner_scope = ?1 OR owner_scope LIKE ?1 || '/%' \
                 ORDER BY weight DESC LIMIT ?2"
            )?;
            let rows = stmt.query_map(rusqlite::params![scope_prefix, limit as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })?;
        self.retain_visible_to_request(&mut found, |r| r.0.as_str()).await;
        Ok(found)
    }

    /// Pentest A-11: owner_scope de un nodo (None si no existe o es
    /// colectivo), para compuertas de visibilidad/propiedad sin
    /// ensanchar `GraphNode`.
    pub async fn node_owner_scope(&self, id: &str) -> Option<String> {
        let id = id.to_string();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            conn.query_row(
                "SELECT owner_scope FROM nodes WHERE id = ?1",
                rusqlite::params![id],
                |row| row.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten()
        })
    }

    /// Pentest A-11: owner_scope de varios nodos de una vez, para
    /// filtrar resultados de búsqueda sin N consultas.
    pub async fn node_owner_scopes(
        &self,
        ids: &[String],
    ) -> std::collections::HashMap<String, Option<String>> {
        let ids = ids.to_vec();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut out = std::collections::HashMap::new();
            if let Ok(mut stmt) =
                conn.prepare("SELECT owner_scope FROM nodes WHERE id = ?1")
            {
                for id in &ids {
                    let scope = stmt
                        .query_row(rusqlite::params![id], |row| {
                            row.get::<_, Option<String>>(0)
                        })
                        .ok()
                        .flatten();
                    out.insert(id.clone(), scope);
                }
            }
            out
        })
    }

    /// Paginated node fetch ordered by id for stable export.
    pub async fn get_nodes_paginated(&self, limit: usize, offset: usize) -> Result<Vec<GraphNode>> {
        let mut found = tokio::task::block_in_place(|| -> Result<Vec<_>> {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance \
                 FROM nodes ORDER BY id LIMIT ?1 OFFSET ?2"
            )?;
            let rows = stmt.query_map(rusqlite::params![limit as i64, offset as i64], |row| {
                Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? == 1,
                    conflicted: row.get::<_, i32>(6)? == 1,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })?;
        self.retain_visible_to_request(&mut found, |n| n.id.as_str()).await;
        Ok(found)
    }

    /// Query nodes by exact type and content prefix.
    pub async fn get_nodes_by_type_and_prefix(&self, node_type: &str, content_prefix: &str, limit: usize) -> Result<Vec<GraphNode>> {
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let pattern = format!("{content_prefix}%");
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance \
                 FROM nodes WHERE type = ?1 AND content LIKE ?2 ORDER BY weight DESC, id DESC LIMIT ?3"
            )?;
            let rows = stmt.query_map(rusqlite::params![node_type, pattern, limit as i64], |row| {
                Ok(GraphNode {
                    id: row.get(0)?, node_type: row.get(1)?, content: row.get(2)?,
                    metadata: row.get(3)?, weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? != 0,
                    conflicted: row.get::<_, i32>(6)? != 0,
                    topic_key: row.get(7)?, created_at: read_timestamp(row, 8)?, updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            let mut results = Vec::new();
            for row in rows { results.push(row?); }
            Ok(results)
        })
    }

    pub async fn get_identity_nodes(&self) -> Result<Vec<GraphNode>> {
        let mut found = tokio::task::block_in_place(|| -> Result<Vec<GraphNode>> {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT id, type, content, metadata, weight, protected, conflicted, topic_key, created_at, updated_at, shareable, valid_from, valid_until, provenance FROM nodes WHERE type = 'identity'"
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(GraphNode {
                    id: row.get(0)?,
                    node_type: row.get(1)?,
                    content: row.get(2)?,
                    metadata: row.get(3)?,
                    weight: row.get(4)?,
                    protected: row.get::<_, i32>(5)? == 1,
                    conflicted: row.get::<_, i32>(6)? == 1,
                    topic_key: row.get(7)?,
                    created_at: read_timestamp(row, 8)?,
                    updated_at: read_timestamp(row, 9)?,
                    shareable: row.get::<_, i32>(10)? != 0,
                    content_hash: "".to_string(),
                    valid_from: row.get(11)?, valid_until: row.get(12)?,
                    provenance: row.get(13)?,
                    last_touched: Utc::now(),
                })
            })?;
            
            let mut results = Vec::new();
            for node in rows.flatten() {
                results.push(node);
            }
            Ok(results)
        })?;
        self.retain_visible_to_request(&mut found, |n| n.id.as_str()).await;
        Ok(found)
    }
}

/// Build contextual text for embedding (Contextual Retrieval pattern).
/// Prepends document origin metadata before the content so the embedding
/// captures WHERE the chunk came from, not just WHAT it says.
/// Offline-friendly: uses only metadata already stored in the node — no LLM call.
pub fn build_contextual_text(metadata_json: &str, content: &str) -> String {
    let Ok(meta) = serde_json::from_str::<serde_json::Value>(metadata_json) else {
        return content.to_string();
    };
    let source = meta.get("source_file")
        .or_else(|| meta.get("source"))
        .or_else(|| meta.get("file"))
        .and_then(|v| v.as_str());
    let heading = meta.get("heading_path")
        .or_else(|| meta.get("section"))
        .or_else(|| meta.get("heading"))
        .and_then(|v| v.as_str());
    match (source, heading) {
        (Some(s), Some(h)) => format!("[{s} > {h}]\n{content}"),
        (Some(s), None)    => format!("[{s}]\n{content}"),
        _                  => content.to_string(),
    }
}

#[cfg(test)]
mod tests {

    /// La vista de raices: la muestra variada trae de cada tipo, y mirar no cuenta como acceso.
    #[tokio::test(flavor = "multi_thread")]
    async fn muestra_variada_y_lectura_sin_efectos() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        for i in 0..5 {
            db.upsert_node(&format!("c{i}"), "coloquio_memory", &format!("charla {i}"), "{}").await.unwrap();
        }
        db.upsert_node("l1", "lesson", "una leccion", "{}").await.unwrap();
        db.upsert_node("r1", "routing_anchor", "ancla interna", "{}").await.unwrap();

        let ids: Vec<String> = db.get_nodes_varied(2, 0.0).await.unwrap().into_iter().map(|n| n.id).collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.contains(&"l1".to_string()), "la leccion entra aunque haya mas charlas: {ids:?}");
        let todos = db.get_nodes_varied(50, 0.0).await.unwrap();
        assert!(todos.iter().all(|n| n.id != "r1"), "las anclas internas no se dibujan");

        let accesos = || async {
            db.conn.lock().await
                .query_row("SELECT access_count FROM nodes WHERE id = 'l1'", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let antes = accesos().await;
        let vistos = db.peek_nodes(&["l1".to_string()]).await.unwrap();
        assert_eq!(vistos.len(), 1);
        assert_eq!(accesos().await, antes, "el panel mira sin tocar la memoria");

        db.conn.lock().await.execute("UPDATE nodes SET quarantined = 1 WHERE id = 'l1'", []).unwrap();
        assert!(db.peek_nodes(&["l1".to_string()]).await.unwrap().is_empty(), "en cuarentena no se mira");
        assert!(db.get_nodes_varied(50, 0.0).await.unwrap().iter().all(|n| n.id != "l1"), "ni se dibuja");
    }

    /// MEM-3 v2 (T3031): sustituir una nota de estado NO puede destruir la anterior.
    ///
    /// La clave `state:<space>` se guarda en `topic_key`; al escribir una nueva, la
    /// viva se caduca (`valid_until = ahora`) y **sigue en la base** con su texto.
    #[tokio::test(flavor = "multi_thread")]
    async fn mem3_expirar_estado_conserva_la_version_anterior() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        let meta = r#"{"kind":"state","space":"tl-global-map"}"#;

        // Un nodo NORMAL cuyo topic coincide con la clave de estado: NO debe caducarse.
        db.upsert_node(
            "no-es-estado",
            "agent_memory",
            "nota normal, no es estado",
            r#"{"topic":"state:tl-global-map"}"#,
        )
        .await
        .unwrap();

        db.upsert_node("estado-v1", "agent_memory", "estado: paso 1", meta).await.unwrap();
        let v1 = db.get_node("estado-v1").await.unwrap().unwrap();
        assert_eq!(v1.topic_key.as_deref(), Some("state:tl-global-map"), "la clave se guarda en topic_key");
        assert!(v1.valid_until.is_none(), "recien escrita: viva");

        // Llega la version nueva: se caduca la viva ANTES de escribir la nueva.
        let ahora = chrono::Utc::now().timestamp();
        let previo = db
            .expire_live_state_by_key_excluding("state:tl-global-map", ahora, "estado-v2")
            .await
            .unwrap();
        assert_eq!(previo.as_deref(), Some("estado-v1"), "devuelve la version caducada");

        let v1_despues = db.get_node("estado-v1").await.unwrap().unwrap();
        assert_eq!(v1_despues.content, "estado: paso 1", "el texto anterior NO se borra");
        assert_eq!(v1_despues.valid_until, Some(ahora), "pero queda caducada");

        // El nodo normal con el mismo topic sigue VIVO: no era una nota de estado.
        let normal = db.get_node("no-es-estado").await.unwrap().unwrap();
        assert!(normal.valid_until.is_none(), "un nodo normal no se caduca por parecerse en topic");
        assert_eq!(normal.content, "nota normal, no es estado");

        // Y la version NUEVA (excluida) seguiria viva.
        db.upsert_node("estado-v2", "agent_memory", "estado: paso 2", meta).await.unwrap();
        let v2 = db.get_node("estado-v2").await.unwrap().unwrap();
        assert!(v2.valid_until.is_none(), "la version nueva no se caduca a si misma");

        // Una segunda llamada ya no encuentra version viva: no hay nada que caducar.
        let otra_vez = db
            .expire_live_state_by_key_excluding("state:tl-global-map", ahora, "estado-v3")
            .await
            .unwrap();
        assert_eq!(otra_vez, Some("estado-v2".to_string()), "caduca la viva que queda (estado-v2)");
    }

    // Regression test for the CPU-runaway incident found live 2026-09-26:
    // flag_contradiction_nodes() flagged every GraphRAG summary node and
    // every agent identity node as conflicted=1 on every pass, because it
    // treated the intentional one-to-many fan-out of `member_of` and
    // `remembers` edges as a factual contradiction (>1 distinct target for
    // the same predicate). ConsensusEngine::resolve_conflicts() then
    // unmarked them, and the next pass re-marked them — a perpetual loop
    // that pinned CPU at ~2000% sustained. This locks in the exclusion so
    // it can't silently regress.
    #[tokio::test(flavor = "multi_thread")]
    async fn flag_contradiction_nodes_ignores_member_of_fan_out() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node_with_validity(
            "graphrag_summary:cluster:hub", "summary", "a cluster summary", "{}",
            crate::memory::silva::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        ).await.unwrap();
        for i in 0..5 {
            let member_id = format!("member_{i}");
            db.upsert_node(&member_id, "memory", "a member node", "{}").await.unwrap();
            db.add_edge("graphrag_summary:cluster:hub", &member_id, "member_of", 1.0, "{}").await.unwrap();
        }

        db.flag_contradiction_nodes().await.unwrap();

        let node = db.get_node("graphrag_summary:cluster:hub").await.unwrap().unwrap();
        assert!(
            !node.conflicted,
            "member_of fan-out for GraphRAG summary node must never be flagged as a contradiction"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn flag_contradiction_nodes_ignores_remembers_fan_out() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("agent_memory:claude-code", "agent_identity", "agent identity", "{}").await.unwrap();
        for i in 0..5 {
            let memory_id = format!("memory:{i}");
            db.upsert_node(&memory_id, "memory", "a remembered thing", "{}").await.unwrap();
            db.add_edge("agent_memory:claude-code", &memory_id, "remembers", 1.0, "{}").await.unwrap();
        }

        db.flag_contradiction_nodes().await.unwrap();

        let node = db.get_node("agent_memory:claude-code").await.unwrap().unwrap();
        assert!(
            !node.conflicted,
            "remembers fan-out (one agent identity, many remembered things) must never be flagged as a contradiction"
        );
    }

    /// T1277-B2: la paginación de conflictos ocurre EN SQL (LIMIT) y el
    /// total se cuenta aparte (COUNT(*)), no cargando el conjunto entero.
    #[tokio::test(flavor = "multi_thread")]
    async fn conflicted_page_limits_in_sql_and_counts_total() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        for i in 0..3 {
            let id = format!("cp_conf_{i}");
            db.upsert_node(&id, "fact", "conflicted content", "{}").await.unwrap();
            db.mark_conflicted(&id, true).await.unwrap();
        }
        db.upsert_node("cp_clean", "fact", "clean content", "{}").await.unwrap();

        let (page, total) = db.get_conflicted_page(2).await.unwrap();
        assert_eq!(page.len(), 2, "LIMIT respected in SQL");
        assert!(page.iter().all(|n| n.conflicted), "page only conflicted");
        assert_eq!(total, 3, "COUNT(*) independent of the page limit");

        let (all, total_all) = db.get_conflicted_page(50).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(total_all, 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn flag_contradiction_nodes_still_flags_real_contradictions() {
        // Genuine contradiction: same predicate, two different targets, both
        // with NULL valid_from — the exclusion must not swallow real cases.
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("claim_a", "concept", "a claim", "{}").await.unwrap();
        db.upsert_node("target_1", "concept", "target one", "{}").await.unwrap();
        db.upsert_node("target_2", "concept", "target two", "{}").await.unwrap();
        db.add_edge("claim_a", "target_1", "asserts", 1.0, "{}").await.unwrap();
        db.add_edge("claim_a", "target_2", "asserts", 1.0, "{}").await.unwrap();

        db.flag_contradiction_nodes().await.unwrap();

        let node = db.get_node("claim_a").await.unwrap().unwrap();
        assert!(
            node.conflicted,
            "a genuine same-predicate contradiction must still be flagged"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn flag_contradiction_nodes_flags_semantic_member_of_contradiction() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("capital_of_france", "concept", "capital of France", "{}").await.unwrap();
        db.upsert_node("paris", "concept", "Paris", "{}").await.unwrap();
        db.upsert_node("lyon", "concept", "Lyon", "{}").await.unwrap();
        // Two conflicting member_of edges for non-summary node, NULL valid_from (genuine contradiction)
        db.add_edge("capital_of_france", "paris", "member_of", 1.0, "{}").await.unwrap();
        db.add_edge("capital_of_france", "lyon", "member_of", 1.0, "{}").await.unwrap();

        db.flag_contradiction_nodes().await.unwrap();

        let node = db.get_node("capital_of_france").await.unwrap().unwrap();
        assert!(
            node.conflicted,
            "semantic member_of contradiction for non-summary node must be flagged as conflicted"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn flag_contradiction_nodes_supersedes_semantic_member_of() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("ceo_of_acme", "concept", "CEO of Acme", "{}").await.unwrap();
        db.upsert_node("alice", "person", "Alice", "{}").await.unwrap();
        db.upsert_node("bob", "person", "Bob", "{}").await.unwrap();
        // Sequential valid_from: Alice at 100, Bob at 200
        db.add_edge_with_validity("ceo_of_acme", "alice", "member_of", 1.0, "{}", Some(100), None).await.unwrap();
        db.add_edge_with_validity("ceo_of_acme", "bob", "member_of", 1.0, "{}", Some(200), None).await.unwrap();

        let count = db.flag_contradiction_nodes().await.unwrap();
        assert_eq!(count, 0, "supersession must not flag ceo_of_acme as conflicted");

        let node = db.get_node("ceo_of_acme").await.unwrap().unwrap();
        assert!(!node.conflicted, "ceo_of_acme should not be conflicted after supersession");

        // Verify older edge (alice) has valid_until set to 200
        let alice_until: Option<i64> = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            conn.query_row(
                "SELECT valid_until FROM edges WHERE source = 'ceo_of_acme' AND target = 'alice' AND type = 'member_of'",
                [], |row| row.get(0),
            ).ok().flatten()
        });
        assert_eq!(alice_until, Some(200), "older member_of edge must be superseded with valid_until = 200");
    }

    // Regression test for the legacy-cleanup half of the 2026-09-26 CPU
    // runaway fix: nodes created before the flag_contradiction_nodes fix
    // (Task 1) are already corrupted with nested graphrag_summary: ids and
    // must be purged on startup, without touching a valid single-level
    // summary or its member_of edges.
    #[tokio::test(flavor = "multi_thread")]
    async fn purge_legacy_nested_graphrag_summaries_removes_only_nested() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();

        // A valid, single-level summary -- must survive. "summary" is a
        // drift-sensitive type (DRIFT_SENSITIVE_TYPES) so it must go through
        // upsert_node_with_validity with allow_drift=true, same as the real
        // internal caller (GraphRagManager::save_summary).
        db.upsert_node_with_validity(
            "graphrag_summary:cluster:hub_a", "summary", "a valid summary", "{}",
            super::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        ).await.unwrap();
        db.upsert_node("member_a", "memory", "a member", "{}").await.unwrap();
        db.add_edge("graphrag_summary:cluster:hub_a", "member_a", "member_of", 1.0, "{}").await.unwrap();

        // A legacy corrupted, doubly-nested summary -- must be purged.
        let nested_id = "graphrag_summary:cluster:graphrag_summary:cluster:hub_b";
        db.upsert_node_with_validity(
            nested_id, "summary", "a corrupted nested summary", "{}",
            super::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        ).await.unwrap();
        db.upsert_node("member_b", "memory", "a member", "{}").await.unwrap();
        db.add_edge(nested_id, "member_b", "member_of", 1.0, "{}").await.unwrap();

        // cluster_summaries rows: one for the corrupted (nested) cluster_id,
        // one for the valid cluster_id — only the corrupted one must go.
        {
            let conn = db.conn.lock().await;
            conn.execute(
                "INSERT INTO cluster_summaries (cluster_id, summary, members, created_at) VALUES ('cluster:graphrag_summary:cluster:hub_b', 'x', '[]', 0)",
                [],
            ).unwrap();
            conn.execute(
                "INSERT INTO cluster_summaries (cluster_id, summary, members, created_at) VALUES ('cluster:hub_a', 'x', '[]', 0)",
                [],
            ).unwrap();
        }

        let (nodes_deleted, edges_deleted, cluster_summaries_deleted) =
            db.purge_legacy_nested_graphrag_summaries().await.unwrap();

        assert_eq!(nodes_deleted, 1, "exactly the one nested node must be purged");
        assert!(edges_deleted >= 1, "the nested node's member_of edge must be purged too");
        assert_eq!(
            cluster_summaries_deleted, 1,
            "exactly the one corrupted cluster_summaries row must be purged"
        );

        assert!(
            db.get_node("graphrag_summary:cluster:hub_a").await.unwrap().is_some(),
            "the valid single-level summary must survive"
        );
        assert!(
            db.get_node(nested_id).await.unwrap().is_some(),
            "paso 1.1: el legacy corrupto queda archivado, no borrado"
        );
        {
            let conn = db.conn.lock().await;
            let estado: String = conn.query_row(
                "SELECT lifecycle_state FROM nodes WHERE id = ?1",
                rusqlite::params![nested_id], |r| r.get(0),
            ).unwrap();
            assert_eq!(estado, "archived");
        }
        {
            let conn = db.conn.lock().await;
            let remaining: i64 = conn.query_row(
                "SELECT COUNT(*) FROM cluster_summaries WHERE cluster_id = 'cluster:hub_a'",
                [],
                |r| r.get(0),
            ).unwrap();
            assert_eq!(remaining, 1, "the valid cluster_summaries row must survive");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn purge_legacy_nested_graphrag_summaries_is_idempotent() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node_with_validity(
            "graphrag_summary:cluster:graphrag_summary:cluster:hub_c", "summary", "corrupted", "{}",
            super::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        ).await.unwrap();

        let first = db.purge_legacy_nested_graphrag_summaries().await.unwrap();
        assert_eq!(first.0, 1);

        let second = db.purge_legacy_nested_graphrag_summaries().await.unwrap();
        assert_eq!(second, (0, 0, 0), "a second run with nothing left to purge must be a clean no-op");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn apply_node_decay_missing_node_is_not_found() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        let err = db.apply_node_decay("missing:node").await.unwrap_err();
        assert!(
            err.to_string().starts_with("Node not found:"),
            "missing node must be reported as not-found, got: {err}"
        );
        assert!(db.get_node("missing:node").await.unwrap().is_none());
    }

    /// T-DSH-79: si la comprobación de `protected` falla (columna rota), el
    /// borrado es fail-closed (no se borra) y deja warn.
    /// U-SINTESIS-HUERFANA: deleting a source node must unprotect the
    /// synthesis that cites it and strip the dead id from metadata.sources.
    #[tokio::test(flavor = "multi_thread")]
    async fn delete_node_unprotects_synthesis_citing_deleted_source() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("src:1", "note", "contenido fuente", "{}").await.unwrap();
        let meta = r#"{"type":"synthesis","sources":["src:1"],"verified_coherent":true}"#;
        db.upsert_node_with_validity(
            "syn:1",
            "synthesis",
            "Synthesized Knowledge (1 sources):\n- [src:1] contenido fuente\n",
            meta,
            super::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        )
        .await
        .unwrap();
        db.set_protected("syn:1", true).await.unwrap();

        assert!(db.delete_node("src:1").await.unwrap());

        let syn = db.get_node("syn:1").await.unwrap().expect("synthesis node survives");
        assert!(!syn.protected, "synthesis citing a deleted source must be unprotected");
        let m: serde_json::Value = serde_json::from_str(&syn.metadata).unwrap();
        assert_eq!(m["sources"].as_array().unwrap().len(), 0, "dead source must be stripped: {}", syn.metadata);
        assert_eq!(m["orphaned_sources"][0].as_str().unwrap(), "src:1");
        assert_eq!(m["verified_coherent"], serde_json::Value::Bool(false));
        // FTS must stay in sync after the metadata UPDATE
        let desync = tokio::task::block_in_place(|| {
            let conn = db.conn.blocking_lock();
            crate::memory::silva::fts::fts_desync_counts(&conn).unwrap()
        });
        assert_eq!(desync.orphan, 0, "fts orphan desync");
        assert_eq!(desync.missing, 0, "fts missing desync");
    }

    /// U-SINTESIS-HUERFANA: with two sources, deleting one keeps the alive id
    /// in sources but still unprotects (protected => ALL sources alive).
    #[tokio::test(flavor = "multi_thread")]
    async fn delete_node_keeps_alive_sources_and_unprotects_on_any_dead_source() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("src:a", "note", "fuente a", "{}").await.unwrap();
        db.upsert_node("src:b", "note", "fuente b", "{}").await.unwrap();
        let meta = r#"{"type":"synthesis","sources":["src:a","src:b"],"verified_coherent":true}"#;
        db.upsert_node_with_validity(
            "syn:2",
            "synthesis",
            "Synthesized Knowledge (2 sources)",
            meta,
            super::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        )
        .await
        .unwrap();
        db.set_protected("syn:2", true).await.unwrap();

        assert!(db.delete_node("src:a").await.unwrap());

        let syn = db.get_node("syn:2").await.unwrap().unwrap();
        assert!(!syn.protected);
        let m: serde_json::Value = serde_json::from_str(&syn.metadata).unwrap();
        let sources: Vec<&str> = m["sources"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(sources, vec!["src:b"], "alive source must remain: {}", syn.metadata);
        assert_eq!(m["orphaned_sources"][0].as_str().unwrap(), "src:a");
    }

    /// U-SINTESIS-HUERFANA: a protected source cannot be deleted, so the
    /// synthesis citing it must stay protected and untouched.
    #[tokio::test(flavor = "multi_thread")]
    async fn delete_node_protected_source_leaves_synthesis_protected() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("src:p", "note", "fuente protegida", "{}").await.unwrap();
        db.set_protected("src:p", true).await.unwrap();
        let meta = r#"{"type":"synthesis","sources":["src:p"],"verified_coherent":true}"#;
        db.upsert_node_with_validity(
            "syn:p",
            "synthesis",
            "Synthesized Knowledge (1 sources)",
            meta,
            super::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        )
        .await
        .unwrap();
        db.set_protected("syn:p", true).await.unwrap();

        assert!(!db.delete_node("src:p").await.unwrap(), "protected source must not be deleted");

        let syn = db.get_node("syn:p").await.unwrap().unwrap();
        assert!(syn.protected, "synthesis must stay protected while its source exists");
        let m: serde_json::Value = serde_json::from_str(&syn.metadata).unwrap();
        assert_eq!(m["sources"].as_array().unwrap().len(), 1);
        assert!(m.get("orphaned_sources").is_none(), "no orphaned_sources when nothing was deleted: {}", syn.metadata);
    }

    /// U-SINTESIS-HUERFANA: right-to-be-forgotten removes the agent node; the
    /// synthesis citing it must be unprotected and its sources cleaned.
    #[tokio::test(flavor = "multi_thread")]
    async fn forget_agent_unprotects_synthesis_citing_agent_node() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("agent_memory:dsh:abc123", "agent_memory", "memoria de dsh", r#"{"agent":"dsh"}"#)
            .await
            .unwrap();
        let meta = r#"{"type":"synthesis","sources":["agent_memory:dsh:abc123"],"verified_coherent":true}"#;
        db.upsert_node_with_validity(
            "syn:fa",
            "synthesis",
            "Synthesized Knowledge (1 sources)",
            meta,
            super::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        )
        .await
        .unwrap();
        db.set_protected("syn:fa", true).await.unwrap();

        let deleted = db.forget_agent("dsh").await.unwrap();
        assert_eq!(deleted, 1);

        let syn = db.get_node("syn:fa").await.unwrap().unwrap();
        assert!(!syn.protected, "synthesis citing the forgotten agent node must be unprotected");
        let m: serde_json::Value = serde_json::from_str(&syn.metadata).unwrap();
        assert_eq!(m["sources"].as_array().unwrap().len(), 0);
        assert_eq!(m["orphaned_sources"][0].as_str().unwrap(), "agent_memory:dsh:abc123");
    }

    /// U-SINTESIS-HUERFANA: the boot-time public sweep repairs pre-existing
    /// orphans (e.g. the live sync_semantic_cluster_memory node buffy found)
    /// and is idempotent.
    #[tokio::test(flavor = "multi_thread")]
    async fn sweep_orphan_syntheses_repairs_preexisting_orphan_and_is_idempotent() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        let meta = r#"{"type":"synthesis","sources":["ghost:1"],"verified_coherent":true}"#;
        db.upsert_node_with_validity(
            "syn:ghost",
            "synthesis",
            "Synthesized Knowledge (1 sources)",
            meta,
            super::NodeWriteOptions::new("agent_generated").drift_allowed(true),
        )
        .await
        .unwrap();
        db.set_protected("syn:ghost", true).await.unwrap();

        let n = db.sweep_orphan_syntheses().await.unwrap();
        assert_eq!(n, 1, "one orphan synthesis must be repaired");

        let syn = db.get_node("syn:ghost").await.unwrap().unwrap();
        assert!(!syn.protected);
        let m: serde_json::Value = serde_json::from_str(&syn.metadata).unwrap();
        assert_eq!(m["sources"].as_array().unwrap().len(), 0);
        assert_eq!(m["orphaned_sources"][0].as_str().unwrap(), "ghost:1");
        assert_eq!(m["verified_coherent"], serde_json::Value::Bool(false));

        assert_eq!(db.sweep_orphan_syntheses().await.unwrap(), 0, "second sweep must be a no-op");
    }

    #[test]
    fn delete_node_protected_check_failure_is_fail_closed_and_warns() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime multi-thread");
        let db = runtime
            .block_on(async { crate::memory::silva::SilvaDB::in_memory().await })
            .expect("silva in-memory");
        runtime
            .block_on(db.upsert_node("n1", "concept", "contenido", "{}"))
            .expect("upsert");
        runtime.block_on(async {
            let conn = db.conn_lock();
            let c = conn.lock().await;
            c.execute_batch("ALTER TABLE nodes RENAME COLUMN protected TO protected_old;")
                .expect("romper la columna protected");
        });

        let captured = crate::test_support::capture_warns(|| {
            let deleted = runtime
                .block_on(db.delete_node("n1"))
                .expect("delete_node no debe fallar con un error de lectura");
            assert!(!deleted, "fail-closed: un fallo de la comprobación no borra");
        });
        assert!(
            captured.contains("fail-closed"),
            "el fallo de la comprobación de protected debe avisar, got: {captured}"
        );
        let count: i64 = runtime.block_on(async {
            let conn = db.conn_lock();
            let c = conn.lock().await;
            c.query_row("SELECT COUNT(*) FROM nodes WHERE id = 'n1'", [], |r| r.get(0))
                .expect("contar nodos")
        });
        assert_eq!(count, 1, "el nodo debe seguir existiendo tras el fail-closed");
    }

    /// T-DSH-79: un id inexistente conserva el comportamiento actual (Ok(false),
    /// sin warn de fail-closed).
    #[test]
    fn delete_node_missing_id_stays_ok_without_failclosed_warn() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime multi-thread");
        let db = runtime
            .block_on(async { crate::memory::silva::SilvaDB::in_memory().await })
            .expect("silva in-memory");
        let captured = crate::test_support::capture_warns(|| {
            let deleted = runtime
                .block_on(db.delete_node("no-existe"))
                .expect("delete_node no debe fallar");
            assert!(!deleted);
        });
        assert!(
            !captured.contains("fail-closed"),
            "un id inexistente no debe disparar el warn de fail-closed: {captured}"
        );
    }

    /// T-DSH-79: metadata inválida en el upsert deja warn (no se pierde en silencio).
    #[test]
    fn upsert_node_invalid_metadata_warns() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime multi-thread");
        let db = runtime
            .block_on(async { crate::memory::silva::SilvaDB::in_memory().await })
            .expect("silva in-memory");
        let captured = crate::test_support::capture_warns(|| {
            runtime
                .block_on(db.upsert_node("n2", "concept", "contenido", "{not-json"))
                .expect("el upsert no debe fallar por metadata inválida");
        });
        assert!(
            captured.contains("metadata JSON inválida"),
            "la metadata ilegible debe avisar, got: {captured}"
        );
    }
    // ---- T-DSH-164: los UPDATE de metadata deben refrescar nodes_fts ----
    //
    // Nota: se consulta el INDICE FTS directamente (no `search_hybrid`), porque
    // `search_hybrid` cae a LIKE sobre `nodes` cuando el FTS no encuentra nada
    // y eso enmascararia un espejo FTS obsoleto.

    async fn fts_match_count(db: &crate::memory::silva::SilvaDB, query: &str) -> i64 {
        let conn_arc = db.conn_lock();
        let conn = conn_arc.lock().await;
        conn.query_row(
            "SELECT COUNT(*) FROM nodes_fts WHERE nodes_fts MATCH ?1",
            rusqlite::params![query],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn set_status_refreshes_fts_so_the_new_status_is_searchable() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("n1", "memory", "contenido inicial", "{}").await.unwrap();
        db.set_status("n1", "archived").await.unwrap();

        assert_eq!(
            fts_match_count(&db, "archived").await,
            1,
            "el status nuevo debe estar en nodes_fts (sin refresco, el indice conserva la metadata vieja)"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn make_private_refreshes_fts_so_the_private_marker_is_searchable() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        db.upsert_node("n2", "memory", "contenido inicial", "{}").await.unwrap();
        db.make_private("n2").await.unwrap();

        assert_eq!(
            fts_match_count(&db, "private").await,
            1,
            "el marcador private debe estar en nodes_fts (metadata refrescada)"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn supersede_agent_summaries_refreshes_fts_for_every_updated_node() {
        let db = crate::memory::silva::SilvaDB::in_memory().await.unwrap();
        let opts = || crate::memory::silva::NodeWriteOptions::new("agent_generated").drift_allowed(true);
        db.upsert_node_with_validity(
            "sum:old",
            "agent_summary",
            "resumen viejo",
            "{\"agent_id\":\"agent-x\"}",
            opts(),
        ).await.unwrap();
        db.upsert_node_with_validity(
            "sum:new",
            "agent_summary",
            "resumen nuevo",
            "{\"agent_id\":\"agent-x\"}",
            opts(),
        ).await.unwrap();

        let updated = db.supersede_agent_summaries("agent-x", "sum:new").await.unwrap();
        assert_eq!(updated, 1, "solo el resumen viejo debe quedar superseded");

        assert_eq!(
            fts_match_count(&db, "superseded").await,
            1,
            "superseded_by anadido a metadata debe estar en nodes_fts"
        );
    }
}
