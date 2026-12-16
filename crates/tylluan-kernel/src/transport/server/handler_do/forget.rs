use crate::registry::proxy::error_result;
use crate::transport::server::TylluanServer;
use rmcp::{ErrorData as McpError, model::*};

/// Sovereign shortcut: "forget: {node_id}" / "delete node: {node_id}" — deletes a
/// node directly without routing to a guild. Returns `None` if `intent` doesn't match.
pub(crate) async fn handle_forget_shortcut(
    server: &TylluanServer,
    intent: &str,
) -> Option<Result<CallToolResult, McpError>> {
    let intent_lower = intent.trim().to_lowercase();
    if !(intent_lower.starts_with("forget:") || intent_lower.starts_with("delete node:")) {
        return None;
    }
    let node_id = intent.split_once(':').map(|x| x.1).unwrap_or("").trim().to_string();
    if node_id.is_empty() {
        return Some(Ok(error_result("forget: requires a node_id. Usage: forget: {node_id}")));
    }
    // A-04 + oleada 1.1: clase del prefijo en decide(); olvidar es
    // además del operador o del propietario del nodo (segunda cerradura).
    {
        use crate::transport::http::auth::decide::{decide, CanonicalRequest, Surface};
        use crate::transport::http::auth::principal::load_acl;
        let principal = crate::transport::http::auth::Principal::capture();
        let acl = load_acl().await;
        if !decide(
            &CanonicalRequest::new(principal, Surface::do_prefix("forget", true), None),
            &acl,
        )
        .allowed()
        {
            return Some(Ok(error_result(
                "ACCESS_DENIED: forget requires the operator or the node's owner (writer+)",
            )));
        }
    }
    {
        use crate::transport::http::auth::principal::{load_acl, node_mutation_allowed};
        let principal = crate::transport::http::auth::Principal::capture();
        let node = server.silva.get_node(&node_id).await.ok().flatten();
        let scope = server.silva.node_owner_scope(&node_id).await;
        let acl = load_acl().await;
        let allowed = node.as_ref().is_some_and(|n| {
            node_mutation_allowed(&principal, &n.metadata, scope.as_deref(), &acl)
        });
        if !allowed {
            return Some(Ok(error_result(
                "ACCESS_DENIED: forget requires the operator or the node's owner (writer+)",
            )));
        }
    }
    Some(match server.silva.delete_node(&node_id).await {
        Ok(true) => Ok(CallToolResult::success(vec![ContentBlock::text(format!("Forgotten: node '{node_id}' deleted."))])),
        Ok(false) => Ok(error_result(&format!(
            "Cannot forget '{node_id}': node not found or is protected."
        ))),
        Err(e) => Ok(error_result(&format!("forget failed: {e}"))),
    })
}