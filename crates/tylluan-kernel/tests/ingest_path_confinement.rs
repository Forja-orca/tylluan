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

// ---------------------------------------------------------------------------
// U03a-WIN-TESTS (TL T8485): los vectores Windows que la reserva de U03a dejo
// sin test. Cada test lleva en entregas/U03a-WIN-TESTS-ronin-1/INFORME.md su
// mutacion de una linea y la salida roja medida. Lo que no cubra
// path_confine.rs se reporta con fichero:linea, NO se arregla (clase A).
// ---------------------------------------------------------------------------

/// Nombre corto 8.3 de una ruta via FFI cruda (sin nuevas dependencias).
/// None si GetShortPathNameW falla (p.ej. 8.3 deshabilitado en el volumen).
#[cfg(windows)]
fn short_path_83(p: &std::path::Path) -> Option<PathBuf> {
    unsafe extern "system" {
        fn GetShortPathNameW(long: *const u16, short_buf: *mut u16, buf_len: u32) -> u32;
    }
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 || n as usize >= buf.len() {
        return None;
    }
    Some(std::ffi::OsString::from_wide(&buf[..n as usize]).into())
}

#[test]
fn unc_path_is_never_read() {
    #[cfg(windows)]
    {
        // \\srv\share\x no resuelve en una maquina normal: canonicalize() debe
        // fallar y la puerta debe rechazar. Lo que no puede pasar es un Ok.
        let (_base, roots) = fixture("unc");
        let err = confine_existing(r"\\srv\share\x\secreto.txt", &roots)
            .expect_err("una UNC inresoluble no debe poder leerse");
        assert!(
            matches!(err, ConfineReject::Unavailable | ConfineReject::OutsideRoots),
            "motivo inesperado para UNC: {err:?}"
        );
    }
}

#[test]
fn other_drive_root_is_rejected() {
    #[cfg(windows)]
    {
        // La raiz de OTRA unidad queda fuera de las raices del fixture (que viven
        // en temp_dir()). Si no hubiera unidad D:\, el test lo dice en vez de
        // pasar en silencio (TL T8485: nada de skips silenciosos).
        if !std::path::Path::new("D:\\").exists() {
            eprintln!("AVISO other_drive_root_is_rejected: no hay unidad D:\\; sin evidencia esta corrida");
            return;
        }
        let (_base, roots) = fixture("unidad");
        let err = confine_existing("D:\\", &roots)
            .expect_err("la raiz de otra unidad no debe poder leerse");
        assert_eq!(err, ConfineReject::OutsideRoots);
    }
}

#[test]
fn short_83_path_outside_root_is_rejected() {
    #[cfg(windows)]
    {
        let (base, roots) = fixture("8_3");
        let Some(base_short) = short_path_83(&base) else {
            eprintln!("AVISO short_83_path_outside_root_is_rejected: GetShortPathNameW fallo; sin evidencia esta corrida");
            return;
        };
        if !base_short.to_string_lossy().contains('~') {
            eprintln!("AVISO short_83_path_outside_root_is_rejected: sin alias 8.3 real ({}); pasa pero no ejercita la expansion", base_short.display());
            return;
        }
        // El alias 8.3 senala al MISMO fichero que base\secreto.txt: fuera de root.
        let candidate = base_short.join("secreto.txt");
        let canon = std::fs::canonicalize(&candidate).expect("el alias 8.3 debe canonicizar");
        assert_ne!(canon, candidate, "la expansion 8.3 no ocurrio; el test no ejercita el vector");
        let err = confine_existing(candidate.to_str().unwrap(), &roots)
            .expect_err("la ruta 8.3 que sale de la raiz no debe poder leerse");
        assert_eq!(err, ConfineReject::OutsideRoots, "alias {}: {:?}", base_short.display(), err);
    }
}

#[test]
fn alternate_data_stream_outside_root_is_rejected() {
    #[cfg(windows)]
    {
        let (base, roots) = fixture("ads");
        // Stream de un fichero FUERA de la raiz. Segun como Windows resuelva el
        // stream el motivo puede ser Unavailable (canonicalize falla) u
        // OutsideRoots (canoniciza al fichero base); lo prohibido es Ok.
        let stream = base.join("secreto.txt:sec");
        std::fs::write(&stream, "sec").expect("escribir el stream (¿volumen NTFS?)");
        let err = confine_existing(stream.to_str().unwrap(), &roots)
            .expect_err("el stream de un fichero fuera de raiz no debe leerse");
        assert!(
            matches!(err, ConfineReject::Unavailable | ConfineReject::OutsideRoots),
            "motivo inesperado para ADS fuera de raiz: {err:?}"
        );
        eprintln!("ADS fuera de raiz -> {err:?} (comportamiento medido; ver INFORME)");
    }
}

#[test]
fn junction_pointing_outside_root_is_rejected() {
    #[cfg(windows)]
    {
        // TL T8485: el enlace no puede quedarse en silencio en Windows.
        // 1º symlink_dir (pide privilegios o modo desarrollador);
        // 2º si falla, junction con mklink /J (no pide privilegios);
        // 3º si ambas fallan, eprintln con el motivo — nunca skip silencioso.
        let (base, roots) = fixture("enlace-win");
        let fuera = base.join("fuera");
        std::fs::create_dir_all(&fuera).expect("crear dir fuera");
        std::fs::write(fuera.join("secreto.txt"), "fuera de la raiz").expect("escribir fuera");

        let enlace = roots[0].join("sub").join("enlace");
        let mut via_junction = false;
        if let Err(se) = std::os::windows::fs::symlink_dir(&fuera, &enlace) {
            let out = std::process::Command::new("cmd")
                .args([
                    "/C", "mklink", "/J",
                    enlace.to_str().unwrap(),
                    fuera.to_str().unwrap(),
                ])
                .output();
            match out {
                Ok(o) if o.status.success() => via_junction = true,
                Ok(o) => {
                    eprintln!("AVISO junction_pointing_outside_root_is_rejected: symlink_dir fallo ({se}) y mklink /J fallo: {}", String::from_utf8_lossy(&o.stderr));
                    return;
                }
                Err(ce) => {
                    eprintln!("AVISO junction_pointing_outside_root_is_rejected: symlink_dir fallo ({se}) y mklink no lanzable: {ce}");
                    return;
                }
            }
        }

        // enlace\secreto.txt resuelve a fuera\secreto.txt: fuera de <base>/root.
        let objetivo = enlace.join("secreto.txt");
        let err = confine_existing(objetivo.to_str().unwrap(), &roots)
            .expect_err("un enlace que saca de la raiz no debe leerse");
        assert_eq!(err, ConfineReject::OutsideRoots);

        if via_junction {
            // rmdir quita el junction sin tocar el destino.
            let _ = std::process::Command::new("cmd")
                .args(["/C", "rmdir", enlace.to_str().unwrap()])
                .output();
        }
    }
}
