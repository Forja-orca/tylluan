use super::{Phase, PhaseContext, PhaseReport};
use crate::memory::agent_memory::harvest_failures_from_audit;

pub struct OuroborosPhase;

#[async_trait::async_trait]
impl Phase for OuroborosPhase {
    fn name(&self) -> &'static str {
        "Ouroboros"
    }

    async fn run(&self, ctx: &PhaseContext) -> PhaseReport {
        // U32: la cadena `guild_audit_log` se escribe en `guild_audit.db` desde
        // f7fc19ab (T-DSH-169). Leer `ctx.data_dir/audit.db` dejó de ver filas el
        // 1-nov: el Ouroboros llevó un mes sin aprender y el test seguía verde porque
        // él mismo creaba la tabla en `audit.db`. Se usa el MISMO resolutor que el
        // escritor (`log_audit_entry`), así el lector no puede volver a desincronizarse
        // ni con los seams `TYLLUAN_AUDIT_DB` / `TYLLUAN_GUILD_AUDIT_DB` de por medio.
        let audit_path =
            crate::transport::server::handler_do::audit::guild_audit_db_path();
        let audit_str = audit_path.to_string_lossy();
        let engine = ctx.matcher.engine();
        let harvested = harvest_failures_from_audit(
            &ctx.silva, &audit_str, 86_400, 3, engine.as_deref(),
        ).await;
        let detail = if harvested > 0 {
            format!("{harvested} repeated-failure pattern(s) promoted")
        } else {
            "no failure patterns found".to_string()
        };
        PhaseReport { name: self.name(), duration_ms: 0, ok: true, detail }
    }
}
