//! U02a: confinamiento de rutas para la ingesta invocable por MCP.
//!
//! `tylluan_ingest` con `ingest_type = "file"` trataba `source` como una ruta de disco
//! arbitraria y la leia entera (`handler_ingest.rs:47-55` en `8e4cbdb4`): cualquier
//! agente que sepa el nombre de la herramienta podia leer `~/.tylluan-token`, claves o
//! el disco completo. Este modulo pone la unica puerta que se acepta a partir de ahora:
//! la ruta tiene que existir, canonicalizar y quedar debajo de una de las raices
//! permitidas.
//!
//! Como canoniciza, un enlace simbolico que apunta fuera de la raiz cae fuera y se
//! rechaza; un enlace que apunta dentro se acepta deliberadamente (es el mismo criterio
//! que `is_static_path_contained`, `transport/http/mod.rs:1355-1360`, aplicado a otra
//! superficie). Nunca se sigue una ruta que no existe: `canonicalize()` falla cerrado.

use std::path::{Path, PathBuf};

/// Motivo por el que una ruta de ingesta se rechaza.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfineReject {
    /// `source` venia vacio.
    Empty,
    /// La ruta no existe, o `canonicalize()` fallo (incluye permisos).
    Unavailable,
    /// Existe pero queda fuera de todas las raices permitidas.
    OutsideRoots,
}

impl ConfineReject {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Empty => "empty path",
            Self::Unavailable => "path does not exist or cannot be resolved",
            Self::OutsideRoots => "path resolves outside the allowed ingest roots",
        }
    }
}

/// Raices de las que `tylluan_ingest` puede leer un fichero:
/// `<DATA_DIR>/ingest` siempre, mas las que declare `[security] ingest_allowed_roots`.
/// Se canonicalizan al comprobar, no aqui: una raiz puede no existir todavia.
pub fn ingest_roots(extra: &[String]) -> Vec<PathBuf> {
    let mut roots = vec![crate::config::data_dir().join("ingest")];
    roots.extend(extra.iter().map(PathBuf::from));
    roots
}

/// Comprueba `candidate` contra `roots` y devuelve la ruta canonica si pasa.
///
/// Falla cerrado en los tres casos: vacio, no resoluble, y fuera de las raices.
pub fn confine_existing(candidate: &str, roots: &[PathBuf]) -> Result<PathBuf, ConfineReject> {
    if candidate.trim().is_empty() {
        return Err(ConfineReject::Empty);
    }
    let canon = match Path::new(candidate).canonicalize() {
        Ok(c) => c,
        Err(_) => return Err(ConfineReject::Unavailable),
    };
    for root in roots {
        let Ok(canon_root) = root.canonicalize() else {
            continue;
        };
        if canon.starts_with(&canon_root) {
            return Ok(canon);
        }
    }
    Err(ConfineReject::OutsideRoots)
}
