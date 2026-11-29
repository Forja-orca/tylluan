//! # Sovereign Constants
//!
//! Centralized repository of the "Laws" that power TylluanNexus o3.
//! Shared across kernel, common, and tests.

// The universal key for the Master Token Tunnel.
// Access to dangerous tools (bash, filesystem) requires this token.
// Security: MASTER_TOKEN removed from source code. 
// Use TYLLUAN_TOKEN environment variable for authenticated tool access.

/// Default directory for sovereign AI models (BGE-M3, Moondream).
pub const DEFAULT_MODEL_DIR: &str = "models";

// `BGE_M3_DIR` was removed: it had no users and pointed at a PyTorch checkpoint that fastembed
// does not read. The kernel loads the ONNX snapshot in the fastembed cache instead.

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Unicos sitios, fuera del CLI de benchmark, donde el camino historico de BGE esta admitido hoy.
    /// Clave = ruta relativa a `crates/` con barras normales. Motivo junto a cada una.
    const PERMITIDOS: &[(&str, &str)] = &[
        (
            "tylluan-kernel/src/router/embeddings.rs",
            "test de `resolve_model`: el formato legacy de ruta sigue teniéndose que resolver a BGEM3",
        ),
        (
            "tylluan-kernel/tests/foundation_audit.rs",
            "auditoria de layers: sondea si hay pesos legacy provisionados y se salta si no (no los carga)",
        ),
    ];

    /// Camina `crates/` buscando un literal en `.rs`, excluyendo el CLI de benchmark y los directorios
    /// de pesos/dependencias (los que empiezan por `.` incluyen `.fastembed_cache`, GBs de ficheros).
    fn caminar(dir: &Path, patron: &str, hits: &mut Vec<String>) {
        let entradas = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entrada in entradas.flatten() {
            let ruta = entrada.path();
            let nombre = entrada.file_name().to_string_lossy().to_string();
            if ruta.is_dir() {
                if nombre.starts_with('.')
                    || nombre == "target"
                    || nombre == "node_modules"
                    || nombre == "models"
                    || nombre == "tylluan-evals"
                {
                    continue;
                }
                caminar(&ruta, patron, hits);
            } else if ruta.extension().and_then(|s| s.to_str()) == Some("rs") {
                if let Ok(texto) = std::fs::read_to_string(&ruta) {
                    if texto.contains(patron) {
                        hits.push(ruta.display().to_string().replace('\\', "/"));
                    }
                }
            }
        }
    }

    /// D5034-BGE: el camino historico de BGE (checkpoint de PyTorch que fastembed no lee) no puede
    /// volver a una ruta compartida del workspace. El patron se CONSTRUYE, no se escribe, para que
    /// este propio fichero no se auto-detekte.
    #[test]
    fn el_camino_huerfano_de_bge_no_vuelve_a_una_ruta_compartida() {
        let patron = ["models", "bge-m3"].join("/");
        let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("el test asume <repo>/crates/<crate>")
            .to_path_buf();
        assert_eq!(
            crates.file_name().unwrap_or_default(),
            "crates",
            "el test asume la estructura <repo>/crates/<crate>"
        );

        let mut hits = Vec::new();
        caminar(&crates, &patron, &mut hits);

        let fuera: Vec<String> = hits
            .iter()
            .filter(|ruta| {
                !PERMITIDOS
                    .iter()
                    .any(|(permitida, _)| ruta.ends_with(permitida))
            })
            .cloned()
            .collect();
        assert!(
            fuera.is_empty(),
            "el camino huerfano `{patron}` ha vuelto a codigo compartido sin justificar: {fuera:?}\n// permitidos hoy: {:?}",
            PERMITIDOS
                .iter()
                .map(|(ruta, _)| *ruta)
                .collect::<Vec<_>>()
        );
    }
}
