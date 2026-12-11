//! # Auxiliary Service Manager
//!
//! Manages non-MCP background processes (e.g., Browser, Cron runners, Proxies).
//! These services are defined in `tylluan.toml` under the `[services]` section.

use crate::config::ServiceConfig;
use anyhow::{Result, anyhow};
use std::collections::HashMap;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::time::timeout;
use tracing::{info, error, warn, debug};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Represents a running background service.
pub struct RunningService {
    pub name: String,
    pub config: ServiceConfig,
    pub child: Child,
    /// U-DEMANDA (T6581): última vez que un guild trigger lo usó.
    pub last_used: Instant,
}

/// Orchestrates background processes that operate alongside the MCP hub.
pub struct ServiceManager {
    /// Active services keyed by their name.
    services: Arc<RwLock<HashMap<String, RunningService>>>,
}

impl ServiceManager {
    /// Create a new ServiceManager.
    pub fn new() -> Self {
        Self {
            services: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Spawn all services configured as `always_on`.
    pub async fn spawn_configured_services(&self, configs: &HashMap<String, ServiceConfig>) -> Result<()> {
        for (name, config) in configs {
            if config.always_on
                && let Err(e) = self.spawn_service(name, config).await {
                    error!("Failed to spawn auxiliary service '{}': {}", name, e);
                }
        }
        Ok(())
    }

    /// U-DEMANDA (T6581): nombre del servicio on-demand asociado a un guild
    /// (el primero cuyo `triggers` lo contiene y no es always_on). Puro.
    pub fn service_for_guild<'a>(configs: &'a HashMap<String, ServiceConfig>, guild: &str) -> Option<&'a str> {
        configs
            .iter()
            .find(|(_, c)| !c.always_on && c.triggers.iter().any(|g| g == guild))
            .map(|(n, _)| n.as_str())
    }

    /// U-DEMANDA: ¿un servicio on-demand debe parar por inactividad?
    /// Solo si tiene triggers, no es always_on y lleva idle_timeout_secs sin uso.
    pub fn should_idle_stop(cfg: &ServiceConfig, last_used: Instant, now: Instant) -> bool {
        !cfg.always_on
            && !cfg.triggers.is_empty()
            && now.duration_since(last_used) >= Duration::from_secs(cfg.idle_timeout_secs)
    }

    /// U-DEMANDA: arranca (si hace falta) el servicio declarado por el guild y,
    /// si tiene `url`, espera readiness HTTP. Sin `[services]` no hace nada.
    /// El command/args/env salen solo de tylluan.toml (config de arranque).
    pub async fn ensure_for_guild(&self, configs: &HashMap<String, ServiceConfig>, guild: &str) -> Result<()> {
        let Some(name) = Self::service_for_guild(configs, guild) else { return Ok(()) };
        let name = name.to_string();
        if self.services.read().await.contains_key(&name) {
            self.touch(&name).await;
            return Ok(());
        }
        let cfg = configs
            .get(&name)
            .cloned()
            .ok_or_else(|| anyhow!("service '{name}' ya no está en la config"))?;
        self.spawn_service(&name, &cfg).await?;
        self.touch(&name).await;
        if let Some(url) = &cfg.url {
            let ready_ms = cfg.timeout_ms.unwrap_or(60_000);
            self.wait_ready(&name, url, ready_ms).await?;
        }
        Ok(())
    }

    /// Marca uso reciente del servicio (cada dispatch del guild trigger).
    pub async fn touch(&self, name: &str) {
        let mut map = self.services.write().await;
        if let Some(svc) = map.get_mut(name) {
            svc.last_used = Instant::now();
        }
    }

