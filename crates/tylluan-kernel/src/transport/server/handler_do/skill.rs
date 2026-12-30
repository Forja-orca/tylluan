use crate::registry::proxy::error_result;
use crate::transport::server::TylluanServer;
use rmcp::{ErrorData as McpError, model::*};

/// M31-P5: @skill: prefix — project-scoped reusable skill context in SilvaDB.
/// Bypasses the semantic router entirely.
///
/// Syntax:
///   @skill:save:<name>: <content>   — save a skill with the given name
///   @skill:get:<name>               — retrieve a skill by name
///   @skill:list                     — list all skill names for this project
///   @skill:delete:<name>            — delete a skill by name
pub(crate) async fn handle_skill_prefix(
    server: &TylluanServer,
    intent: &str,
    _agent_id: &Option<String>,
) -> Option<Result<CallToolResult, McpError>> {
    let trimmed = intent.trim();
    if !trimmed.starts_with("@skill") {
        return None;
    }

    let workspace_root = std::env::current_dir().unwrap_or_default();
    let workspace_hash: u64 = workspace_root.to_string_lossy().as_bytes()
        .iter()
        .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(*b as u64));

    let after_prefix = trimmed.strip_prefix("@skill").unwrap_or("").trim();

    // A-04: una skill se lee luego como instrucción del proyecto.
    // Guardar/borrar es clase operador (igual que REST skills);
    // listar/leer exige reader+.
    {
        use crate::transport::http::auth::decide::{
            decide_with_minor, CanonicalRequest, Decision, DenyReason, MinorGate, Surface,
        };
        use crate::transport::http::auth::principal::load_acl;
        let principal = crate::transport::http::auth::Principal::capture();
        let is_mutation = after_prefix.starts_with(":save:")
            || after_prefix.starts_with("save:")
            || after_prefix.starts_with(":delete:")
            || after_prefix.starts_with("delete:");
        let acl = load_acl().await;
        let decision = decide_with_minor(
            &CanonicalRequest::new(principal, Surface::do_prefix("skill", is_mutation), None),
            &acl,
            MinorGate {
                enabled: crate::security::minor_mode::enabled(),
                ..MinorGate::default()
            },
        );
        if let Decision::Deny(DenyReason::InsufficientClass { min }) = decision {
            return Some(Ok(error_result(&format!(
                "ACCESS_DENIED: @skill {} requires {} class",
                if is_mutation { "save/delete" } else { "list/get" },
                min.label()
            ))));
        } else if !decision.allowed() {
            return Some(Ok(error_result("ACCESS_DENIED: @skill denied by default")));
        }
    }

    // @skill:list (also bare @skill)
    if after_prefix.is_empty() || after_prefix == ":list" || after_prefix == "list" {
        let results = server.silva.get_nodes_by_types(&["project_skill"], 100).await.unwrap_or_default();
        let escaped_root = workspace_root.to_string_lossy().replace('\\', "\\\\");
        let project_skills: Vec<String> = results.iter()
            .filter(|n| {
                n.metadata.contains(&format!("\"project_root\":\"{escaped_root}\""))
            })
            .filter_map(|n| {
                let name = n.id.rsplit(':').next()?;
                Some(format!("  - {name}"))
            })
            .collect();
        if project_skills.is_empty() {
            return Some(Ok(CallToolResult::success(vec![ContentBlock::text("No skills saved for this project. Use @skill:save:<name>: <content> to create one.")])));
        }
        return Some(Ok(CallToolResult::success(vec![ContentBlock::text(format!("Project skills:\n{}", project_skills.join("\n")))])));
    }

    // @skill:delete:<name>
    if after_prefix.starts_with(":delete:") || after_prefix.starts_with("delete:") {
        let name = after_prefix.split_once(':')
            .and_then(|(_, rest)| if rest.starts_with("delete:") { rest.strip_prefix("delete:") } else { None })
            .or_else(|| after_prefix.strip_prefix(":delete:"))
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            return Some(Ok(error_result("@skill:delete:<name> requires a non-empty skill name.")));
        }
        let skill_id = format!("skill:project:{workspace_hash:x}:{name}");
        // Paso 1 media (revision TL 2a08c13): una skill protegida no se
        // borra por esta via. Antes de 1.1 lo garantizaba delete_node;
        // forget_memory borra aunque este protegida, asi que la negativa
        // se mantiene aqui, sin dejar lapida.
        match server.silva.get_node(&skill_id).await {
            Ok(Some(node)) if node.protected => {
                return Some(Ok(error_result(&format!(
                    "Skill '{name}' is protected and was not deleted."
                ))));
            }
            Ok(_) => {}
            Err(e) => return Some(Ok(error_result(&format!("delete failed: {e}")))),
        }
        // Paso 1.1: borrar lo pide una persona y deja lápida; delete_node
        // a secas no dejaba tumba y el skill podía resucitar.
        match server.silva.forget_memory(&skill_id, "skill delete").await {
            Ok(true) => return Some(Ok(CallToolResult::success(vec![ContentBlock::text(format!("Skill '{name}' deleted."))]))),
            Ok(false) => return Some(Ok(error_result(&format!(
                "Skill '{name}' not found."
            )))),
            Err(e) => return Some(Ok(error_result(&format!("delete failed: {e}")))),
        }
    }

    // @skill:get:<name>
    if after_prefix.starts_with(":get:") || after_prefix.starts_with("get:") {
        let name = after_prefix.split_once(':')
            .and_then(|(_, rest)| if rest.starts_with("get:") { rest.strip_prefix("get:") } else { None })
            .or_else(|| after_prefix.strip_prefix(":get:"))
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            return Some(Ok(error_result("@skill:get:<name> requires a non-empty skill name.")));
        }
        let skill_id = format!("skill:project:{workspace_hash:x}:{name}");
        // Paso 1 media TL 28-dic 18:11 (2): la lista oculta las
        // archivadas (get_nodes_by_types filtra lifecycle) pero get
        // las devolvia como activas. Coherencia: archivada no se
        // devuelve; guardar de nuevo (clase operador) la revive.
        match server.silva.archived_lifecycle_ids_among(std::slice::from_ref(&skill_id)).await {
            Ok(archivadas) if archivadas.contains(&skill_id) => {
                return Some(Ok(error_result(&format!(
                    "Skill '{name}' is archived and not active. Save it again to revive it."
                ))));
            }
            Ok(_) => {}
            Err(e) => return Some(Ok(error_result(&format!("read failed: {e}")))),
        }
        match server.silva.get_node(&skill_id).await {
            Ok(Some(node)) => return Some(Ok(CallToolResult::success(vec![ContentBlock::text(format!(
                    "Skill '{name}':\n{}",
                    node.content
                ))]))),
            Ok(None) => return Some(Ok(error_result(&format!(
                "Skill '{name}' not found in this project."
            )))),
            Err(e) => return Some(Ok(error_result(&format!("read failed: {e}")))),
        }
    }

    // @skill:save:<name>: <content>
    if after_prefix.starts_with(":save:") || after_prefix.starts_with("save:") {
        let remainder = after_prefix.split_once(':')
            .and_then(|(_, rest)| if rest.starts_with("save:") { rest.strip_prefix("save:") } else { None })
            .or_else(|| after_prefix.strip_prefix(":save:"))
            .unwrap_or("")
            .trim();
        let (name, content) = match remainder.split_once(':') {
            Some((n, c)) => (n.trim(), c.trim()),
            None => return Some(Ok(error_result(
                "@skill:save:<name>: <content> requires a name and content separated by ':'."
            ))),
        };
        if name.is_empty() || content.is_empty() {
            return Some(Ok(error_result(
                "@skill:save:<name>: <content> requires a non-empty name and content."
            )));
        }
        let skill_id = format!("skill:project:{workspace_hash:x}:{name}");
        let mut meta_value = serde_json::json!({
            "project_root": workspace_root.to_string_lossy(),
            "name": name,
        });
        // D-32 (V6): `@skill:save` escribe texto arbitrario como `project_skill`
        // sin capa 1 ni juez; el skill luego se lee como instrucciones del
        // proyecto, que es justo lo que un veneno quiere ser.
        crate::security::trust::mark_if_layer1_flagged(
            &mut meta_value,
            content,
            "tylluan_do:@skill:save",
        );
        let meta = meta_value.to_string();

        // Paso 1 alta 1 + mejoras medias TL 28-dic: borrar dejo lapida
        // (1.1) y guardar con el mismo nombre chocaba con ella. Guardar
        // ya paso la puerta de clase operador de arriba: ese guardar
        // explicito revive ESTA skill (solo la marca de su id; las de
        // sus versiones quedan) en la MISMA transaccion que el guardar:
        // si el guardar falla, la marca no se pierde.
        match server.silva.upsert_node_with_validity(
            &skill_id,
            "project_skill",
            content,
            &meta,
            crate::memory::silva::NodeWriteOptions::new("unverified").operator_revive(true),
        ).await {
            Ok(()) => {
                crate::security::write_gate::spawn_write_gate_judge(
                    server.silva.clone(),
                    skill_id.clone(),
                    content.to_string(),
                );
                return Some(Ok(CallToolResult::success(vec![ContentBlock::text(format!("Skill '{name}' saved."))])));
            }
            Err(e) => return Some(Ok(error_result(&format!("save failed: {e}")))),
        }
    }

    // Fallback: unknown @skill subcommand
    Some(Ok(error_result(&format!(
        "Unknown @skill command: '{after_prefix}'. Available: :save:<name>: <content>, :get:<name>, :list, :delete:<name>"
    ))))
}