//! Argumentos de `docker run` para el sandbox de guilds.
//!
//! Construye, de forma pura y sin tocar el entorno del host, el vector de
//! argumentos que `guild_process` pasa al motor de contenedores (Docker
//! Desktop o Docker Engine sobre una distro WSL propia).
//!
//! Todo el blindaje vive aquí: `guild_process.rs` no duplica lógica.

use crate::config::SandboxConfig;

/// Caracteres/secuencias prohibidas en cualquier argumento de
/// `sandbox.docker_command` (inyección por shell).
const PROHIBIDOS: &[&str] = &[";", "&", "|", "`", "$("];

/// Valida `sandbox.docker_command` al cargar la configuración.
///
/// Reglas:
/// - Ningún argumento puede contener `;`, `&`, `|`, `` ` `` ni `$(`.
/// - Si el primer elemento es `wsl.exe`, el valor tras `--distribution` debe
///   casar `^tylluan-[a-z0-9-]{1,32}$`.
///
/// Devuelve `Err` con un mensaje claro cuando no valida. El llamador
/// (`load_sandbox_config`) debe tratar eso como "sandbox no disponible" y
/// registrar un error, sin caer nunca al host en silencio.
pub fn validate_docker_command(cmd: &[String]) -> Result<(), String> {
    if cmd.is_empty() {
        return Err("docker_command está vacío: debe contener al menos el ejecutable".to_string());
    }

    for arg in cmd {
        for prohibido in PROHIBIDOS {
            if arg.contains(prohibido) {
                return Err(format!(
                    "docker_command contiene caracteres prohibidos ({prohibido:?}) en el argumento: {arg:?}"
                ));
            }
        }
    }

    if cmd[0] == "wsl.exe" {
        let mut distro: Option<&String> = None;
        let mut resto = cmd.iter().skip(1);
        while let Some(arg) = resto.next() {
            if arg == "--distribution" {
                distro = resto.next();
                break;
            }
        }
        let distro = distro.ok_or_else(|| {
            "wsl.exe como docker_command requiere --distribution <nombre>".to_string()
        })?;
        if !distro_valida(distro.as_str()) {
            return Err(format!(
                "distro WSL no válida: {distro:?} (debe casar {{^tylluan-[a-z0-9-]{{1,32}}$}})"
            ));
        }
    }

    Ok(())
}

/// Comprueba que `d` cumple `^tylluan-[a-z0-9-]{1,32}$` sin depender de
/// el crate `regex`.
fn distro_valida(d: &str) -> bool {
    let resto = match d.strip_prefix("tylluan-") {
        Some(r) => r,
        None => return false,
    };
    !resto.is_empty() && resto.len() <= 32 && resto.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-'))
}

/// Construye los argumentos de `docker run ...` para un guild en sandbox.
///
/// Devuelve el vector que va **después** del ejecutable y de los argumentos
/// fijos de `sandbox.docker_command` (por tanto empieza con `"run"`).
///
/// Ninguna variable de entorno del host se transmite: solo las tres
/// necesarias para lanzar el guild (PYTHONPATH, PYTHONUNBUFFERED,
/// TYLLUAN_ROOT), todas apuntando a `/workspace` dentro del contenedor.
pub fn docker_run_args(sb: &SandboxConfig, workspace: &str, module_path: &str) -> Vec<String> {
    let mut args: Vec<String> = Vec::with_capacity(32);

    args.push("run".to_string());
    args.push("--rm".to_string());

    // Red: bridge si el perfil lo permite, none en caso contrario.
    args.push("--network".to_string());
    args.push(if sb.network { "bridge".to_string() } else { "none".to_string() });

    // Memoria.
    args.push("--memory".to_string());
    args.push(sb.memory.clone());

    // ── Blindaje (NOD-A) ──────────────────────────────────────────
    args.push("--cap-drop".to_string());
    args.push("ALL".to_string());

    args.push("--security-opt".to_string());
    args.push("no-new-privileges".to_string());

    args.push("--read-only".to_string());

    args.push("--tmpfs".to_string());
    args.push("/tmp:rw,noexec,nosuid,size=64m".to_string());

    // Usuario sin privilegios (configurable; vacío = sin --user).
    if !sb.user.is_empty() {
        args.push("--user".to_string());
        args.push(sb.user.clone());
    }

    // CPU y límite de procesos (configurables con valores por defecto).
    args.push("--cpus".to_string());
    args.push(sb.cpus.clone());

    args.push("--pids-limit".to_string());
    args.push(sb.pids_limit.to_string());
    // ────────────────────────────────────────────────────────────────

    // Volumen de trabajo de solo lectura y directorio de trabajo.
    args.push("-v".to_string());
    args.push(format!("{workspace}:/workspace:ro"));
    args.push("-w".to_string());
    args.push("/workspace".to_string());

    // Las únicas tres variables de entorno que entran al contenedor.
    args.push("-e".to_string());
    args.push("PYTHONPATH=/workspace".to_string());
    args.push("-e".to_string());
    args.push("PYTHONUNBUFFERED=1".to_string());
    args.push("-e".to_string());
    args.push("TYLLUAN_ROOT=/workspace".to_string());

    // Imagen y comando de entrada del guild.
    args.push(sb.image.clone());
    args.push("python".to_string());
    args.push("-m".to_string());
    args.push(module_path.to_string());

    args
}

