//! U02a: la puerta de fichero de tylluan_ingest solo lee bajo raices permitidas.
//!
//! El defecto, medido en `8e4cbdb4`: en
//! `crates/tylluan-kernel/src/transport/server/handler_ingest.rs:47-55` el handler hacia
//! `path.exists()` y `tokio::fs::read_to_string(&source)` sobre la ruta que trajera el
//! llamante. Un cliente que supiera el nombre de la herramienta (no se anuncia en
//! `tools/list`, pero si se despacha: `transport/server/handlers.rs:10-13`) podia leer
//! `.tylluan-token`, claves o el disco entero.
//!
//! Ejecucion (no toca el tylluan.toml del repo ni arranca ningun kernel):
//!
//! ```text
//! CARGO_TARGET_DIR=<target> cargo test -p tylluan-kernel --test ingest_path_confinement
//! ```
//!
//! Mutacion esperada, para que aprobar no sea solo ver verde:
//! 1. en `confine_existing`, devolver `Ok(canon)` sin comprobar las raices: Fallan
//!    `dot_dot_escape_is_rejected`, `absolute_path_outside_root_is_rejected` y
//!    `symlink_pointing_outside_the_root_is_rejected`.
//! 2. invertir la comprobacion (`!canon.starts_with(...)`): Falla
//!    `file_under_root_is_accepted_and_resolves_canonical`.
//!
//! El caso de enlace simbolico va con `#[cfg(unix)]`: crear enlaces en Windows pide
//! privilegios o modo desarrollador, y un test que se salta en silencio no demuestra nada.
//! La prueba real del symlink es la corrida en el portatil (Linux).

use std::path::PathBuf;
use tylluan_kernel::security::path_confine::{ConfineReject, confine_existing, ingest_roots};

/// Directorio temporal propio por caso (nunca el repo).
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tylluan_u02a_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("crear directorio temporal");
    dir
}

/// Monta <base>/root como raiz permitida, con un fichero dentro y otro fuera.
fn fixture(tag: &str) -> (PathBuf, Vec<PathBuf>) {
    let base = scratch(tag);
    let root = base.join("root");
    std::fs::create_dir_all(root.join("sub")).expect("crear la raiz");
    std::fs::write(root.join("sub").join("dentro.txt"), "contenido de dentro").expect("escribir dentro");
    std::fs::write(base.join("secreto.txt"), "fuera de la raiz").expect("escribir fuera");
    (base, vec![root])
}

#[test]
fn file_under_root_is_accepted_and_resolves_canonical() {
    let (_base, roots) = fixture("acepta");
    let dentro = roots[0].join("sub").join("dentro.txt");
    let got = confine_existing(dentro.to_str().unwrap(), &roots)
        .expect("un fichero dentro de la raiz debe poder leerse");
    assert!(got.is_file(), "la ruta devuelta tiene que ser un fichero real");
    assert!(got.starts_with(roots[0].canonicalize().unwrap()), "la ruta devuelta queda dentro de la raiz");
}

#[test]
fn dot_dot_escape_is_rejected() {
    let (_base, roots) = fixture("traversal");
    // <root>/sub/../../secreto.txt canonico = <base>/secreto.txt, fuera de <base>/root.
    let trampa = roots[0].join("sub").join("..").join("..").join("secreto.txt");
    let err = confine_existing(trampa.to_str().unwrap(), &roots)
        .expect_err("una ruta con .. que sale de la raiz no debe leerse");
    assert_eq!(err, ConfineReject::OutsideRoots, "el motivo debe ser fuera de las raices");
}

#[test]
fn absolute_path_outside_root_is_rejected() {
    let (base, roots) = fixture("absoluta");
    let fuera = base.join("secreto.txt");
    let err = confine_existing(fuera.to_str().unwrap(), &roots)
        .expect_err("una ruta absoluta fuera de la raiz no debe leerse");
    assert_eq!(err, ConfineReject::OutsideRoots);
}

#[test]
fn missing_path_fails_closed() {
    let (_base, roots) = fixture("inexistente");
    let fantasma = roots[0].join("no-existe.txt");
    let err = confine_existing(fantasma.to_str().unwrap(), &roots)
        .expect_err("una ruta que no existe debe fallar");
    assert_eq!(err, ConfineReject::Unavailable, "si no canoniciza no se lee: falla cerrado");
}

#[test]
fn empty_source_is_rejected() {
    let (_base, roots) = fixture("vacio");
    assert_eq!(confine_existing("   ", &roots), Err(ConfineReject::Empty));
}

#[test]
fn symlink_pointing_outside_the_root_is_rejected() {
    // REGLA 13: el #[test] compila en todos los SO; solo el cuerpo es de Unix (crear enlaces en Windows pide privilegios).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let (base, roots) = fixture("symlink");
        let enlace = roots[0].join("sub").join("enlace.txt");
        symlink(base.join("secreto.txt"), &enlace).expect("crear el enlace simbolico");
        let err = confine_existing(enlace.to_str().unwrap(), &roots)
            .expect_err("un enlace que saca de la raiz no debe leerse");
        assert_eq!(err, ConfineReject::OutsideRoots, "canonicalize sigue el enlace y cae fuera");
    }
}

#[test]
fn ingest_roots_always_include_data_dir_ingest() {
    let roots = ingest_roots(&["/opt/mas-raiz".to_string()]);
    assert_eq!(roots.len(), 2, "la de DATA_DIR mas la extra");
    assert!(roots[0].ends_with("ingest"), "la primera raiz es <DATA_DIR>/ingest, era {:?}", roots[0]);
    assert_eq!(roots[1], PathBuf::from("/opt/mas-raiz"));
}
