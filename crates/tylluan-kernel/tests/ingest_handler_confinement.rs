//! U03a-HANDLER-TEST: el handler de ingesta usa la ruta confinada.
//!
//! Los tests de `ingest_path_confinement.rs` prueban `confine_existing` a pelo;
//! ninguno ejercita el handler. Aqui se llama al handler real via el despacho
//! unico `handle_kernel_tool("tylluan_ingest", ...)` (el mismo camino que un
//! cliente MCP), con `ingest_type=file`, en dos casos:
//!
//! 1. ruta FUERA de las raices permitidas: is_error y el contenido del fichero
//!    no entra en SilvaDB;
//! 2. ruta DENTRO de una raiz (TYLLUAN_DATA_DIR apuntado al fixture): ingesta OK
//!    y el contenido SI entra en SilvaDB (evita el falso verde de un handler
//!    que rechazara todo type=file);
//! 3. enlace DENTRO de la raiz volteado en bucle entre un fichero permitido y
//!    uno fuera (TOCTOU): el contenido de fuera nunca entra en SilvaDB. Este
//!    caso es el que mata la mutacion `read_to_string(&source)`: en 1 el
//!    rechazo ocurre antes de leer y en 2 `source` y la ruta confinada son el
//!    mismo fichero, asi que la mutacion sobrevivia a ambos. En 3 la ruta
//!    confinada es el fichero real permitido (canonica, sin enlace), mientras
//!    que releer `source` sigue el enlace ya volteado y lee fuera.
//!
//! Ejecucion (con cerrojo):
//!   CARGO_TARGET_DIR=D:/cargo-target/ronin-1 cargo test -p tylluan-kernel --test ingest_handler_confinement
//!
//! Mutacion TL (handler_ingest.rs ~71: read_to_string(&path) -> read_to_string(&source)):
//! resultados medidos en el INFORME de entrega.

use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

use tylluan_kernel::config::TimeoutsConfig;
use tylluan_kernel::doctor::Doctor;
use tylluan_kernel::memory::mailbox::Mailbox;
use tylluan_kernel::memory::silva::SilvaDB;
use tylluan_kernel::registry::guild_process::GuildRegistry;
use tylluan_kernel::router::catalog::builtin_catalog;
use tylluan_kernel::router::matcher::GuildMatcher;
use tylluan_kernel::security::path_confine::{ConfineReject, confine_existing, ingest_roots};
use tylluan_kernel::transport::server::TylluanServer;
use rmcp::model::JsonObject;

/// TYLLUAN_DATA_DIR es del proceso: los tests de este binario se serializan
/// con este cerrojo para no pisarse el entorno al correr en paralelo.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Directorio temporal propio por caso (nunca el repo).
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tylluan_u03a_handler_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("crear directorio temporal");
    dir
}

/// Monta <base>/root como raiz permitida, con un fichero dentro y otro fuera.
fn fixture(tag: &str) -> (PathBuf, PathBuf) {
    let base = scratch(tag);
    let root = base.join("root");
    std::fs::create_dir_all(root.join("sub")).expect("crear la raiz");
    std::fs::write(root.join("sub").join("dentro.txt"), "contenido de dentro").expect("escribir dentro");
    std::fs::write(base.join("secreto.txt"), "secreto fuera de la raiz").expect("escribir fuera");
    (base, root)
}

