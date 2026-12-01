//! S02 — escritura atómica del config: temporal único, candado y ACL/modo conservados
//! (Deep, 2026-11-29). Conductora de la puerta
//! [`s02_static_gate_config_write`]; hallazgo **H-DEEP-AP-12**.
//!
//! Requisitos que prueba cada test (condiciones del TL en T5452):
//!   · temporal ÚNICO por escritura, nunca `tylluan.toml.tmp` a secas;
//!   · un candado de proceso que cubre leer-modificar-escribir, y un fichero
//!     `.toml.lock` para el caso de dos procesos;
//!   · en Windows `ReplaceFileW` **sin** `REPLACEFILE_IGNORE_ACL_ERRORS`: la DACL
//!     del destino se conserva tal cual y un error de ACL sube como error;
//!   · en Unix el modo del destino se copia al temporal antes del rename;
//!   · test de SDDL / modo idénticos antes y después.
//!
//! Run: cargo test -p tylluan-kernel --test s02_config_write_atomic

use std::path::{Path, PathBuf};
use tylluan_kernel::config::{begin_config_write, config_lock_path, config_temp_path, write_config_atomic};

fn dest_en(dir: &Path) -> PathBuf {
    dir.join("tylluan.toml")
}

/// Qué hay en el directorio, ordenado y sin el propio directorio.
fn listar(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Lo que SOBRAN: cualquier fichero que no sea el config ni su candado. El candado
/// `tylluan.toml.lock` se queda a proposito (es un candado del SO, no un fichero
/// que haya que limpiar), los temporales NO.
fn sobrantes(dir: &Path) -> Vec<String> {
    listar(dir)
        .into_iter()
        .filter(|n| n != "tylluan.toml" && !n.ends_with(".toml.lock"))
        .collect()
}

// ─────────────────────────── nombre del temporal ───────────────────────────

#[test]
fn el_temporal_es_unico_por_proceso_y_contador() {
    let base = Path::new("E:/x/tylluan.toml");
    let a = config_temp_path(base, 11, 0);
    let b = config_temp_path(base, 11, 1);
    let c = config_temp_path(base, 12, 0);
    assert_ne!(a, b, "dos escrituras del mismo proceso comparten temporal");
    assert_ne!(a, c, "dos procesos comparten temporal");
    for p in [&a, &b, &c] {
        assert_eq!(p.parent().unwrap(), base.parent().unwrap(), "el temporal debe vivir junto al destino");
        let n = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(n.starts_with(".tylluan.toml.tmp."), "nombre inesperado: {n}");
    }
    // El nombre fijo de siempre no puede volver a aparecer: era el bug.
    assert_ne!(a, base.with_extension("toml.tmp"));
}

#[test]
fn el_candado_tiene_un_nombre_fijo_junto_al_destino() {
    // Con `File::lock` ya no hay heuristica de edad: el candado lo lleva el sistema
    // operativo y se suelta solo si el proceso muere. Lo que SI tiene que ser fijo y
    // previsible es el nombre, porque dos procesos tienen que encontrarse con él.
    assert_eq!(config_lock_path(Path::new("q/tylluan.toml")).file_name().unwrap(), "tylluan.toml.lock");
    assert_eq!(config_lock_path(Path::new("q/tylluan.toml")).parent().unwrap(), Path::new("q"));
    assert_ne!(config_lock_path(Path::new("q/tylluan.toml")), Path::new("q/tylluan.toml"),
        "el candado no puede ser el propio config");
}

// ─────────────────────────── escribir de cero ───────────────────────────

#[test]
fn escribir_sin_destino_no_deja_rastro() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    assert!(!dest.exists());
    write_config_atomic(&dest, "[a]\nk = 1\n").expect("escribir un config nuevo");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "[a]\nk = 1\n");
    assert_eq!(sobrantes(dir.path()), Vec::<String>::new(), "quedan temporales huespedes");
}

#[test]
fn dos_escrituras_seguidas_dejan_un_solo_contenido() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    write_config_atomic(&dest, "v1\n").unwrap();
    write_config_atomic(&dest, "v2\n").unwrap();
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "v2\n");
    assert_eq!(sobrantes(dir.path()), Vec::<String>::new(), "quedan temporales huespedes");
}

// ───────────────────────── concurrencia real ─────────────────────────

