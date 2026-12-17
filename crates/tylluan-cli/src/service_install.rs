//! Oleada2-C bloque 6: instalador idempotente de servicio.
//! Linux: unidad systemd de usuario (o de sistema si el operador lo pide).
//! Windows: servicio vía `windows-service` (MIT-OR-Apache), solo compilado
//! en Windows y ejercitado en CI Windows (declarado: sin VM Windows local).
//!
//! Puertas e interruptores del operador:
//! - Nada se instala solo: hace falta la orden explícita `tylluan service
//!   install`. `--dry-run` muestra qué se escribiría sin tocar nada.
//! - Alcance: `--scope user` (default, sin admin) o `--scope system`
//!   (decisión del operador; requiere permisos y se dice en llano si faltan).
//! - Idempotente: reinstalar con la misma configuración no cambia el fichero
//!   ni reinicia nada; si la unidad difiere, se guarda copia `.bak` antes.
//! - `tylluan service uninstall` retira solo lo que instalamos.
//! - Endurecimiento systemd configurable: `--no-hardening` si el operador
//!   necesita, p. ej., escribir fuera de su carpeta (default seguro pero
//!   no jaula: el uso normal dentro de ~/.tylluan funciona tal cual).

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    User,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    pub name: String,
    /// Ruta absoluta al binario tylluan-cli.
    pub exe: PathBuf,
    /// Carpeta de trabajo / datos (WorkingDirectory).
    pub workdir: PathBuf,
    pub scope: Scope,
    /// Endurecimiento systemd (default true; interruptor --no-hardening).
    pub hardening: bool,
    /// Argumentos extra del operador para `start` (p. ej. --port 47005).
    pub extra_args: Vec<String>,
}

impl ServiceConfig {
    pub fn unit_filename(&self) -> String {
        format!("{}.service", self.name)
    }
}

/// Genera la unidad systemd. Función pura: el test la fija y la simulación
/// de VM nueva la escribe en un HOME temporal y la valida.
pub fn systemd_unit(cfg: &ServiceConfig) -> String {
    let mut exec = format!("{} start --headless", cfg.exe.display());
    for arg in &cfg.extra_args {
        exec.push(' ');
        exec.push_str(arg);
    }
    let wanted_by = match cfg.scope {
        Scope::User => "default.target",
        Scope::System => "multi-user.target",
    };
    let hardening = if cfg.hardening {
        format!(
            "NoNewPrivileges=true\nPrivateTmp=true\nProtectSystem=full\n\
             ProtectHome=read-only\nReadWritePaths={}\n",
            cfg.workdir.display()
        )
    } else {
        "# Endurecimiento desactivado por el operador (--no-hardening)\n".to_string()
    };
    format!(
        "# Tylluan — generado por `tylluan service install` (idempotente).\n\
         # Para cambiarlo: vuelve a ejecutar el instalador con tus opciones\n\
         # o edita este fichero; el instalador guarda .bak si difiere.\n\
         [Unit]\n\
         Description=TylluanNexus kernel (solo loopback por defecto)\n\
         After=network.target\n\n\
         [Service]\n\
         Type=simple\n\
         WorkingDirectory={workdir}\n\
         ExecStart={exec}\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         {hardening}\n\
         [Install]\n\
         WantedBy={wanted_by}\n",
        workdir = cfg.workdir.display()
    )
}