/// Servidor en memoria con el patron de tests/integration_mcp.rs.
async fn create_server(label: &str) -> TylluanServer {
    let dir = format!("./target/mcp_int_{label}");
    let pb = PathBuf::from(&dir);
    std::fs::create_dir_all(&pb).ok();

    let registry = Arc::new(RwLock::new(GuildRegistry::new(
        pb.clone(), 300, TimeoutsConfig::default(), 5,
    )));
    let matcher = Arc::new(GuildMatcher::new(builtin_catalog()));
    let silva = Arc::new(SilvaDB::open(":memory:").unwrap());
    silva.init().await.unwrap();
    let mailbox = Arc::new(Mailbox::open(":memory:").unwrap());
    mailbox.init().await.unwrap();
    let curriculum = Arc::new(std::sync::Mutex::new(
        tylluan_kernel::curriculum::CurriculumLearner::new_in_memory(1).unwrap(),
    ));
    let doctor = Arc::new(Doctor::new(registry.clone(), silva.clone(), curriculum));
    let node_router = tylluan_kernel::memory::agent_nodes::AgentNodeRouter::new(
        tokio::sync::broadcast::channel(1).0,
    );
    TylluanServer::new(registry, matcher, silva, mailbox, doctor, node_router)
}

fn file_args(source: &str, name: &str) -> Option<JsonObject> {
    let mut args = JsonObject::new();
    args.insert("source".to_string(), serde_json::Value::from(source.to_string()));
    args.insert("name".to_string(), serde_json::Value::from(name.to_string()));
    args.insert("ingest_type".to_string(), serde_json::Value::from("file"));
    Some(args)
}

/// Caso 1: ruta fuera de las raices -> error del handler y nada en SilvaDB.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handler_rejects_file_outside_roots_and_does_not_read() {
    let _guard = ENV_LOCK.lock().await;
    let (base, root) = fixture("fuera");
    let fuera = base.join("secreto.txt");
    let source = fuera.to_str().unwrap().to_string();

    // El fichero existe: lo que prohibe leerlo es la raiz, no la inexistencia.
    assert!(fuera.is_file(), "preparacion: el fichero fuera de la raiz debe existir");
    let pre = confine_existing(&source, std::slice::from_ref(&root))
        .expect_err("el fichero debe quedar fuera de la raiz");
    assert_eq!(pre, ConfineReject::OutsideRoots, "el motivo debe ser OutsideRoots");

    // Raices efectivas del kernel en este proceso: el fichero no cae bajo ninguna.
    let roots_kernel = ingest_roots(&[]);
    for r in &roots_kernel {
        if let Ok(canon_root) = r.canonicalize() {
            assert!(
                !fuera.canonicalize().unwrap().starts_with(&canon_root),
                "el fichero no debe caer bajo la raiz efectiva {}",
                canon_root.display()
            );
        }
    }
    let _ = root;

    let server = create_server("u03a_fuera").await;
    let result = tylluan_kernel::transport::http::auth::Principal::internal()
        .scope(server.handle_kernel_tool("tylluan_ingest", file_args(&source, "prueba_fuera")))
        .await
        .expect("el handler no debe devolver Err de protocolo");

    assert_eq!(
        result.is_error,
        Some(true),
        "una ruta fuera de las raices debe devolver error del handler, got: {:?}",
        result.content.first().and_then(|c| c.as_text()).map(|t| t.text.clone())
    );
    let text = result.content.first().and_then(|c| c.as_text()).map(|t| t.text.clone()).unwrap_or_default();
    assert!(
        text.contains("allowed ingest root"),
        "el error debe ser el del confinamiento, got: {text}"
    );

    // El contenido del fichero rechazado no debe haber entrado en SilvaDB.
    let silva = server.silva();
    let hits = silva.search("secreto fuera de la raiz", 5, None).await.unwrap();
    assert!(
        hits.is_empty(),
        "el contenido de un fichero rechazado no debe ingestarse, found {}",
        hits.len()
    );
}

