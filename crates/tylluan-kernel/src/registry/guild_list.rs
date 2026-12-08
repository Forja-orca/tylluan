//! Canonical list of "lazy" (on-demand) guild registrations.
//!
//! # Why this exists
//!
//! `main.rs` used to hold this as a private `let lazy_guilds = vec![...]`
//! inline inside `main()`. `router::catalog::builtin_catalog()` is the
//! source of truth for "guilds tylluan_do is *allowed* to route to"
//! (enforced by `test_every_guild_file_is_in_catalog`), but nothing ever
//! checked that a catalog entry was also reachable at runtime — i.e. that
//! it was actually registered by main.rs, either here or via
//! `tylluan.toml`'s `[guilds.core] always_on` list.
//!
//! That gap shipped the same bug twice: a guild had a `.py` file, a
//! `GuildDescriptor` in catalog.rs, and passed every existing test — but
//! `tylluan_do` answered "Unknown guild: X" in production because nobody
//! added it to the `lazy_guilds` vec in main.rs (docker; then separately
//! night_reasoner/llama_backend).
//!
//! Pulling the list out into this public constant lets
//! `router::catalog::tests::test_lazy_or_always_on_guilds_are_registered`
//! assert, at compile/test time, that every catalog guild (minus the ones
//! explicitly excused — see that test) is present either here or in
//! tylluan.toml's `always_on` list. main.rs imports this constant
//! unchanged — registration behavior is not modified by this refactor.
///
/// Each entry is `(guild_name, python_module_path, is_cpu_bound)`.
pub const LAZY_GUILDS: &[(&str, &str, bool)] = &[
    ("database", "guilds.builders.plugins.database", false),
    ("browser", "guilds.core.browser", false),
    ("pdf", "guilds.scholars.plugins.pdf", false),
    ("code_analysis", "guilds.builders.plugins.code_analysis", false),
    ("data_tools", "guilds.scholars.plugins.data_tools", false),
    ("formatter", "guilds.builders.plugins.formatter", false),
    ("vision", "guilds.core.vision", false),
    ("ingest", "guilds.scholars.plugins.ingest", false),
    ("deep_analysis", "guilds.scholars.plugins.deep_analysis", false),
    ("mcp_bridge", "guilds.core.mcp_bridge", false),
    ("code_reviewer", "guilds.core.code_reviewer", false),
    ("deep_web_research", "guilds.core.deep_web_research", false),
    ("coloquio_digest", "guilds.core.coloquio_digest", false),
    ("coordinator", "guilds.core.coordinator", false),
    ("night_reasoner", "guilds.core.night_reasoner", false),
    ("llama_backend", "guilds.core.llama_backend", false),
    ("seed_tools", "guilds.core.seed_tools", false),
    ("git", "guilds.builders.plugins.git", false),
    ("docker", "guilds.builders.plugins.docker", false),
    ("scheduler", "guilds.core.scheduler", true),
    ("n8n_bridge", "guilds.core.n8n_bridge", false),
    // U16 (2026-12-01): los 20 guilds del catalogo que nunca se registraban en
    // runtime (medido en U62: solo 24 de 44 eran alcanzables en instalacion limpia,
    // tylluan_do respondia Unknown guild) pasan a registro lazy on-demand.
    ("ast_surgeon", "guilds.scholars.plugins.ast_surgeon", false),
    ("audio_tools", "guilds.builders.plugins.audio_tools", false),
    ("audit", "guilds.wardens.plugins.audit", false),
    ("biome_warden", "guilds.wardens.plugins.biome_warden", false),
    ("clipboard_tools", "guilds.builders.plugins.clipboard_tools", false),
    ("code", "guilds.builders.plugins.code", false),
    ("code_graph", "guilds.core.code_graph", false),
    ("coloquio", "guilds.core.coloquio", false),
    ("comfy_ui", "guilds.core.comfy_ui", false),
    ("cron_scheduler", "guilds.watchers.plugins.cron_scheduler", false),
    ("ffmpeg_tools", "guilds.builders.plugins.ffmpeg_tools", false),
    ("knowledge", "guilds.scholars.plugins.knowledge", false),
    ("local_llm_proxy", "guilds.builders.plugins.local_llm_proxy", false),
    ("monitor", "guilds.watchers.plugins.monitor", false),
    ("scrapling", "guilds.core.scrapling_web", false),
    ("screenshot_tools", "guilds.builders.plugins.screenshot_tools", false),
    ("search", "guilds.scholars.plugins.search", false),
    ("sequential_thinking", "guilds.scholars.plugins.sequential_thinking", false),
    ("system_metrics", "guilds.watchers.plugins.system_metrics", false),
    ("websearch", "guilds.core.websearch", false),
    ("repo_import", "guilds.core.repo_import", false),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lazy_guilds_have_no_duplicate_names() {
        let mut names: Vec<&str> = LAZY_GUILDS.iter().map(|(name, _, _)| *name).collect();
        let before = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), before, "LAZY_GUILDS contains a duplicate guild name");
    }

    /// H-HER-??? (2026-11-21): el registro lazy nombraba el **modulo** de cada guild, y nada
    /// comprobaba que ese modulo exista. Habia **7 de 21** apuntando a `guilds.core.*` cuando
    /// los ficheros viven en `guilds/{builders,scholars}/plugins/` -- entre ellos `pdf`, que por
    /// eso era inalcanzable por `tylluan_do` aunque el fichero existia desde v0.1.0.
    /// `test_lazy_or_always_on_guilds_are_registered` compara NOMBRES, no rutas: por eso pasaba.
    #[test]
    fn test_lazy_guild_modules_exist() {
        let raiz = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let mut faltan = Vec::new();
        for (nombre, modulo, _) in LAZY_GUILDS {
            let ruta = raiz.join(modulo.replace('.', "/") + ".py");
            if !ruta.is_file() {
                faltan.push(format!("{nombre} -> {modulo}"));
            }
        }
        assert!(
            faltan.is_empty(),
            "LAZY_GUILDS nombra modulos que no existen: {faltan:?}"
        );
    }

    /// U16 (2026-12-01): anti-drift contra la CONFIG POR DEFECTO real.
    ///
    /// `catalog::tests::test_lazy_or_always_on_guilds_are_registered` compara el
    /// catalogo contra un espejo a mano de always_on (ALWAYS_ON_GUILDS) que declara
    /// 13 guilds que el default real NO tiene (default_always_on = bash/memory/filesystem),
    /// asi que pasaba mientras en instalacion limpia esos guilds eran "Unknown guild"
    /// (medido en U62: 24 registrados de 44 en catalogo). Este test usa default_always_on()
    /// y el tylluan.toml/example real: si falla, tylluan_do dira "Unknown guild" en limpio.
    #[test]
    fn test_every_catalog_guild_reachable_with_default_config() {
        use crate::router::catalog::builtin_catalog;
        use std::collections::HashSet;

        let lazy: HashSet<&str> = LAZY_GUILDS.iter().map(|(n, _, _)| *n).collect();
        let always: HashSet<String> = crate::config::default_always_on().into_iter().collect();

        // Tercera via de registro: [guilds.v2] del toml real (o del example si no hay toml).
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let real = repo_root.join("tylluan.toml");
        let toml_path = if real.exists() { real } else { repo_root.join("tylluan.example.toml") };
        let toml_content = std::fs::read_to_string(&toml_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", toml_path.display()));
        let config: crate::config::TylluanConfig = toml::from_str(&toml_content)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", toml_path.display()));
        let v2: HashSet<String> = config
            .guilds
            .v2
            .as_ref()
            .map(|v2| {
                v2.gremios
                    .iter()
                    .flat_map(|g| g.plugins.iter())
                    .map(|p| p.trim_end_matches(".py").to_string())
                    .collect()
            })
            .unwrap_or_default();

        let catalog = builtin_catalog();
        // Sin esto, un catalogo vacio (fallback sin carpeta guilds/) haria pasar el test sin comprobar nada.
        assert!(catalog.len() >= 40, "catalogo con {} guilds: el guard anti-drift no comprobaria nada", catalog.len());
        let mut unreachable: Vec<String> = Vec::new();
        for g in catalog {
            let name = g.name.as_str();
            if g.module_path.starts_with("external:") {
                continue; // external MCP guilds se registran via config.external_mcp
            }
            if name == "sandbox" {
                continue; // experimental, en NOT_GUILDS
            }
            if lazy.contains(name) || always.contains(name) || v2.contains(name) {
                continue;
            }
            unreachable.push(name.to_string());
        }
        unreachable.sort();
        assert!(
            unreachable.is_empty(),
            "Guilds del catalogo inalcanzables con la config por defecto (tylluan_do dira \"Unknown guild\" en instalacion limpia): {unreachable:?}. Fix: registrar cada uno en LAZY_GUILDS (on-demand) o en el always_on por defecto."
        );
    }
}
