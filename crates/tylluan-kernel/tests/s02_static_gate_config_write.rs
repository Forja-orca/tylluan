//! S02 — puerta estatica de la escritura de `tylluan.toml` (Deep, 2026-11-29).
//!
//! Hallazgo **H-DEEP-AP-12**, medido sobre `origin/main e4f85df0`: los **9** sitios de
//! produccion que escriben el config hacian el mismo `fs::write(path.with_extension(
//! "toml.tmp"), ..)` seguido de `fs::rename`. Compartian **un solo nombre de temporal** y
//! **ningun candado** cubria leer-modificar-escribir (`git grep CONFIG_WRITE` = 0 hits,
//! `git grep write_lock` = 0 hits; `config_lock` es un `RwLock` en memoria y no protege el
//! fichero). Dos escrituras concurrentes: A renombra el contenido de B creyendo que es el
//! suyo y el rename de B falla.
//!
//! Esta puerta existe para que eso no vuelva a abrirse: si alguien escribe un `rename` crudo
//! nuevo, CI falla con el fichero y la linea. La lista blanca de la puerta **solo puede
//! encoger**, nunca crecer.
//!
//! Run: cargo test -p tylluan-kernel --test s02_static_gate_config_write

use std::path::{Path, PathBuf};

const CI_YML: &str = include_str!("../../../.github/workflows/ci.yml");

/// Literal que marca el temporal compartido de siempre.
const TEMP_LITERAL: &str = "with_extension(\"toml.tmp\")";
/// Nombre unico del temporal que pone el helper de S02: su presencia cuenta que el
/// unico reemplazo del config es el del helper (la definicion vive en `config.rs`).
const HELPER_LITERAL: &str = "write_config_atomic(";

/// Todos los `.rs` de codigo de produccion bajo `crates/` (los `tests/` de cada
/// crate quedan fuera: ahi el literal aparece en los asserts, que es lo que queremos).
fn recolectar(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entrada) = std::fs::read_dir(dir) else { return };
    for e in entrada.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().map(|n| n == ".git" || n == "target" || n == "tests").unwrap_or(false) {
                continue;
            }
            recolectar(&p, out);
        } else if p.extension().map(|x| x == "rs").unwrap_or(false) {
            out.push(p);
        }
    }
}

/// Lineas de produccion (antes del primer `#[cfg(test)]`) que mencionan `literal`.
fn hits_de_produccion(src: &str, literal: &str) -> Vec<usize> {
    let mut en_test = false;
    let mut hits = Vec::new();
    for (i, l) in src.lines().enumerate() {
        let t = l.trim_start();
        if t.starts_with("#[cfg(test)]") || t.starts_with("#[cfg(all(test,") {
            en_test = true;
        }
        if en_test {
            continue;
        }
        let sin_comentario = t.split("//").next().unwrap_or("");
        if sin_comentario.contains(literal) {
            hits.push(i + 1);
        }
    }
    hits
}

/// `crates/` del workspace: el manifest dir es `crates/tylluan-kernel`.
fn raiz_crates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf())
}