/// Caso 2: ruta dentro de la raiz -> ingesta OK y contenido en SilvaDB.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handler_accepts_file_inside_root() {
    let _guard = ENV_LOCK.lock().await;
    let (base, root) = fixture("dentro");
    // El DATA_DIR del proceso define la raiz de ingesta <DATA_DIR>/ingest;
    // apuntamos TYLLUAN_DATA_DIR al fixture para que <root>/ingest sea la raiz.
    // set_var es unsafe en edition 2024; ENV_LOCK serializa los tests de este
    // binario y el env se restaura al salir.
    unsafe { std::env::set_var("TYLLUAN_DATA_DIR", &root) };

    let dentro = root.join("ingest").join("dentro.txt");
    std::fs::create_dir_all(dentro.parent().unwrap()).expect("crear <root>/ingest");
    std::fs::write(&dentro, "contenido de dentro").expect("escribir dentro");
    let source = dentro.to_str().unwrap().to_string();

    // Previa: confine debe aceptar esta ruta contra las raices efectivas.
    let roots = ingest_roots(&[]);
    confine_existing(&source, &roots)
        .expect("el fichero dentro de <DATA_DIR>/ingest debe pasar el confinamiento");

    let server = create_server("u03a_dentro").await;
    let result = tylluan_kernel::transport::http::auth::Principal::internal()
        .scope(server.handle_kernel_tool("tylluan_ingest", file_args(&source, "prueba_dentro")))
        .await
        .expect("el handler no debe devolver Err de protocolo");

    assert_eq!(
        result.is_error,
        Some(false),
        "un fichero dentro de la raiz debe ingestarse, got: {:?}",
        result.content.first().and_then(|c| c.as_text()).map(|t| t.text.clone())
    );

    let silva = server.silva();
    let hits = silva.search("contenido de dentro", 5, None).await.unwrap();
    assert!(
        hits.iter().any(|n| n.content.contains("contenido de dentro")),
        "el contenido del fichero permitido debe aparecer en SilvaDB, found {}",
        hits.len()
    );
    unsafe { std::env::remove_var("TYLLUAN_DATA_DIR") };
    let _ = base;
}
/// Caso 3 (U03a-HANDLER-TEST): el handler lee la ruta CONFINADA, no `source`.
///
/// Un enlace dentro de la raiz se voltea en bucle (rename atomico) entre el
/// fichero permitido y un secreto fuera de la raiz mientras se llama al
/// handler. Si el handler lee la ruta canonica que devolvio el confinamiento,
/// solo puede entrar el contenido permitido (o el confinamiento rechaza
/// cuando el enlace apunta fuera en ese instante). Si relee `source`, el
/// volteo que caiga entre confinar y leer hace que entre el secreto: es la
/// mutacion `read_to_string(&path)` -> `read_to_string(&source)`, que los
/// casos 1 y 2 no detectan. Sin la mutacion el resultado es determinista
/// (nunca entra el secreto); con ella, 400 llamadas hacen la fuga segura en
/// la practica (medido en el INFORME de la tarea).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handler_reads_confined_path_not_source_under_symlink_swap() {
    // REGLA 13: el #[test] compila en todos los SO; solo el cuerpo es de Unix
    // (crear enlaces en Windows pide privilegios o modo desarrollador).
    #[cfg(not(unix))]
    eprintln!("AVISO handler_reads_confined_path_not_source_under_symlink_swap: sin enlaces simbolicos en esta plataforma; sin evidencia esta corrida");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        use std::sync::atomic::{AtomicBool, Ordering};

        let _guard = ENV_LOCK.lock().await;
        let base = scratch("swap");
        let data = base.join("data");
        let ingest = data.join("ingest");
        std::fs::create_dir_all(&ingest).expect("crear <data>/ingest");
        let real = ingest.join("real.txt");
        std::fs::write(&real, "contenido permitido u03a dentro").expect("escribir dentro");
        let fuera = base.join("secreto_swap.txt");
        std::fs::write(&fuera, "zxqwfuera u03a secreto que no debe entrar").expect("escribir fuera");
        let enlace = ingest.join("enlace.txt");
        symlink(&real, &enlace).expect("crear el enlace inicial");
        let source = enlace.to_str().unwrap().to_string();

        unsafe { std::env::set_var("TYLLUAN_DATA_DIR", &data) };

        // Los dos estados del enlace, deterministas antes del bucle: hacia
        // dentro confina a la ruta canonica del fichero real (sin enlace);
        // hacia fuera se rechaza por OutsideRoots.
        let roots = ingest_roots(&[]);
        let confinada = confine_existing(&source, &roots).expect("enlace hacia dentro debe confinar");
        assert_eq!(confinada, real.canonicalize().unwrap(), "la ruta confinada es el fichero real, no el enlace");
        std::fs::remove_file(&enlace).expect("quitar enlace");
        symlink(&fuera, &enlace).expect("enlace hacia fuera");
        assert_eq!(
            confine_existing(&source, &roots),
            Err(ConfineReject::OutsideRoots),
            "enlace hacia fuera debe rechazarse"
        );
        std::fs::remove_file(&enlace).expect("quitar enlace");
        symlink(&real, &enlace).expect("enlace hacia dentro");

        // Volteador: rename atomico de un enlace temporal sobre `enlace`,
        // alternando destino fuera/dentro sin dejar hueco sin enlace.
        let seguir = Arc::new(AtomicBool::new(true));
        let volteador = {
            let seguir = Arc::clone(&seguir);
            let (enlace, real, fuera) = (enlace.clone(), real.clone(), fuera.clone());
            let tmp = ingest.join(".enlace.tmp");
            std::thread::spawn(move || {
                while seguir.load(Ordering::Relaxed) {
                    for destino in [&fuera, &real] {
                        let _ = std::fs::remove_file(&tmp);
                        if symlink(destino, &tmp).is_ok() {
                            let _ = std::fs::rename(&tmp, &enlace);
                        }
                    }
                }
            })
        };

        let server = create_server("u03a_swap").await;
        let silva = server.silva();
        let mut exitos = 0usize;
        let mut fuga: Option<(usize, String)> = None;
        // Al menos 400 vueltas SIEMPRE (esa es la potencia con que se caza la fuga: leer
        // `source` en vez de la ruta confinada solo se nota si el enlace cambia entre la
        // comprobacion y la lectura). Si en un runner cargado el volteador deja al hilo
        // principal sin exitos, se sigue hasta 20_000 vueltas hasta reunir 20: antes el
        // test fallaba de forma intermitente con "0 exitos" (CI, intento 1 de 7082f80a).
        for i in 0..20_000usize {
            if i >= 400 && exitos >= 20 {
                break;
            }
            let name = format!("swap{i}");
            let result = tylluan_kernel::transport::http::auth::Principal::internal()
                .scope(server.handle_kernel_tool("tylluan_ingest", file_args(&source, &name)))
                .await
                .expect("el handler no debe devolver Err de protocolo");
            if result.is_error == Some(true) {
                // El confinamiento vio el enlace apuntando fuera: correcto.
                continue;
            }
            exitos += 1;
            let node = silva
                .get_node(&format!("ingested:{name}:0"))
                .await
                .expect("consultar SilvaDB")
                .expect("una ingesta con exito deja su nodo");
            if node.content.contains("zxqwfuera") {
                fuga = Some((i, node.content.clone()));
                break;
            }
            assert!(
                node.content.contains("contenido permitido"),
                "iteracion {i}: contenido inesperado en SilvaDB: {:?}",
                node.content
            );
        }

        seguir.store(false, Ordering::Relaxed);
        volteador.join().expect("el volteador termina");
        unsafe { std::env::remove_var("TYLLUAN_DATA_DIR") };

        assert!(
            fuga.is_none(),
            "el handler leyo `source` en vez de la ruta confinada: el secreto de fuera \
             entro en SilvaDB en la iteracion {:?} con contenido {:?}",
            fuga.as_ref().map(|(i, _)| *i),
            fuga.as_ref().map(|(_, c)| c.clone())
        );
        assert!(
            exitos >= 20,
            "el caso debe ejercitar ingestas con exito, no solo rechazos: {exitos} exitos"
        );
        eprintln!("swap: {exitos} ingestas con exito, resto rechazadas por el confinamiento, 0 fugas");
    }
}