#[test]
fn ocho_hebras_escribiendo_acaban_en_un_estado_coherente() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    write_config_atomic(&dest, "semilla\n").unwrap();

    let manas: Vec<Vec<String>> =
        (0..8).map(|h| (0..5).map(|i| format!("h{h}-i{i}\n")).collect()).collect();
    let handles: Vec<_> = manas
        .iter()
        .map(|m| {
            let d = dest.clone();
            let m = m.clone();
            std::thread::spawn(move || {
                let mut fallos = 0usize;
                for c in &m {
                    // RMW de verdad: leer, modificar, escribir, con el candado cubriendo los tres pasos.
                    let _g = begin_config_write(&d);
                    let actual = std::fs::read_to_string(&d).unwrap_or_default();
                    if write_config_atomic(&d, &format!("{actual}+{c}")).is_err() {
                        fallos += 1;
                    }
                }
                fallos
            })
        })
        .collect();

    let fallos: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(fallos, 0, "{fallos} escrituras concurrentes fallaron");

    let final_ = std::fs::read_to_string(&dest).unwrap();
    assert!(final_.starts_with("semilla\n"), "el contenido base se perdio: {final_:?}");
    assert_eq!(
        final_.matches("+h").count(),
        40,
        "se perdieron escrituras concurrentes (hay {} de 40): lost update",
        final_.matches("+h").count()
    );
    assert_eq!(sobrantes(dir.path()), Vec::<String>::new(), "quedan temporales huespedes");
    // El resultado tiene que ser lo que escribio UNA hebra entera, no un pepino de 8.
    assert!(!final_.contains("semillaseilla"), "contenido corrupto: {final_:?}");
}

#[test]
fn el_candado_anidado_no_bloquea_a_la_misma_hebra() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    // Sin reentrancia esto se cuelga; lo medimos con un join con deadline para que
    // falle el test, no la corrida entera.
    let d = dest.clone();
    let h = std::thread::spawn(move || {
        let _fuera = begin_config_write(&d);
        let _dentro = begin_config_write(&d);
        write_config_atomic(&d, "anidado\n").unwrap();
        Ok::<(), ()>(())
    });
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = h.join();
        let _ = tx.send(r);
    });
    // El candado es de todo el proceso: las pruebas vecinas que esperan 10 s a un candado ajeno
    // lo retienen y hacen cola. El plazo solo distingue un bloqueo eterno de una espera.
    match rx.recv_timeout(std::time::Duration::from_secs(120)) {
        Ok(res) => assert!(res.is_ok(), "el candado anidado peto: {res:?}"),
        Err(_) => panic!("el candado anidado se colgo: begin_config_write no es reentrante"),
    }
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "anidado\n");
}

#[test]
fn no_le_robo_el_candado_a_otro_proceso() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    let lock = config_lock_path(&dest);
    // El candado de OTRO proceso: el fichero existe y tiene su contenido. `File::lock`
    // es un candado del sistema operativo, asi que un fichero suelto no bloquea a
    // nadie; lo que no puede pasar es que lo borremos o lo pise.
    std::fs::write(&lock, "pid-ajeno-999999\n").unwrap();

    let r = write_config_atomic(&dest, "pese_a_candado_ajeno\n");
    assert!(r.is_ok(), "la escritura deberia seguir: {r:?}");
    assert!(lock.exists(), "borre el candado de otro proceso: {:?}", listar(dir.path()));
    assert_eq!(
        std::fs::read_to_string(&lock).unwrap(),
        "pid-ajeno-999999\n",
        "pise el contenido del candado de otro proceso"
    );
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "pese_a_candado_ajeno\n");
}