    /// Readiness por HTTP: sondea `url` hasta que responda o se agote el plazo.
    async fn wait_ready(&self, name: &str, url: &str, timeout_ms: u64) -> Result<()> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if !self.services.read().await.contains_key(name) {
                return Err(anyhow!("service '{name}' murió durante el arranque"));
            }
            match client.get(url).send().await {
                Ok(r) if r.status().is_success() => {
                    info!("✅ Service '{name}' ready at {url}");
                    return Ok(());
                }
                Ok(r) => debug!("service '{name}' aún no listo ({} {url})", r.status()),
                Err(e) => debug!("service '{name}' readiness: {e}"),
            }
            if Instant::now() >= deadline {
                return Err(anyhow!("service '{name}' no estuvo listo en {timeout_ms} ms ({url})"));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Spawn a specific service by name.
    pub async fn spawn_service(&self, name: &str, config: &ServiceConfig) -> Result<()> {
        let mut services = self.services.write().await;
        
        if services.contains_key(name) {
            debug!("Service '{}' already running, skipping spawn", name);
            return Ok(());
        }

        let cmd_str = match &config.command {
            Some(c) => c,
            None => {
                if let Some(url) = &config.url {
                    info!("Service '{}' is a remote URL ({}), no process to spawn.", name, url);
                    return Ok(());
                }
                return Err(anyhow!("Service '{name}' has no command or URL"));
            }
        };

        info!("🚀 Spawning auxiliary service '{}': {}", name, cmd_str);

        let mut command = Command::new(cmd_str);
        
        if let Some(args) = &config.args {
            command.args(args);
        }

        if let Some(env_vars) = &config.env {
            command.envs(env_vars);
        }

        // Buffer stdout/stderr to avoid blocking
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        // D-109 (mismo motivo que en proxy.rs): sin CREATE_NO_WINDOW cada spawn de
        // servicio abre una consola visible en Windows.
        #[cfg(windows)]
        {
            // tokio::process::Command expone `creation_flags` de forma inherente en
            // Windows: no hace falta el trait de std (y el import sobraba).
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        // Apply explicit timeout (default 25s if not configured)
        let timeout_ms = config.timeout_ms.unwrap_or(25000);
        let timeout_dur = Duration::from_millis(timeout_ms);

        // Spawn in blocking thread to avoid holding the reactor, then enforce timeout
        let spawn_fut = tokio::task::spawn_blocking(move || command.spawn());
        match timeout(timeout_dur, spawn_fut).await {
            Ok(Ok(Ok(child))) => {
                services.insert(name.to_string(), RunningService {
                    name: name.to_string(),
                    config: config.clone(),
                    child,
                    last_used: Instant::now(),
                });
                info!("✅ Service '{}' started successfully ({}ms)", name, timeout_ms);
                Ok(())
            }
            Ok(Ok(Err(e))) => {
                Err(anyhow!("Failed to spawn subprocess for '{name}': {e}. Command was: {cmd_str}"))
            }
            Ok(Err(e)) => {
                Err(anyhow!("Spawn task failed for '{name}': {e}"))
            }
            Err(_) => {
                let err = anyhow!("Service '{name}' spawn timed out after {timeout_ms}ms. The subprocess failed to start within the deadline.");
                error!("🚨 {}", err);
                Err(err)
            }
        }
    }

    /// Check health of a specific service. Returns (is_alive, exit_code_or_none).
    pub async fn check_health(&self, name: &str) -> (bool, Option<i32>) {
        let mut services = self.services.write().await;
        if let Some(svc) = services.get_mut(name) {
            match svc.child.try_wait() {
                Ok(None) => (true, None), // Still running
                Ok(Some(code)) => {
                    warn!("🚨 Service '{}' exited with code {}", name, code);
                    (false, code.code())
                }
                Err(e) => {
                    warn!("🚨 Service '{}' health check error: {}", name, e);
                    (false, None)
                }
            }
        } else {
            (false, None)
        }
    }

    /// Get a descriptive health report for a service (for error propagation).
    pub async fn get_health_report(&self, name: &str) -> Option<String> {
        let (alive, code) = self.check_health(name).await;
        if alive {
            Some(format!("Service '{name}' is running"))
        } else {
            Some(format!("Service '{name}' is dead (exit code: {code:?})"))
        }
    }

    /// Stop all running services gracefully.
    pub async fn shutdown_all(&self) {
        let mut services = self.services.write().await;
        info!("🛑 Shutting down {} auxiliary services...", services.len());
        
        for (name, mut service) in services.drain() {
            debug!("Killing service '{}'...", name);
            if let Err(e) = service.child.kill().await {
                warn!("Could not kill service '{}' cleanly: {}", name, e);
            }
        }
    }

    /// Get names of all currently running services.
    pub async fn list_running(&self) -> Vec<String> {
        let services = self.services.read().await;
        services.keys().cloned().collect()
    }

    /// Spawn a background task that checks every 30s whether always_on services
    /// have exited and restarts them if so.
    pub fn start_watchdog(&self, configs: HashMap<String, ServiceConfig>) {
        let services_ref = Arc::clone(&self.services);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            loop {
                interval.tick().await;

                // Collect dead always_on services and remove them from the map
                let dead: Vec<(String, ServiceConfig)> = {
                    let mut map = services_ref.write().await;
                    let dead = map
                        .iter_mut()
                        .filter_map(|(name, svc)| {
                            if svc.child.try_wait().ok().flatten().is_some() {
                                Some((name.clone(), svc.config.clone()))
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>();
                    for (name, _) in &dead {
                        map.remove(name);
                    }
                    dead
                };

                // Perform health checks on remaining services
                let running_names: Vec<String> = {
                    let map = services_ref.read().await;
                    map.keys().cloned().collect()
                };
                for name in running_names {
                    let mut map = services_ref.write().await;
                    if let Some(svc) = map.get_mut(&name)
                         && svc.child.try_wait().ok().flatten().is_some() {
                             warn!("🚨 Watchdog: '{}' detected as dead, removing.", name);
                             map.remove(&name);
                         }
                }

                // Also pick up always_on services that were never started or previously failed
                let missing: Vec<(String, ServiceConfig)> = {
                    let map = services_ref.read().await;
                    configs
                        .iter()
                        .filter(|(name, cfg)| cfg.always_on && !map.contains_key(*name))
                        .map(|(name, cfg)| (name.clone(), cfg.clone()))
                        .collect()
                };

                for (name, cfg) in dead.into_iter().chain(missing) {
                    let Some(cmd_str) = &cfg.command else { continue };
                    warn!("🔄 Watchdog: restarting service '{}'", name);
                    let mut command = Command::new(cmd_str);
                    if let Some(a) = &cfg.args { command.args(a); }
                    if let Some(e) = &cfg.env { command.envs(e); }
                    command.stdout(Stdio::piped()).stderr(Stdio::piped());
                    match command.spawn() {
                        Ok(child) => {
                            let mut map = services_ref.write().await;
                            map.insert(name.clone(), RunningService {
                                name: name.clone(),
                                config: cfg,
                                child,
                                last_used: Instant::now(),
                            });
                            info!("✅ Watchdog: '{}' restarted", name);
                        }
                        Err(e) => error!("🚨 Watchdog: failed to restart '{}': {}", name, e),
                    }
                }

                // U-DEMANDA (T6581): parar servicios on-demand por inactividad.
                //Sólo se mata el proceso que ESTE kernel arrancó (child.kill() sobre su PID).
                let idle_stop: Vec<String> = {
                    let map = services_ref.read().await;
                    let now = Instant::now();
                    map.iter()
                        .filter(|(_, svc)| Self::should_idle_stop(&svc.config, svc.last_used, now))
                        .map(|(name, _)| name.clone())
                        .collect()
                };
                for name in idle_stop {
                    let mut map = services_ref.write().await;
                    if let Some(mut svc) = map.remove(&name) {
                        warn!(
                            "🛑 Watchdog: servicio on-demand '{}' idle >= {}s — parando su PID",
                            name, svc.config.idle_timeout_secs
                        );
                        let _ = svc.child.kill().await;
                    }
                }
            }
        });
    }
}

impl Default for ServiceManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[tokio::test]
    async fn test_service_manager_spawn_and_list() {
        let manager = ServiceManager::new();
        let mut configs = HashMap::new();
        
        let cmd = if cfg!(target_os = "windows") { "cmd".to_string() } else { "sh".to_string() };
        let args = if cfg!(target_os = "windows") {
            vec!["/c".to_string(), "echo hello".to_string()]
        } else {
            vec!["-c".to_string(), "echo hello".to_string()]
        };

        configs.insert("test-service".to_string(), ServiceConfig {
            command: Some(cmd),
            args: Some(args),
            always_on: true,
            ..Default::default()
        });

        manager.spawn_configured_services(&configs).await.unwrap();
        let running = manager.list_running().await;
        
        assert!(running.contains(&"test-service".to_string()));
        manager.shutdown_all().await;
        
        let after_shutdown = manager.list_running().await;
        assert_eq!(after_shutdown.len(), 0);
    }

    fn cfg_on_demand(triggers: &[&str], idle: u64) -> ServiceConfig {
        ServiceConfig {
            command: Some("true".to_string()),
            always_on: false,
            triggers: triggers.iter().map(|s| s.to_string()).collect(),
            idle_timeout_secs: idle,
            ..Default::default()
        }
    }

    #[test]
    fn udem_service_for_guild_encuentra_trigger() {
        let mut configs = HashMap::new();
        configs.insert("comfyui".to_string(), cfg_on_demand(&["comfy_ui"], 300));
        configs.insert("fijo".to_string(), ServiceConfig { always_on: true, triggers: vec!["bash".to_string()], ..Default::default() });
        assert_eq!(ServiceManager::service_for_guild(&configs, "comfy_ui"), Some("comfyui"));
        assert_eq!(ServiceManager::service_for_guild(&configs, "bash"), None, "always_on no cuenta como on-demand");
        assert_eq!(ServiceManager::service_for_guild(&configs, "otro"), None);
        assert_eq!(ServiceManager::service_for_guild(&HashMap::new(), "comfy_ui"), None, "sin [services] nada cambia");
    }

    #[test]
    fn udem_should_idle_stop_solo_on_demand_y_viejo() {
        let now = Instant::now();
        let cfg = cfg_on_demand(&["comfy_ui"], 300);
        assert!(ServiceManager::should_idle_stop(&cfg, now - Duration::from_secs(301), now));
        assert!(!ServiceManager::should_idle_stop(&cfg, now - Duration::from_secs(10), now), "reciente no para");
        let mut always = cfg.clone();
        always.always_on = true;
        assert!(!ServiceManager::should_idle_stop(&always, now - Duration::from_secs(9999), now), "always_on nunca para por idle");
        let sin_triggers = ServiceConfig { always_on: false, ..Default::default() };
        assert!(!ServiceManager::should_idle_stop(&sin_triggers, now - Duration::from_secs(9999), now));
    }

    #[tokio::test]
    async fn udem_ensure_for_guild_sin_services_no_hace_nada() {
        let manager = ServiceManager::new();
        // Sin [services]: Ok y ningún proceso arrancado.
        manager.ensure_for_guild(&HashMap::new(), "comfy_ui").await.unwrap();
        assert!(manager.list_running().await.is_empty());
    }

    #[tokio::test]
    async fn udem_ensure_for_guild_arranca_y_es_idempotente() {
        let manager = ServiceManager::new();
        let mut configs = HashMap::new();
        let cmd = if cfg!(target_os = "windows") { "cmd" } else { "sh" };
        let args = if cfg!(target_os = "windows") { vec!["/c".to_string(), "timeout /t 30 >nul".to_string()] } else { vec!["-c".to_string(), "sleep 30".to_string()] };
        configs.insert("demo".to_string(), ServiceConfig {
            command: Some(cmd.to_string()),
            args: Some(args),
            triggers: vec!["demo_guild".to_string()],
            ..Default::default()
        });
        manager.ensure_for_guild(&configs, "demo_guild").await.unwrap();
        assert_eq!(manager.list_running().await, vec!["demo".to_string()]);
        // Segunda llamada: no duplica proceso.
        manager.ensure_for_guild(&configs, "demo_guild").await.unwrap();
        assert_eq!(manager.list_running().await.len(), 1);
        // Guild sin trigger: no arranca nada.
        manager.ensure_for_guild(&configs, "otro_guild").await.unwrap();
        assert_eq!(manager.list_running().await.len(), 1);
        manager.shutdown_all().await;
    }
}
