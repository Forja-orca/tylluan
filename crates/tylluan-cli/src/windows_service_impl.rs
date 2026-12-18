//! Bloque 6 (Windows): servicio con `windows-service` (MIT-OR-Apache).
//! Solo se compila en Windows; se ejercita en el job CI Windows declarado
//! (sin VM Windows local: límite escrito, no vendido como probado en VM).
//!
//! Interruptores del operador: instalar/desinstalar solo con orden explícita
//! (`tylluan service install|uninstall`, requiere consola de administrador y
//! se dice en llano si falta). Reinstalar si ya existe no toca nada
//! (idempotente); para cambiar opciones, desinstalar e instalar.

#![cfg(windows)]

use anyhow::{Context, Result};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

pub const SERVICE_NAME: &str = "tylluan";

fn service_info(exe: PathBuf, extra_args: &[String]) -> ServiceInfo {
    let mut launch_arguments = vec![OsString::from("service"), OsString::from("run")];
    launch_arguments.extend(extra_args.iter().map(OsString::from));
    ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from("TylluanNexus kernel"),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments,
        dependencies: vec![],
        account_name: None, // LocalSystem; el operador puede cambiarlo en services.msc
        account_password: None,
    }
}

/// Instala el servicio. Idempotente: si ya existe, no lo toca.
pub fn install(exe: PathBuf, extra_args: &[String], start_now: bool) -> Result<String> {
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .context(
        "no se pudo hablar con el gestor de servicios de Windows. \
         Instalar un servicio requiere consola de administrador: \
         abre PowerShell como administrador y repite la orden.",
    )?;
    if let Ok(existing) = manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS) {
        let status = existing.query_status().ok();
        return Ok(format!(
            "el servicio '{SERVICE_NAME}' ya existe (estado: {:?}); no se tocó nada. \
             Para cambiar opciones: `tylluan service uninstall` y luego `install`.",
            status.map(|s| s.current_state)
        ));
    }
    let info = service_info(exe, extra_args);
    let service = manager
        .create_service(
            &info,
            ServiceAccess::QUERY_STATUS | ServiceAccess::START,
        )
        .context("no se pudo crear el servicio (¿consola de administrador?)")?;
    if start_now {
        service
            .start::<OsString>(&[])
            .context("servicio creado pero no arrancó; revisa el Visor de eventos")?;
        Ok(format!("servicio '{SERVICE_NAME}' instalado y arrancado"))
    } else {
        Ok(format!(
            "servicio '{SERVICE_NAME}' instalado (arrancará con Windows; \
             arráncalo ahora con `sc start {SERVICE_NAME}` si quieres)"
        ))
    }
}

pub fn uninstall() -> Result<String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context("no se pudo hablar con el gestor de servicios (¿administrador?)")?;
    match manager.open_service(
        SERVICE_NAME,
        ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
    ) {
        Ok(service) => {
            let _ = service.stop();
            service.delete().context("no se pudo borrar el servicio")?;
            Ok(format!("servicio '{SERVICE_NAME}' retirado"))
        }
        Err(_) => Ok(format!("el servicio '{SERVICE_NAME}' no existía; nada que retirar")),
    }
}

pub fn status() -> Result<String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .context("no se pudo hablar con el gestor de servicios")?;
    match manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS) {
        Ok(service) => {
            let status = service.query_status().context("no se pudo consultar el estado")?;
            Ok(format!("servicio '{SERVICE_NAME}': {:?}", status.current_state))
        }
        Err(_) => Ok(format!(
            "servicio '{SERVICE_NAME}' no instalado. Instálalo con `tylluan service install` \
             (consola de administrador) o sigue arrancando a mano con `tylluan start`."
        )),
    }
}

define_windows_service!(ffi_service_main, service_main);

/// Punto de entrada cuando Windows lanza el binario como servicio
/// (`tylluan service run`). Bloquea hasta que el servicio se para.
pub fn run() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .context("no se pudo registrar como servicio de Windows (¿lanzado a mano? usa `tylluan start`)")?;
    Ok(())
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(error) = run_service() {
        eprintln!("tylluan service: {error:#}");
    }
}

fn run_service() -> Result<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let event_handler = move |control| -> ServiceControlHandlerResult {
        match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };
    let status_handle = service_control_handler::register(SERVICE_NAME, event_handler)
        .context("no se pudo registrar el manejador de control del servicio")?;

    let set_status = |state: ServiceState| {
        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(10),
            process_id: None,
        });
    };

    // El kernel corre como hijo `tylluan-cli start --headless`: mismo camino
    // que el arranque manual del operador, sin duplicar lógica de arranque.
    let exe = std::env::current_exe().context("no se pudo localizar el propio binario")?;
    let mut child = std::process::Command::new(&exe)
        .args(["start", "--headless"])
        .spawn()
        .context("no se pudo arrancar el kernel como hijo del servicio")?;

    set_status(ServiceState::Running);
    let _ = stop_rx.recv();
    set_status(ServiceState::StopPending);
    let _ = child.kill();
    let _ = child.wait();
    set_status(ServiceState::Stopped);
    Ok(())
}
