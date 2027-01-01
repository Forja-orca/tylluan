use super::*;
use std::collections::BTreeMap;

/// Extractor simulado: PDF con texto, lo demás sin modelo.
struct Fake;

impl Extractor for Fake {
    fn media(&self, _path: &Path, kind: Kind) -> Extracted {
        match kind {
            Kind::Pdf => Extracted::Text("factura de la lechuza".into()),
            _ => Extracted::NameOnly("sin transcripcion: falta Whisper".into()),
        }
    }
}

struct Lab {
    _tmp: tempfile::TempDir,
    store: VaultStore,
    folder: PathBuf,
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn lab() -> Lab {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("proyecto");
    write(&folder, "notas.md", "primera linea\nel búho caza de noche\n");
    write(&folder, "src/main.rs", "fn main() { calcular_nido(); }\n");
    write(&folder, "datos.csv", "especie,cuantos\ncarabo,3\n");
    write(&folder, "informe.pdf", "%PDF simulado");
    write(&folder, "canto.mp3", "audio simulado");
    let store = VaultStore::open(&tmp.path().join("data")).unwrap();
    Lab { folder, store, _tmp: tmp }
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            let p = e.path().to_path_buf();
            let value = (std::fs::read(&p).unwrap(), e.metadata().unwrap().modified().unwrap());
            (p, value)
        })
        .collect()
}

fn add(lab: &Lab) -> i64 {
    let id = lab.store.add_folder(lab.folder.to_str().unwrap()).unwrap().id;
    lab.store.scan(id, &Fake, false).unwrap();
    id
}

fn index_rows(store: &VaultStore) -> (i64, i64) {
    let conn = lock(&store.conn);
    let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    (count("SELECT COUNT(*) FROM files"), count("SELECT COUNT(*) FROM files_fts"))
}

#[test]
fn quitar_carpeta_borra_el_indice_y_no_toca_los_ficheros() {
    let lab = lab();
    let before = snapshot(&lab.folder);
    let id = add(&lab);
    assert_eq!(index_rows(&lab.store), (5, 5));
    assert!(lab.store.remove_folder(id).unwrap());
    assert_eq!(index_rows(&lab.store), (0, 0));
    assert!(lab.store.folders().unwrap().is_empty());
    assert!(lab.store.search("lechuza", None, 10).unwrap().is_empty());
    assert_eq!(snapshot(&lab.folder), before, "los ficheros del operador no cambian");
}

#[test]
fn cada_tipo_se_lista_se_busca_y_se_lee() {
    let lab = lab();
    let id = add(&lab);
    let kinds: Vec<(String, String, bool)> = lab
        .store
        .list(id, "", 100, 0)
        .unwrap()
        .into_iter()
        .map(|f| (f.path, f.kind, f.indexed))
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("canto.mp3".into(), "audio".into(), false),
            ("datos.csv".into(), "data".into(), true),
            ("informe.pdf".into(), "pdf".into(), true),
            ("notas.md".into(), "text".into(), true),
            ("src/main.rs".into(), "code".into(), true),
        ]
    );
    // Texto (con plegado de acentos), código, datos, PDF y audio por nombre.
    for (query, path) in [
        ("buho", "notas.md"),
        ("calcular_nido", "src/main.rs"),
        ("carabo", "datos.csv"),
        ("lechuza", "informe.pdf"),
        ("canto", "canto.mp3"),
    ] {
        let hits = lab.store.search(query, None, 10).unwrap();
        assert_eq!(hits.first().map(|h| h.path.as_str()), Some(path), "{query}");
    }
    // OR, no AND.
    assert_eq!(lab.store.search("carabo lechuza", None, 10).unwrap().len(), 2);
    let read = lab.store.read(id, "notas.md", 2, 1).unwrap();
    assert_eq!((read.text.as_str(), read.total_lines), ("el búho caza de noche", 2));
    assert_eq!(lab.store.read(id, "informe.pdf", 1, 10).unwrap().text, "factura de la lechuza");
    let audio = lab.store.read(id, "canto.mp3", 1, 10).unwrap();
    assert!(audio.note.unwrap().contains("falta Whisper"));
    let folder = &lab.store.folders().unwrap()[0];
    assert_eq!((folder.files, folder.name_only), (5, 1));
}