#[test]
fn ningun_sitio_de_produccion_escribe_el_temporal_fijo() {
    let mut ficheros = Vec::new();
    recolectar(&raiz_crates(), &mut ficheros);
    assert!(
        ficheros.len() >= 250,
        "S02: el recorrido de crates/ encontro solo {} .rs de produccion: el gate se quedo \
         vacio y no prueba nada (medido 280 en 764274b6, 2026-11-29)",
        ficheros.len()
    );
    // El recorrido tiene que incluir de verdad los sitios que vigilamos, si no, un
    // `ficheros.len()` grande no vale nada.
    let vistos: Vec<String> = ficheros
        .iter()
        .map(|f| f.to_string_lossy().replace('\\', "/"))
        .collect();
    for imprescindible in [
        "crates/tylluan-kernel/src/config.rs",
        "crates/tylluan-kernel/src/transport/http/api_v1/api_admin.rs",
        "crates/tylluan-kernel/src/transport/http/api_v1/api_mcp.rs",
        "crates/tylluan-kernel/src/transport/http/api_v1/config_safe.rs",
    ] {
        assert!(
            vistos.iter().any(|f| f.ends_with(imprescindible)),
            "S02: el recorrido de crates/ NO vio {imprescindible}: el gate no esta mirando el \
             fichero que dice vigilar"
        );
    }
    let mut malos: Vec<(String, Vec<usize>)> = Vec::new();
    for f in &ficheros {
        let Ok(src) = std::fs::read_to_string(f) else { continue };
        if !src.contains(TEMP_LITERAL) {
            continue;
        }
        let hits = hits_de_produccion(&src, TEMP_LITERAL);
        if !hits.is_empty() {
            malos.push((f.display().to_string(), hits));
        }
    }
    assert!(
        malos.is_empty(),
        "S02 / H-DEEP-AP-12: {} fichero(s) de produccion vuelven a escribir el temporal fijo \
         `tylluan.toml.tmp` con write+rename. Usa `crate::config::write_config_atomic`, que pone \
         temporal unico, candado de proceso y conserva la ACL/modo del destino:\n{}",
        malos.len(),
        malos
            .iter()
            .map(|(f, l)| format!("   {}:{}", f, l.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(",")))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn los_sitios_migrados_usan_el_helper() {
    let mut ficheros = Vec::new();
    recolectar(&raiz_crates(), &mut ficheros);
    let mut sitios = 0usize;
    for f in &ficheros {
        let Ok(src) = std::fs::read_to_string(f) else { continue };
        sitios += hits_de_produccion(&src, HELPER_LITERAL).len();
    }
    // 10 escrituras conocidas (9 crudas + commit_config_write). Exigir al menos 9: si alguien
    // quita el helper de un sitio y vuelve al rename crudo, la puerta de arriba ya lo caza;
    // esta cuenta additionally caza que el helper desaparezca del todo.
    assert!(
        sitios >= 9,
        "S02: solo {sitios} llamadas de produccion a `config_temp_path(`: se esperaba al menos 9 \
         (las 10 escrituras de tylluan.toml medidas en e4f85df0). El helper se esta quedando sin usos."
    );
}

#[test]
fn ci_ejecuta_este_binario_y_el_conductor() {
    for nombre in ["s02_static_gate_config_write", "s02_config_write_atomic"] {
        assert!(
            CI_YML.contains(&format!("--test {nombre}")),
            "S02: ci.yml no ejecuta `--test {nombre}`. Un binario de tests que no esta en la lista \
             no corre nunca en CI (el mismo fallo que cometi al revisar S01)."
        );
    }
}

/// El fallo concreto que encontre en el parche S01 del TL: una linea de `run:` con `\n`
/// literal, que bash convierte en un argumento `n` suelto. Esta puerta lo impide aqui.
#[test]
fn ci_no_lleva_una_salto_de_linea_literal_dentro_de_un_run() {
    let mut malos: Vec<(usize, String)> = Vec::new();
    for (i, l) in CI_YML.lines().enumerate() {
        if l.contains("\\n") && l.trim_start().starts_with("--test") {
            malos.push((i + 1, l.trim().to_string()));
        }
    }
    assert!(
        malos.is_empty(),
        "S02: {} linea(s) de ci.yml con un `\\n` literal dentro de la lista de `--test` \
         (lineas {}). En un bloque `run: |` eso es UNA linea y bash pasa un argumento `n` \
         suelto a cargo: rompe el job. Usa lineas reales terminadas en backslash.\n{}",
        malos.len(),
        malos.iter().map(|(n, _)| n.to_string()).collect::<Vec<_>>().join(","),
        malos.iter().map(|(n, t)| format!("   :{n} {t}")).collect::<Vec<_>>().join("\n")
    );
}

// ===== Importante 1 de la revision de deep2 (T5596), solo Windows =====
// Vive en este binario (proceso aparte) porque muta el env del proceso: en el otro
// binario correria en paralelo con tests que crean destino nuevo y podria falsearles.
// SID-IMPL: la resolucion del owner ya no lee USERNAME/USERDOMAIN (ahora es el SID
// via `whoami` bajo `SystemRoot`), asi que la mutacion que fuerza el fallo es
// apuntar `SystemRoot` a un directorio vacio: no hay whoami.exe y el spawn falla
// ANTES de icacls -> harden devuelve Err. Determinista en cualquier Windows.

#[test]
fn si_falla_el_cierre_de_acl_del_temporal_nuevo_el_error_llega_y_no_se_crea_el_destino() {
    #[cfg(windows)]
    {
        use tylluan_kernel::config::write_config_atomic;

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("tylluan.toml"); // NO existe -> permisos.is_none() -> harden
        // SystemRoot apunta a un directorio vacio: la resolucion del SID falla
        // antes de icacls y harden_secret_windows devuelve Err.
        let sysroot = std::env::var_os("SystemRoot");
        // SAFETY: en Windows las funciones de entorno del sistema son seguras entre hebras, y las demas
        // pruebas de este binario solo leen ficheros del repo.
        unsafe {
            std::env::set_var("SystemRoot", dir.path());
        }
        let r = write_config_atomic(&dest, "secreto\n");
        // SAFETY: misma condicion que arriba; se restaura el valor original.
        unsafe {
            match sysroot {
                Some(v) => std::env::set_var("SystemRoot", v),
                None => std::env::remove_var("SystemRoot"),
            }
        }
        assert!(
            r.is_err(),
            "un fallo de ACL debe propagarse antes de reemplazar, no convertirse en aviso: {r:?}"
        );
        assert!(!dest.exists(), "con la ACL sin cerrar no debe crearse el destino");
        let mut sobrantes: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.ends_with(".toml.lock"))
            .collect();
        sobrantes.sort();
        assert!(sobrantes.is_empty(), "el temporal debe limpiarse tras el fallo de ACL: {sobrantes:?}");
    }
}