/// Dónde vive la unidad según alcance. `home` inyectable para ensayar en
/// una VM/HOME temporal sin tocar el sistema real.
pub fn unit_dir(scope: Scope, home: &Path) -> PathBuf {
    match scope {
        Scope::User => home.join(".config/systemd/user"),
        Scope::System => PathBuf::from("/etc/systemd/system"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Fichero creado.
    Created(PathBuf),
    /// Ya estaba idéntico: no se tocó nada (idempotencia).
    Unchanged(PathBuf),
    /// Difiería: copia .bak guardada y fichero actualizado.
    Updated(PathBuf),
    /// Dry-run: esto se escribiría, sin tocar disco.
    DryRun(PathBuf, String),
}

/// Escribe la unidad de forma idempotente. No llama a systemctl: eso lo hace
/// el comando tras escribir (y en la simulación se sustituye por un registro).
pub fn install_unit(cfg: &ServiceConfig, home: &Path, dry_run: bool) -> Result<InstallOutcome> {
    let dir = unit_dir(cfg.scope, home);
    let path = dir.join(cfg.unit_filename());
    let content = systemd_unit(cfg);
    if dry_run {
        return Ok(InstallOutcome::DryRun(path, content));
    }
    std::fs::create_dir_all(&dir).with_context(|| {
        format!(
            "no se pudo crear {} (¿permisos? para --scope system hace falta sudo)",
            dir.display()
        )
    })?;
    match std::fs::read_to_string(&path) {
        Ok(existing) if existing == content => Ok(InstallOutcome::Unchanged(path)),
        Ok(existing) => {
            let bak = path.with_extension("service.bak");
            std::fs::write(&bak, existing)
                .with_context(|| format!("no se pudo guardar la copia {}", bak.display()))?;
            write_atomic(&path, &content)?;
            Ok(InstallOutcome::Updated(path))
        }
        Err(_) => {
            write_atomic(&path, &content)?;
            Ok(InstallOutcome::Created(path))
        }
    }
}

pub fn uninstall_unit(cfg: &ServiceConfig, home: &Path) -> Result<bool> {
    let path = unit_dir(cfg.scope, home).join(cfg.unit_filename());
    if path.exists() {
        std::fs::remove_file(&path)
            .with_context(|| format!("no se pudo retirar {}", path.display()))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn write_atomic(path: &Path, content: &str) -> Result<()> {
    let tmp = path.with_extension("service.tmp");
    std::fs::write(&tmp, content)
        .with_context(|| format!("no se pudo escribir {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("no se pudo instalar {}", path.display()))?;
    Ok(())
}

/// Comandos systemctl que el instalador ejecuta tras escribir (Linux).
/// Separados como datos para poder ensayarlos sin systemd real.
pub fn systemctl_commands(scope: Scope, name: &str, action: &str) -> Vec<Vec<String>> {
    let mut base = vec!["systemctl".to_string()];
    if scope == Scope::User {
        base.push("--user".to_string());
    }
    let unit = format!("{name}.service");
    match action {
        "install" => vec![
            [base.clone(), vec!["daemon-reload".into()]].concat(),
            [base, vec!["enable".into(), "--now".into(), unit]].concat(),
        ],
        "uninstall" => vec![
            [base.clone(), vec!["disable".into(), "--now".into(), unit]].concat(),
            [base, vec!["daemon-reload".into()]].concat(),
        ],
        "status" => vec![[base, vec!["status".into(), unit, "--no-pager".into()]].concat()],
        _ => vec![],
    }
}

pub fn run_systemctl(scope: Scope, name: &str, action: &str) -> Result<()> {
    for cmd in systemctl_commands(scope, name, action) {
        let status = std::process::Command::new(&cmd[0])
            .args(&cmd[1..])
            .status()
            .with_context(|| format!("no se pudo ejecutar {}", cmd.join(" ")))?;
        if !status.success() {
            anyhow::bail!(
                "`{}` salió con {status}. La unidad quedó escrita; revisa con \
                 `systemctl {} status {name}.service` o reintenta cuando systemd responda.",
                cmd.join(" "),
                if scope == Scope::User { "--user" } else { "" }
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(home: &Path) -> ServiceConfig {
        ServiceConfig {
            name: "tylluan".into(),
            exe: home.join(".tylluan/bin/tylluan-cli"),
            workdir: home.join(".tylluan"),
            scope: Scope::User,
            hardening: true,
            extra_args: vec![],
        }
    }

    #[test]
    fn instalacion_idempotente_en_home_nuevo() {
        // Simulación honesta de VM nueva: HOME temporal vacío, sin systemd.
        let home = tempfile::tempdir().unwrap();
        let c = cfg(home.path());
        let first = install_unit(&c, home.path(), false).unwrap();
        assert!(matches!(first, InstallOutcome::Created(_)));
        let path = unit_dir(Scope::User, home.path()).join("tylluan.service");
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("ExecStart="));
        assert!(content.contains("start --headless"));
        assert!(content.contains("Restart=on-failure"));
        assert!(content.contains("WantedBy=default.target"));
        // Segunda vez: idéntico, no se toca.
        let second = install_unit(&c, home.path(), false).unwrap();
        assert!(matches!(second, InstallOutcome::Unchanged(_)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        // Desinstalar retira solo lo nuestro; repetir no falla.
        assert!(uninstall_unit(&c, home.path()).unwrap());
        assert!(!uninstall_unit(&c, home.path()).unwrap());
    }

    #[test]
    fn cambio_del_operador_actualiza_con_copia() {
        let home = tempfile::tempdir().unwrap();
        let mut c = cfg(home.path());
        install_unit(&c, home.path(), false).unwrap();
        // El operador cambia el puerto: se actualiza y queda .bak.
        c.extra_args = vec!["--port".into(), "47005".into()];
        let outcome = install_unit(&c, home.path(), false).unwrap();
        assert!(matches!(outcome, InstallOutcome::Updated(_)));
        let dir = unit_dir(Scope::User, home.path());
        assert!(dir.join("tylluan.service.bak").exists());
        assert!(
            std::fs::read_to_string(dir.join("tylluan.service"))
                .unwrap()
                .contains("--port 47005")
        );
    }

    #[test]
    fn operador_puede_quitar_endurecimiento_y_usar_system() {
        let home = tempfile::tempdir().unwrap();
        let mut c = cfg(home.path());
        c.hardening = false;
        let unit = systemd_unit(&c);
        assert!(!unit.contains("ProtectSystem=full"));
        assert!(unit.contains("--no-hardening"));
        c.scope = Scope::System;
        c.hardening = true;
        let unit = systemd_unit(&c);
        assert!(unit.contains("WantedBy=multi-user.target"));
        assert_eq!(unit_dir(Scope::System, home.path()), PathBuf::from("/etc/systemd/system"));
    }

    #[test]
    fn dry_run_no_toca_disco() {
        let home = tempfile::tempdir().unwrap();
        let c = cfg(home.path());
        let outcome = install_unit(&c, home.path(), true).unwrap();
        assert!(matches!(outcome, InstallOutcome::DryRun(_, _)));
        assert!(!unit_dir(Scope::User, home.path()).exists());
    }

    #[test]
    fn comandos_systemctl_segun_alcance() {
        let user = systemctl_commands(Scope::User, "tylluan", "install");
        assert_eq!(user[0], vec!["systemctl", "--user", "daemon-reload"]);
        assert_eq!(user[1], vec!["systemctl", "--user", "enable", "--now", "tylluan.service"]);
        let system = systemctl_commands(Scope::System, "tylluan", "uninstall");
        assert_eq!(system[0], vec!["systemctl", "disable", "--now", "tylluan.service"]);
    }
}