#[test]
fn secretos_sembrados_no_aparecen_en_ningun_sitio() {
    let lab = lab();
    let secreto = "qwx9931zzk";
    for rel in [
        ".env", ".env.local", "config/prod.env", ".tylluan-token", "id_rsa", ".ssh/config",
        "claves/identity.key", "secrets.yaml", ".aws/credentials",
    ] {
        write(&lab.folder, rel, &format!("zanahoria {secreto}\n"));
    }
    write(&lab.folder, "clave.txt", &format!("zanahoria\n-----BEGIN OPENSSH PRIVATE KEY-----\n{secreto}\n"));
    write(&lab.folder, "app.py", "zanahoria = 1\nAPI_KEY = 'abcd1234efgh5678'\n");
    let id = add(&lab);

    let listed: Vec<String> = lab.store.list(id, "", 100, 0).unwrap().into_iter().map(|f| f.path).collect();
    for rel in [
        ".env", ".env.local", "config/prod.env", ".tylluan-token", "id_rsa", ".ssh/config",
        "claves/identity.key", "secrets.yaml", ".aws/credentials", "clave.txt",
    ] {
        assert!(!listed.iter().any(|p| p == rel), "{rel} no debe listarse: {listed:?}");
        let err = lab.store.read(id, rel, 1, 100);
        assert!(err.is_err(), "{rel} no debe leerse: {err:?}");
    }
    let hits = lab.store.search("zanahoria", None, 50).unwrap();
    assert_eq!(hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(), vec!["app.py"]);
    for q in [secreto, "abcd1234efgh5678"] {
        assert!(lab.store.search(q, None, 50).unwrap().is_empty(), "un secreto quedo indexado");
    }
    let code = lab.store.read(id, "app.py", 1, 10).unwrap().text;
    assert!(!code.contains("abcd1234efgh5678"), "{code}");
    assert!(lab.store.folders().unwrap()[0].excluded_secrets >= 6);
}

#[test]
fn no_se_sale_de_la_carpeta() {
    let lab = lab();
    let id = add(&lab);
    let outside = lab.folder.parent().unwrap().join("fuera.txt");
    std::fs::write(&outside, "fuera").unwrap();
    for rel in ["../fuera.txt", outside.to_str().unwrap(), "src/../../fuera.txt", "notas.md::$DATA", ""] {
        assert!(lab.store.read(id, rel, 1, 10).is_err(), "{rel}");
    }
}

/// Enlace a una carpeta de fuera: unión en Windows (no pide privilegios).
fn link_dir(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn un_enlace_a_fuera_ni_se_indexa_ni_se_lee() {
    let lab = lab();
    let outside = lab.folder.parent().unwrap().join("ajeno");
    write(&outside, "diario.txt", "topillo ajeno");
    link_dir(&outside, &lab.folder.join("atajo"));
    let id = add(&lab);
    assert!(lab.store.search("topillo", None, 10).unwrap().is_empty());
    let listed = lab.store.list(id, "atajo", 10, 0).unwrap();
    assert!(listed.is_empty(), "no se recorre el enlace: {listed:?}");
    assert!(lab.store.read(id, "atajo/diario.txt", 1, 10).is_err());
}

#[test]
fn los_datos_de_tylluan_quedan_fuera_aunque_esten_dentro_de_la_carpeta() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("instalacion/data");
    let store = VaultStore::open(&data).unwrap();
    write(tmp.path(), "instalacion/data/journal.txt", "erizo interno");
    write(tmp.path(), "instalacion/leeme.txt", "erizo publico");
    assert!(store.add_folder(data.to_str().unwrap()).is_err());
    let id = store.add_folder(tmp.path().join("instalacion").to_str().unwrap()).unwrap().id;
    store.scan(id, &Fake, false).unwrap();
    let hits = store.search("erizo", None, 10).unwrap();
    assert_eq!(hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(), vec!["leeme.txt"]);
    assert!(store.read(id, "data/journal.txt", 1, 10).is_err());
}

