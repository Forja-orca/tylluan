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
//!    que rechazara todo type=file).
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
    let (base, root) = fixture("dentro");
    // El DATA_DIR del proceso define la raiz de ingesta <DATA_DIR>/ingest;
    // apuntamos TYLLUAN_DATA_DIR al fixture para que <root>/ingest sea la raiz.
    // set_var es unsafe en edition 2024; los dos tests de este binario se lanzan
    // con --test-threads=1 y el env se restaura al salir.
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