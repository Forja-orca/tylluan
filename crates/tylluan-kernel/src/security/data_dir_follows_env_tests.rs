// ─── D4979: los ficheros de datos siguen al DATA_DIR, no al cwd ────────────────
// H-20261119-JOURNAL-DB-CWD / P1 DOS-INSTANCIAS: una instancia con
// `TYLLUAN_DATA_DIR` propio seguía escribiendo `data/outputs` y
// `data/scheduler_confusion.db` **en el directorio desde el que arrancase**, así que
// dos kernels en la misma máquina se pisaban (medido: el `data/` del cwd aparecía con
// `dht_peers.json`, D4978, y sin arreglar también con estos).
//
// Tests de comportamiento: si alguien vuelve a poner un literal relativo al cwd, el
// path deja de empezar por el DATA_DIR y esto se pone rojo.
#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    // D4984: la cerradura es COMPARTIDA con el resto de tests que mutan entorno
    // (antes cada módulo tenía la suya y no se excluían).

    fn con_data_dir<T>(dir: &str, f: impl FnOnce() -> T) -> T {
        let _guard = crate::test_env::serial();
        let previo = std::env::var("TYLLUAN_DATA_DIR").ok();
        unsafe { std::env::set_var("TYLLUAN_DATA_DIR", dir) };
        let salida = f();
        match previo {
            Some(p) => unsafe { std::env::set_var("TYLLUAN_DATA_DIR", p) },
            None => unsafe { std::env::remove_var("TYLLUAN_DATA_DIR") },
        }
        salida
    }

    fn sin_data_dir<T>(f: impl FnOnce() -> T) -> T {
        let _guard = crate::test_env::serial();
        let previo = std::env::var("TYLLUAN_DATA_DIR").ok();
        unsafe { std::env::remove_var("TYLLUAN_DATA_DIR") };
        let salida = f();
        match previo {
            Some(p) => unsafe { std::env::set_var("TYLLUAN_DATA_DIR", p) },
            None => unsafe { std::env::remove_var("TYLLUAN_DATA_DIR") },
        }
        salida
    }

    #[test]
    fn outputs_root_sigue_al_data_dir() {
        let root = con_data_dir("D:/tmp/instancia-a", crate::registry::outputs::outputs_root);
        assert_eq!(root, PathBuf::from("D:/tmp/instancia-a/outputs"));
    }

    #[test]
    fn scheduler_confusion_sigue_al_data_dir() {
        let p = con_data_dir("D:/tmp/instancia-b", || {
            unsafe { std::env::remove_var("TYLLUAN_CONFUSION_DB") };
            crate::router::scheduler::confusion::confusion_db_path()
        });
        assert_eq!(p, PathBuf::from("D:/tmp/instancia-b/scheduler_confusion.db"));
    }

    /// El primitivo compartido también (es lo que usan journal/contracts/peers…).
    #[test]
    fn data_file_sigue_al_data_dir() {
        let p = con_data_dir("D:/tmp/instancia-c", || {
            crate::config::data_file("audit.db")
        });
        assert_eq!(p, PathBuf::from("D:/tmp/instancia-c/audit.db"));
    }

    /// Control: sin `TYLLUAN_DATA_DIR` todo queda exactamente como antes
    /// (`./data/...`), que es lo que producción usa hoy — el cambio no toca a nadie
    /// que no aísle su instancia.
    #[test]
    fn sin_data_dir_el_default_historico_no_cambia() {
        let root = sin_data_dir(crate::registry::outputs::outputs_root);
        assert_eq!(root, PathBuf::from("./data/outputs"));
        let p = sin_data_dir(|| {
            unsafe { std::env::remove_var("TYLLUAN_CONFUSION_DB") };
            crate::router::scheduler::confusion::confusion_db_path()
        });
        assert_eq!(p, PathBuf::from("./data/scheduler_confusion.db"));
    }

    /// AISLAMIENTO (TL 27-dic): con carpeta de datos propia, logs, token
    /// maestro y auditoría derivan de ella; nada se escribe fuera.
    #[test]
    fn aislamiento_logs_token_y_audit_siguen_al_data_dir_propio() {
        let (logs, token, audit) = con_data_dir("/tmp/instancia-aislada", || {
            (
                crate::config::logs_dir(),
                crate::config::master_token_path(),
                crate::config::LoggingConfig::default().audit_dir,
            )
        });
        assert_eq!(logs, PathBuf::from("/tmp/instancia-aislada/logs"));
        assert_eq!(token, PathBuf::from("/tmp/instancia-aislada/.tylluan-token"));
        assert_eq!(PathBuf::from(audit), PathBuf::from("/tmp/instancia-aislada/audit"));
    }

    /// Revisión de seguridad 28-dic: solo el `data/` de la propia instalación
    /// conserva el estado histórico; cualquier otra carpeta queda aislada,
    /// aunque ya tenga bases copiadas.
    #[test]
    fn actualizar_conserva_el_estado_historico_y_una_carpeta_nueva_no_lo_toma() {
        use crate::config::legacy_if_upgrading;
        let raiz = tempfile::tempdir().expect("raiz");
        let datos = raiz.path().join("data");
        let pruebas = raiz.path().join("pruebas");
        std::fs::create_dir_all(&datos).expect("data");
        std::fs::create_dir_all(&pruebas).expect("pruebas");
        std::fs::write(pruebas.join("silva.db"), "x").expect("copia de bases");
        let historico = raiz.path().join("estado");
        let elegir = |dir: &std::path::Path| {
            legacy_if_upgrading(dir.join("estado"), &historico, dir, raiz.path())
        };

        assert_eq!(elegir(&datos), datos.join("estado"), "sin histórico: el propio");
        std::fs::write(&historico, "x").expect("historico");
        assert_eq!(elegir(&datos), historico, "actualización: conserva el histórico");
        assert_eq!(elegir(&pruebas), pruebas.join("estado"), "otra carpeta: nunca");
        std::fs::write(datos.join("estado"), "y").expect("propio");
        assert_eq!(elegir(&datos), datos.join("estado"), "con fichero propio manda el propio");
    }

    /// Control AISLAMIENTO: sin carpeta propia, las ubicaciones históricas
    /// exactas (instalación normal intacta).
    #[test]
    fn aislamiento_sin_data_dir_propio_ubicaciones_historicas() {
        let (logs, token, audit) = sin_data_dir(|| {
            (
                crate::config::logs_dir(),
                crate::config::master_token_path(),
                crate::config::LoggingConfig::default().audit_dir,
            )
        });
        assert_eq!(logs, PathBuf::from("./logs"));
        assert_eq!(token, PathBuf::from(".tylluan-token"));
        assert_eq!(audit, "./data/audit");
    }

    /// AISLAMIENTO: ningún escritor/lector de logs ni del token vuelve al
    /// literal compartido; todos pasan por los helpers de `config`.
    #[test]
    fn aislamiento_sin_literales_compartidos_en_logs_ni_token() {
        let main = include_str!("../main.rs");
        assert!(!main.contains("Path::new(\"./logs\")"), "main: logs literales");
        assert!(main.contains("config::prepare_logs_dir()"), "main: carpeta cerrada antes de los logs");
        for (nombre, src) in [
            ("api_admin", include_str!("../transport/http/api_v1/api_admin.rs")),
            ("api_ops", include_str!("../transport/http/api_v1/api_ops.rs")),
            ("api_diagnosticar", include_str!("../transport/http/api_v1/api_diagnosticar.rs")),
        ] {
            assert!(!src.contains("\"logs/kernel.log\""), "{nombre}: kernel.log literal");
            assert!(!src.contains("\"./logs\""), "{nombre}: ./logs literal");
            assert!(src.contains("config::logs_dir()"), "{nombre}: debe usar logs_dir()");
        }
        let coherence = include_str!("coherence_gate.rs");
        assert!(
            !coherence.contains("read_to_string(\".tylluan-token\")"),
            "coherence_gate: token literal del cwd"
        );
        assert!(coherence.contains("master_token_path()"));
        let config = include_str!("../config.rs");
        // Solo `master_token_path` puede nombrar el histórico del cwd.
        assert_eq!(
            config.matches("Path::new(\".tylluan-token\")").count(),
            1,
            "config: token literal del cwd fuera de master_token_path"
        );
        assert!(config.contains("let token_path = master_token_path();"));
    }
}