#[test]
fn el_candado_es_un_candado_del_sistema_operativo_no_un_fichero_que_haya_que_limpiar() {
    // Lo que se prueba aqui es la SEMANTICA del candado entre procesos, sin pasar por
    // el mutex de proceso (`CONFIG_WRITE_MUTEX`, global para todo el binario: si no lo
    // dejo fuera, la medida se contamina con los otros tests que corren en paralelo y
    // esto sali6 con 7,74 s de espera falsa, medido 2026-11-30 00:15).
    //
    // Con `File::lock`: (1) mientras otro descriptor lo tiene, try_lock = WouldBlock;
    // (2) en cuanto ese descriptor muere, el SO lo suelta y try_lock funciona al
    // instante. Con el patron `create_new` + antiguedad de 120 s (el que descarta el
    // TL en T5462) el (2) no se cumple nunca: el fichero huesped bloquea hasta que
    // alguien lo borre.
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    let lock = config_lock_path(&dest);

    let suelto = lock.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let tenedor = std::thread::spawn(move || {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&suelto)
            .unwrap();
        f.lock().unwrap();
        // Avisa DESPUES de cogerlo: sin esto la hebra principal ganaba la carrera y
        // `try_lock` tenia exito porque el tenedor todavia no habia lockeado
        // (falló así, medido 2026-11-30 01:14).
        tx.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        drop(f);
    });
    rx.recv().expect("el tenedor murio sin confirmar el candado");

    // (1) Con el tenedor vivo: NO se puede coger.
    let bloqueado = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .unwrap();
    let r = bloqueado.try_lock();
    assert!(r.is_err(), "try_lock exito con otro descriptor sosteniendo el candado");
    drop(bloqueado); // cerrar = soltar, y aqui tambien comprueba que no deja rastro

    tenedor.join().unwrap();

    // (2) Muerto el tenedor: libre inmediatamente (limite holgado: 1 s).
    let de_nuevo = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .unwrap();
    let inicio = std::time::Instant::now();
    let tomado = loop {
        match de_nuevo.try_lock() {
            Ok(()) => break true,
            Err(e) => {
                let e: std::io::Error = e.into();
                if e.kind() != std::io::ErrorKind::WouldBlock {
                    panic!("try_lock con un error que no es WouldBlock: {e}");
                }
                if inicio.elapsed() > std::time::Duration::from_secs(1) {
                    break false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    };
    assert!(
        tomado,
        "el candado siguio bloqueado 1 s despues de morir el tenedor: el SO no lo solto"
    );
    assert!(
        lock.exists(),
        "el candado se borra: con File::lock el fichero se queda, el candado lo suelta el SO"
    );
    // `sobrantes()` excluye el candado a proposito; aqui lo que queremos comprobar es
    // lo contrario: que lo UNICO que queda en el directorio es el candado.
    assert_eq!(sobrantes(dir.path()), Vec::<String>::new(), "quedan temporales huespedes");
    assert_eq!(listar(dir.path()), vec!["tylluan.toml.lock".to_string()],
        "en el directorio no deberia haber mas que el candado");
}

#[test]
fn la_ruta_completa_esper_al_candado_ajeno_y_escribe_despues() {
    // La misma situacion pero por el camino de verdad (`write_config_atomic`): con el
    // candado puesto por otro descriptor, la escritura tiene que ESPERAR y luego
    // escribir, no fallar ni pisar el candado.
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    let lock = config_lock_path(&dest);
    let suelto = lock.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let tenedor = std::thread::spawn(move || {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&suelto)
            .unwrap();
        f.lock().unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        drop(f);
    });
    rx.recv().expect("el tenedor murio sin confirmar el candado");
    let inicio = std::time::Instant::now();
    let r = write_config_atomic(&dest, "espere_y_escribi\n");
    let esperado = inicio.elapsed();
    tenedor.join().unwrap();
    assert!(r.is_ok(), "la escritura fallo con el candado de al lado: {r:?}");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "espere_y_escribi\n");
    assert!(
        esperado >= std::time::Duration::from_millis(300),
        "la escritura NO espero al candado de al lado: tardo {esperado:?}"
    );
}

// ─────────────── la seguridad del destino se conserva (Windows) ───────────────

#[cfg(windows)]
fn icacls(path: &Path, args: &[&str]) {
    let salida = std::process::Command::new(r"C:\Windows\System32\icacls.exe")
        .arg(path.as_os_str())
        .args(args)
        .output()
        .expect("icacls");
    assert!(
        salida.status.success(),
        "icacls {:?} fallo: {}",
        args,
        String::from_utf8_lossy(&salida.stdout)
    );
}

#[test]
fn un_config_dejado_abrir_a_proposito_sigue_abierto_despues_de_escribir() {
    #[cfg(windows)]
    {
        use tylluan_kernel::config::{sddl_is_too_open, sddl_of};

        let dir = tempfile::tempdir().unwrap();
        let dest = dest_en(dir.path());
        std::fs::write(&dest, "antes\n").unwrap();
        // El operador dejo el config legible para «BUILTIN\Users» (S-1-5-32-545 = BU).
        icacls(&dest, &["/inheritance:r", "/grant:r", "*S-1-5-32-545:R"]);
        let antes = sddl_of(&dest).expect("SDDL del destino abierto");
        assert!(sddl_is_too_open(&antes), "el plantado no se plantado abierto: {antes}");

        write_config_atomic(&dest, "despues\n").expect("escribir sobre un destino abierto");

        let despues = sddl_of(&dest).expect("SDDL despues");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "despues\n");
        assert_eq!(antes, despues, "la escritura CAMBIO la DACL del config (Y-01/AH-01: no la toco)");
        assert!(sddl_is_too_open(&despues), "cerré por detrás un config que el operador dejó abierto");
    }
}