/// NOD-A: where a guild runs. Sandbox OFF (the default) keeps the host path as before;
/// sandbox ON with a valid config uses Docker; sandbox ON with an invalid config refuses (fail-closed).
#[derive(Debug, PartialEq, Eq)]
pub enum Lanzamiento {
    Host,
    Docker,
    Rechazar,
}

pub fn decidir_lanzamiento(should_docker: bool, sandbox_enabled: bool, config_valida: bool) -> Lanzamiento {
    if !(should_docker && sandbox_enabled) {
        return Lanzamiento::Host;
    }
    if config_valida { Lanzamiento::Docker } else { Lanzamiento::Rechazar }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SandboxConfig;

    fn sb() -> SandboxConfig {
        SandboxConfig::default()
    }

    #[test]
    fn args_contienen_cap_drop_all() {
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        assert!(args.iter().any(|a| a == "--cap-drop"), "falta --cap-drop: {args:?}");
        assert!(args.iter().any(|a| a == "ALL"), "falta ALL: {args:?}");
    }

    #[test]
    fn args_contienen_security_opt_no_new_privileges() {
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        assert!(
            args.windows(2).any(|w| w[0] == "--security-opt" && w[1] == "no-new-privileges"),
            "falta --security-opt no-new-privileges: {args:?}"
        );
    }

    #[test]
    fn args_contienen_read_only() {
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        assert!(args.iter().any(|a| a == "--read-only"), "falta --read-only: {args:?}");
    }

    #[test]
    fn args_contienen_tmpfs_blindado() {
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        assert!(
            args.windows(2).any(|w| w[0] == "--tmpfs" && w[1] == "/tmp:rw,noexec,nosuid,size=64m"),
            "falta --tmpfs blindado: {args:?}"
        );
    }

    #[test]
    fn args_contienen_user_por_defecto() {
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        assert!(
            args.windows(2).any(|w| w[0] == "--user" && w[1] == "1000:1000"),
            "falta --user 1000:1000: {args:?}"
        );
    }

    #[test]
    fn args_contienen_cpus_por_defecto() {
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        assert!(
            args.windows(2).any(|w| w[0] == "--cpus" && w[1] == "2"),
            "falta --cpus 2: {args:?}"
        );
    }

    #[test]
    fn args_contienen_pids_limit_por_defecto() {
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        assert!(
            args.windows(2).any(|w| w[0] == "--pids-limit" && w[1] == "256"),
            "falta --pids-limit 256: {args:?}"
        );
    }

    #[test]
    fn args_no_traen_variables_del_host() {
        // D5028: env mutations take the global test lock and restore the previous values.
        let _g = crate::test_env::serial();
        let antes: Vec<(&str, Option<String>)> = ["TYLLUAN_TOKEN", "OPENAI_API_KEY"]
            .iter()
            .map(|k| (*k, std::env::var(k).ok()))
            .collect();
        unsafe {
            std::env::set_var("TYLLUAN_TOKEN", "x");
            std::env::set_var("OPENAI_API_KEY", "y");
        }
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        for (k, v) in &antes {
            unsafe {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
        let joined = args.join(" ");
        assert!(
            !joined.contains("TYLLUAN_TOKEN") && !joined.contains("OPENAI_API_KEY"),
            "variables del host filtradas al contenedor: {args:?}"
        );
        assert!(
            args.iter().all(|a| !a.contains("TYLLUAN_*TOKEN*")),
            "se encontró un patrón TYLLUAN_*TOKEN*: {args:?}"
        );
    }

    #[test]
    fn args_incluyen_tres_variables_permitidas() {
        let args = docker_run_args(&sb(), "/tmp/ws", "guilds.core.memoria");
        assert!(args.iter().any(|a| a == "PYTHONPATH=/workspace"));
        assert!(args.iter().any(|a| a == "PYTHONUNBUFFERED=1"));
        assert!(args.iter().any(|a| a == "TYLLUAN_ROOT=/workspace"));
    }

    #[test]
    fn usuario_vacio_sin_user() {
        let mut sb = sb();
        sb.user = String::new();
        let args = docker_run_args(&sb, "/tmp/ws", "guilds.core.memoria");
        assert!(!args.iter().any(|a| a == "--user"), "no debe haber --user con usuario vacío: {args:?}");
    }

    // ── validate_docker_command ───────────────────────────────────

    #[test]
    fn docker_plano_valida() {
        assert!(validate_docker_command(&["docker".to_string()]).is_ok());
    }

    #[test]
    fn wsl_con_distro_valida_pasa() {
        let cmd = vec![
            "wsl.exe".to_string(),
            "--distribution".to_string(),
            "tylluan-sandbox".to_string(),
            "--user".to_string(),
            "root".to_string(),
            "--exec".to_string(),
            "docker".to_string(),
        ];
        assert!(validate_docker_command(&cmd).is_ok(), "{cmd:?}");
    }

    #[test]
    fn wsl_con_distro_tylluan_sandbox_punto_y_coma_no_valida() {
        let cmd = vec![
            "wsl.exe".to_string(),
            "--distribution".to_string(),
            "tylluan-sandbox;rm".to_string(),
        ];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn wsl_con_distro_otra_no_valida() {
        let cmd = vec![
            "wsl.exe".to_string(),
            "--distribution".to_string(),
            "otra-distro".to_string(),
        ];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn wsl_con_argumento_dollar_paren_no_valida() {
        let cmd = vec![
            "wsl.exe".to_string(),
            "--distribution".to_string(),
            "tylluan-sandbox".to_string(),
            "$(rm -rf /)".to_string(),
        ];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn wsl_sin_distro_no_valida() {
        let cmd = vec!["wsl.exe".to_string(), "--exec".to_string(), "docker".to_string()];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn comando_con_punto_y_coma_no_valida() {
        let cmd = vec!["docker".to_string(), "run;rm".to_string()];
        assert!(validate_docker_command(&cmd).is_err(), "{cmd:?}");
    }

    #[test]
    fn comando_vacio_no_valida() {
        assert!(validate_docker_command(&[]).is_err());
    }

    // NOD-A (TL): the default install has the sandbox OFF; bash/code must keep running on the host.
    #[test]
    fn nod_a_sandbox_apagado_va_al_host_aunque_el_perfil_pida_docker() {
        assert_eq!(decidir_lanzamiento(true, false, false), Lanzamiento::Host);
        assert_eq!(decidir_lanzamiento(true, false, true), Lanzamiento::Host);
    }

    #[test]
    fn nod_a_sandbox_encendido_y_valido_usa_docker() {
        assert_eq!(decidir_lanzamiento(true, true, true), Lanzamiento::Docker);
    }

    #[test]
    fn nod_a_sandbox_encendido_e_invalido_se_niega() {
        assert_eq!(decidir_lanzamiento(true, true, false), Lanzamiento::Rechazar);
    }

    #[test]
    fn nod_a_perfil_sin_docker_va_al_host() {
        assert_eq!(decidir_lanzamiento(false, true, false), Lanzamiento::Host);
    }
}