#[test]
fn el_indice_sigue_al_disco() {
    let lab = lab();
    let id = add(&lab);
    write(&lab.folder, "notas.md", "ahora habla de murcielagos, con mas texto que antes\n");
    std::fs::remove_file(lab.folder.join("datos.csv")).unwrap();
    let report = lab.store.scan(id, &Fake, false).unwrap();
    assert_eq!((report.indexed, report.removed, report.unchanged), (1, 1, 3));
    assert!(lab.store.search("buho", None, 10).unwrap().is_empty());
    assert!(lab.store.search("carabo", None, 10).unwrap().is_empty());
    assert_eq!(lab.store.search("murcielagos", None, 10).unwrap().len(), 1);
    assert_eq!(index_rows(&lab.store), (4, 4));
    // Sin modelo se reintenta solo cuando se pide.
    assert_eq!(lab.store.scan(id, &Fake, true).unwrap().indexed, 1);
}

#[test]
fn carpeta_desaparecida_avisa_y_conserva_el_indice() {
    let lab = lab();
    let id = add(&lab);
    std::fs::rename(&lab.folder, lab.folder.with_extension("movida")).unwrap();
    lab.store.scan(id, &Fake, false).unwrap();
    let folder = &lab.store.folders().unwrap()[0];
    assert_eq!(folder.files, 5);
    assert!(folder.notice.as_deref().unwrap().contains("no está disponible"));
    assert!(lab.store.read(id, "notas.md", 1, 10).is_err());
}

#[test]
fn rutas_que_no_se_admiten() {
    let lab = lab();
    write(&lab.folder, ".ssh/config", "x");
    for bad in ["relativa/carpeta", "", lab.folder.join("notas.md").to_str().unwrap(),
        lab.folder.join(".ssh").to_str().unwrap()] {
        assert!(lab.store.add_folder(bad).is_err(), "{bad}");
    }
    let root = if cfg!(windows) { "C:\\" } else { "/" };
    assert!(lab.store.add_folder(root).is_err());
    let first = lab.store.add_folder(lab.folder.to_str().unwrap()).unwrap().id;
    assert_eq!(lab.store.add_folder(lab.folder.to_str().unwrap()).unwrap().id, first);
}

#[test]
fn respuesta_del_extractor() {
    use extract::parse_reply;
    assert_eq!(parse_reply("ruido\n{\"text\":\"hola\"}\n").unwrap(), Extracted::Text("hola".into()));
    assert_eq!(parse_reply("{\"missing\":\"falta X\"}").unwrap(), Extracted::NameOnly("falta X".into()));
    assert!(parse_reply("").is_err());
}

/// El extractor real contra el Python de la máquina, sin modelos: el audio
/// queda por nombre y dice qué falta.
#[test]
fn extractor_python_real_sin_modelo_avisa() {
    let tmp = tempfile::tempdir().unwrap();
    let audio = tmp.path().join("voz.wav");
    std::fs::write(&audio, b"RIFF").unwrap();
    let extractor = PythonExtractor {
        python: if cfg!(windows) { "python".into() } else { "python3".into() },
        install_root: None,
        models_dir: tmp.path().join("models"),
    };
    let Extracted::NameOnly(note) = extractor.media(&audio, Kind::Audio) else {
        panic!("sin modelo no puede haber texto")
    };
    assert!(note.contains("falta"), "{note}");
}
