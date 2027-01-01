//! 3b.1: índice por herramienta del enrutador semántico. Un vector por cada
//! herramienta declarada en los gremios Python; en la vía rápida de anclas un
//! gremio puntúa también por su mejor herramienta.
//! La puntuación híbrida del matcher NO lo usa: medido en el banco, empeoraba.

use std::collections::HashMap;
use std::path::Path;

use crate::router::catalog::GuildDescriptor;

/// Mismo suelo que las anclas (`match_by_anchors`).
const MIN_SIM: f32 = 0.35;

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDoc {
    pub guild: String,
    pub tool: String,
    pub doc: String,
}

#[derive(Debug, Clone)]
pub struct ToolVector {
    pub guild: String,
    pub tool: String,
    pub vector: Vec<f32>,
}

/// Texto que se embebe: nombre y primer párrafo de la descripción.
pub fn index_text(d: &ToolDoc) -> String {
    let parrafo: Vec<&str> = d
        .doc
        .lines()
        .map(str::trim)
        .skip_while(|l| l.is_empty())
        .take_while(|l| !l.is_empty())
        .collect();
    format!("{}: {}", d.tool.replace('_', " "), parrafo.join(" "))
}

/// Herramientas (`@...tool` + `def`) y sus docstrings de un fichero de gremio.
pub fn parse_guild_tools(guild: &str, source: &str) -> Vec<ToolDoc> {
    let mut out: Vec<ToolDoc> = Vec::new();
    let mut lines = source.lines().map(str::trim);
    let mut decorated = false;
    while let Some(line) = lines.next() {
        if line.starts_with('@') {
            decorated |= line.contains(".tool") || line.starts_with("@tool");
            continue;
        }
        let def = line
            .strip_prefix("async def ")
            .or_else(|| line.strip_prefix("def "));
        let Some(def) = def else {
            // Los argumentos de un decorador partido en varias líneas no lo cortan.
            if line.starts_with("class ") {
                decorated = false;
            }
            continue;
        };
        if !std::mem::take(&mut decorated) {
            continue;
        }
        let name = def.split('(').next().unwrap_or_default().trim().to_string();
        if name.is_empty() || name.starts_with('_') || out.iter().any(|t| t.tool == name) {
            continue;
        }
        // Fin de la firma (puede ocupar varias líneas).
        let mut firma = line;
        while !firma.ends_with(':') {
            match lines.next() {
                Some(l) => firma = l,
                None => break,
            }
        }
        let doc = lines
            .by_ref()
            .find(|l| !l.is_empty())
            .and_then(|first| {
                let body = first.strip_prefix("r\"\"\"").or_else(|| first.strip_prefix("\"\"\""))?;
                if let Some((one, _)) = body.split_once("\"\"\"") {
                    return Some(one.to_string());
                }
                let mut doc = body.to_string();
                for l in lines.by_ref() {
                    let (text, end) = match l.split_once("\"\"\"") {
                        Some((t, _)) => (t, true),
                        None => (l, false),
                    };
                    doc.push('\n');
                    doc.push_str(text);
                    if end {
                        break;
                    }
                }
                Some(doc)
            })
            .unwrap_or_default();
        out.push(ToolDoc { guild: guild.to_string(), tool: name, doc });
    }
    out
}

/// Documentos de herramientas de los gremios del catálogo, leídos de `root`.
pub fn tool_docs(root: &Path, catalog: &[GuildDescriptor]) -> Vec<ToolDoc> {
    catalog
        .iter()
        .filter_map(|g| {
            let path = root.join(format!("{}.py", g.module_path.replace('.', "/")));
            let source = std::fs::read_to_string(path).ok()?;
            Some(parse_guild_tools(&g.name, &source))
        })
        .flatten()
        .collect()
}

/// Funde la clasificación de las anclas con la de las herramientas: cada gremio
/// se queda con su mejor similitud. Devuelve los `top_k` mejores.
pub fn merge_rankings(
    anchors: Vec<(String, f32)>,
    tools: &HashMap<String, f32>,
    top_k: usize,
) -> Vec<(String, f32)> {
    let mut best: HashMap<String, f32> = anchors.into_iter().collect();
    for (guild, sim) in tools {
        if *sim < MIN_SIM {
            continue;
        }
        let s = best.entry(guild.clone()).or_insert(*sim);
        if *sim > *s {
            *s = *sim;
        }
    }
    let mut ranked: Vec<(String, f32)> = best.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(top_k);
    ranked
}

#[cfg(test)]
mod tests {
    use super::*;

    const PY: &str = r#"
def helper():
    """No es herramienta."""

@mcp.tool()
def git_log(
    path: str = ".",
) -> str:
    """Show the commit history.
    Use for: git log.

    Args: path
    """
    return ""

@mcp.tool(
    annotations={"readOnlyHint": True},
)
async def git_status() -> str:
    """Quick git status."""

@mcp.tool()
def _privada():
    """x"""
"#;

    #[test]
    fn parser_saca_solo_las_herramientas_con_su_docstring() {
        let t = parse_guild_tools("git", PY);
        let names: Vec<&str> = t.iter().map(|d| d.tool.as_str()).collect();
        assert_eq!(names, ["git_log", "git_status"]);
        assert_eq!(index_text(&t[0]), "git log: Show the commit history. Use for: git log.");
        assert_eq!(t[1].doc, "Quick git status.");
    }

    #[test]
    fn lee_las_herramientas_de_los_gremios_del_repo() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let docs = tool_docs(&root, &crate::router::catalog::builtin_catalog());
        assert!(docs.len() >= 120, "solo {} herramientas", docs.len());
        assert!(docs.iter().any(|d| d.guild == "git" && d.tool == "git_log" && !d.doc.is_empty()));
    }

    #[test]
    fn la_herramienta_sube_a_su_gremio_y_el_suelo_se_respeta() {
        let anchors = vec![("bash".to_string(), 0.60)];
        let tools = HashMap::from([("git".to_string(), 0.80), ("pdf".to_string(), 0.10)]);
        let r = merge_rankings(anchors, &tools, 5);
        assert_eq!(r, vec![("git".to_string(), 0.80), ("bash".to_string(), 0.60)]);
    }
}