#[test]
fn un_config_cerrado_sigue_cerrado_y_uno_nuevo_nace_cerrado() {
    #[cfg(windows)]
    {
        use tylluan_kernel::config::{sddl_is_too_open, sddl_of};

        let dir = tempfile::tempdir().unwrap();
        let dest = dest_en(dir.path());
        write_config_atomic(&dest, "nuevo\n").unwrap();
        let nuevo = sddl_of(&dest).expect("SDDL del config nuevo");
        assert!(!sddl_is_too_open(&nuevo), "el config nuevo nacio abierto: {nuevo}");

        let cerrado = sddl_of(&dest).unwrap();
        write_config_atomic(&dest, "nuevo2\n").unwrap();
        let otro = sddl_of(&dest).unwrap();
        assert_eq!(cerrado, otro, "la DACL de un config cerrado cambio al reescribirlo");
        assert!(!sddl_is_too_open(&otro));
    }
}

#[test]
fn un_destino_de_solo_lectura_da_error_y_no_destruye_nada() {
    #[cfg(windows)]
    {
        // Aqui es donde un `fs::rename` de respaldo perderia la DACL del destino: el
        // error tiene que subir y el fichero tiene que quedarse como estaba.
        let dir = tempfile::tempdir().unwrap();
        let dest = dest_en(dir.path());
        std::fs::write(&dest, "intocable\n").unwrap();
        let iniciales = std::fs::metadata(&dest).unwrap().permissions();
        let mut solo_lectura = iniciales.clone();
        solo_lectura.set_readonly(true);
        std::fs::set_permissions(&dest, solo_lectura).unwrap();

        let r = write_config_atomic(&dest, "no-debe-entrar\n");
        // Devolvemos los permisos ORIGINALES en lugar de llamar a `set_readonly(false)`:
        // clippy lo convierte en error con `-D warnings` (en Unix deja el fichero
        // world-writable). Medido 2026-11-30 02:00 en el log s02_clippy.log.
        let _ = std::fs::set_permissions(&dest, iniciales);

        assert!(r.is_err(), "escribir en un destino de solo lectura deberia fallar: {r:?}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "intocable\n");
        let sobrantes = sobrantes(dir.path());
        assert!(sobrantes.is_empty(), "temporales huespedes tras el fallo: {sobrantes:?}");
    }
}

// ─────────────────── modo POSIX del destino conservado (Unix) ───────────────────

#[test]
fn el_modo_del_destino_se_conserva_y_un_fichero_nuevo_nace_0600() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let nuevo = dest_en(dir.path());
        write_config_atomic(&nuevo, "nuevo\n").unwrap();
        assert_eq!(std::fs::metadata(&nuevo).unwrap().permissions().mode() & 0o777, 0o600);

        let dest = dir.path().join("abierto.toml");
        std::fs::write(&dest, "antes\n").unwrap();
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_config_atomic(&dest, "despues\n").unwrap();
        assert_eq!(
            std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o644,
            "el reemplazo cambio el modo POSIX del destino"
        );
    }
}

// ===== Importante 2 de la revision de deep2 (T5596): candado ajeno que no se suelta -> fail-closed =====

#[test]
fn si_el_candado_ajeno_no_se_suelta_en_10s_no_escribe_y_devuelve_error() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    std::fs::write(&dest, "antes\n").unwrap();
    // Otro descriptor (otro proceso) sostiene el candado del SO durante todo el test.
    let ajeno = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(config_lock_path(&dest))
        .unwrap();
    ajeno.lock().unwrap();
    let r = write_config_atomic(&dest, "despues\n");
    drop(ajeno);
    assert!(
        r.is_err(),
        "con el candado tomado por otro proceso debe fallar, no escribir solo con el mutex: {r:?}"
    );
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "antes\n", "el destino no debe tocarse");
    let sobrantes = sobrantes(dir.path());
    assert!(sobrantes.is_empty(), "el temporal debe limpiarse tras el error: {sobrantes:?}");
}

#[test]
fn begin_config_write_con_candado_ajeno_bloquea_tambien_el_write_anidado() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dest_en(dir.path());
    std::fs::write(&dest, "antes\n").unwrap();
    let ajeno = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(config_lock_path(&dest))
        .unwrap();
    ajeno.lock().unwrap();
    let guard = begin_config_write(&dest); // externa: no consigue el candado del SO
    let r = write_config_atomic(&dest, "anidado\n"); // anidada: hereda el fallo
    drop(guard);
    drop(ajeno);
    assert!(r.is_err(), "el write anidado debe propagar el fallo del candado externo: {r:?}");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "antes\n");
}
