//! The `tylluan_sandbox` tool: who may ask for what.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject};

use super::runner::ProcessRunner;
use super::service::{Request, SandboxService};
use super::{DEFAULT_IMAGE, DEFAULT_TIMEOUT_SECS, MAX_TIMEOUT_SECS, SandboxError, workspace};
use crate::registry::proxy::error_result;
use crate::transport::http::auth::Principal;

/// What this caller is allowed to ask. Own agents keep everything; only a
/// restricted one (guest, reader, custom low role, minor mode) is limited.
#[derive(Debug, Clone)]
pub struct Caller {
    pub owner: String,
    pub restricted: bool,
    /// The only tree a restricted caller may hand in.
    pub root: Option<PathBuf>,
}

impl Caller {
    fn jail(&self) -> Result<Option<&std::path::Path>, SandboxError> {
        match (self.restricted, self.root.as_deref()) {
            (false, _) => Ok(None),
            (true, Some(root)) => Ok(Some(root)),
            (true, None) => Err(SandboxError::Denied(
                "a restricted caller cannot pass a folder without TYLLUAN_ROOT".into(),
            )),
        }
    }
}

fn text<'a>(args: &'a JsonObject, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

pub async fn dispatch(
    service: &Arc<SandboxService>,
    caller: Caller,
    args: &JsonObject,
) -> Result<serde_json::Value, SandboxError> {
    let action = text(args, "action").unwrap_or("run");
    let id =
        || text(args, "id").ok_or_else(|| SandboxError::Denied(format!("'{action}' needs 'id'")));
    match action {
        "run" => {
            let command = text(args, "command")
                .ok_or_else(|| SandboxError::Denied("'run' needs 'command'".into()))?;
            let network = args
                .get("network")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let image = text(args, "image").map(str::to_string);
            if caller.restricted && (network || image.is_some()) {
                return Err(SandboxError::Denied(
                    "network and custom images are not open to a restricted caller".into(),
                ));
            }
            let source = match text(args, "folder") {
                Some(folder) => Some(workspace::resolve_source(
                    folder,
                    service.data_dir(),
                    caller.jail()?,
                )?),
                None => None,
            };
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(DEFAULT_TIMEOUT_SECS)
                .clamp(1, MAX_TIMEOUT_SECS);
            tracing::info!(owner = %caller.owner, network, folder = source.is_some(), "tylluan_sandbox run");
            let report = service
                .execute(Request {
                    command: command.to_string(),
                    source,
                    network,
                    image,
                    timeout_secs,
                    owner: caller.owner,
                })
                .await?;
            serde_json::to_value(report).map_err(|e| SandboxError::Failed(e.to_string()))
        }
        "apply" => {
            if caller.restricted {
                return Err(SandboxError::Denied(
                    "a restricted caller cannot write to the host; the operator applies".into(),
                ));
            }
            let id = id()?;
            tracing::info!(owner = %caller.owner, id, "tylluan_sandbox apply");
            let applied = service.apply(id, &caller.owner)?;
            Ok(serde_json::json!({ "applied": applied }))
        }
        "discard" => {
            service.discard(id()?, &caller.owner)?;
            Ok(serde_json::json!({ "discarded": true }))
        }
        other => Err(SandboxError::Denied(format!("unknown action '{other}'"))),
    }
}

fn shared() -> &'static Arc<SandboxService> {
    static SERVICE: OnceLock<Arc<SandboxService>> = OnceLock::new();
    SERVICE.get_or_init(|| {
        let image = std::env::var("TYLLUAN_SANDBOX_IMAGE")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_IMAGE.to_string());
        Arc::new(SandboxService::new(
            Arc::new(ProcessRunner { program: None }),
            std::env::temp_dir().join(base_name()),
            crate::config::data_dir(),
            image,
            true,
        ))
    })
}

/// One base per user where the temp directory is shared.
fn base_name() -> String {
    match std::env::var("USER") {
        Ok(user) if cfg!(unix) && !user.contains(['/', '\\']) => format!("tylluan-sandbox-{user}"),
        _ => "tylluan-sandbox".to_string(),
    }
}

pub async fn handle(arguments: Option<JsonObject>) -> Result<CallToolResult, McpError> {
    let principal = Principal::capture();
    let acl = crate::transport::http::auth::principal::load_acl().await;
    let caller = Caller {
        owner: principal.origin_id(),
        restricted: principal
            .rutas_guild_restringidas(&acl, crate::security::minor_mode::enabled()),
        root: std::env::var_os("TYLLUAN_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    };
    let args = arguments.unwrap_or_default();
    Ok(match dispatch(shared(), caller, &args).await {
        Ok(value) => {
            let failed = value.get("timed_out").and_then(|v| v.as_bool()) == Some(true)
                || value
                    .get("exit_code")
                    .is_some_and(|c| c.as_i64() != Some(0));
            let body = vec![ContentBlock::text(
                serde_json::to_string_pretty(&value).unwrap_or_default(),
            )];
            if failed {
                CallToolResult::error(body)
            } else {
                CallToolResult::success(body)
            }
        }
        Err(e) => error_result(&e.to_string()),
    })
}
