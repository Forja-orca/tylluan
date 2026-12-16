//! RateLimiter — Per-session sliding window rate limiting.
//!
//! Implements a 60-second sliding window that tracks tool call timestamps.
//! Default limit: 60 calls per minute per session (configurable via env).
//!
//! C-02 (pentest DOS): la versión anterior podaba el mapa ENTERO en cada
//! llamada en cuanto superaba 100 claves, manteniendo el mutex global: un
//! atacante con muchas IP origen convertía el propio limiter (que corre
//! antes de autenticar) en un DoS cuadrático que serializaba todo el
//! tráfico HTTP. Ahora la poda es amortizada (cada `PRUNE_EVERY` llamadas),
//! el número de claves tiene tope duro y las claves largas se hashean
//! para acotar la memoria por entrada (C-03).

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DEFAULT_WINDOW: Duration = Duration::from_secs(60);
const DEFAULT_MAX_CALLS: u32 = 60;
/// C-03: tope duro de claves vivas. Con 10k IPs/agentes distintos en una
/// ventana de 60 s ya hay un ataque o una flota enorme; las claves nuevas
/// se rechazan (fail-closed) sin afectar a las ya conocidas.
pub const DEFAULT_MAX_KEYS: usize = 10_000;
/// C-02: poda global como mucho una vez cada N llamadas (amortizada).
const PRUNE_EVERY: u64 = 1024;
/// C-03: claves más largas se guardan hasheadas (memoria acotada).
const MAX_KEY_BYTES: usize = 128;

struct Inner {
    windows: HashMap<String, VecDeque<Instant>>,
    calls_since_prune: u64,
}

pub struct RateLimiter {
    inner: Mutex<Inner>,
    max_calls: u32,
    window_duration: Duration,
    max_keys: usize,
}

impl RateLimiter {
    pub fn new(max_calls: Option<u32>) -> Self {
        Self::with_limits(max_calls.unwrap_or(DEFAULT_MAX_CALLS), DEFAULT_MAX_KEYS)
    }

    pub fn with_limits(max_calls: u32, max_keys: usize) -> Self {
        Self {
            inner: Mutex::new(Inner { windows: HashMap::new(), calls_since_prune: 0 }),
            max_calls,
            window_duration: DEFAULT_WINDOW,
            max_keys: max_keys.max(1),
        }
    }

    fn bounded_key(session_key: &str) -> String {
        crate::security::limits::bounded_key(session_key, MAX_KEY_BYTES)
    }

    /// Poda global: fuera claves sin timestamps vivos. Solo se llama de
    /// forma amortizada o cuando el mapa está en el tope y llega una
    /// clave nueva (ahí sí compensa pagar el escaneo para no rechazar a
    /// un cliente legítimo por claves ya caducadas).
    fn prune(inner: &mut Inner, now: Instant, window: Duration) {
        inner.windows.retain(|_, ts| {
            while ts.front().is_some_and(|t| now.duration_since(*t) >= window) {
                ts.pop_front();
            }
            !ts.is_empty()
        });
        inner.calls_since_prune = 0;
    }

    /// Check if a session is within rate limits. If allowed, records the call.
    /// Returns Ok(()) if allowed, Err(reason) if blocked.
    pub fn check_and_record(&self, session_key: &str) -> Result<(), String> {
        let key = Self::bounded_key(session_key);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();

        // C-02: poda amortizada, no en cada llamada.
        inner.calls_since_prune += 1;
        if inner.calls_since_prune >= PRUNE_EVERY && inner.windows.len() > 100 {
            Self::prune(&mut inner, now, self.window_duration);
        }

        if !inner.windows.contains_key(&key) && inner.windows.len() >= self.max_keys {
            // En el tope: una poda puede liberar claves caducadas.
            Self::prune(&mut inner, now, self.window_duration);
            if inner.windows.len() >= self.max_keys {
                return Err(format!(
                    "Rate limit exceeded: too many distinct clients ({}). Wait and retry.",
                    self.max_keys
                ));
            }
        }

        let timestamps = inner.windows.entry(key).or_default();
        while timestamps.front().is_some_and(|t| now.duration_since(*t) >= self.window_duration) {
            timestamps.pop_front();
        }
        if timestamps.len() as u32 >= self.max_calls {
            return Err(format!(
                "Rate limit exceeded: max {} calls per minute. Wait and retry.",
                self.max_calls
            ));
        }
        timestamps.push_back(now);
        Ok(())
    }

    /// Número de claves vivas (tests/diagnóstico).
    pub fn key_count(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).windows.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_allows_within_limit() {
        let limiter = RateLimiter::new(Some(5));
        for _ in 0..5 {
            assert!(limiter.check_and_record("test-session").is_ok());
        }
    }

    #[test]
    fn test_blocks_over_limit() {
        let limiter = RateLimiter::new(Some(3));
        for _ in 0..3 {
            limiter.check_and_record("test-session").unwrap();
        }
        let result = limiter.check_and_record("test-session");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Rate limit exceeded"));
    }

    #[test]
    fn test_separate_sessions() {
        let limiter = RateLimiter::new(Some(2));
        limiter.check_and_record("session-a").unwrap();
        limiter.check_and_record("session-a").unwrap();
        assert!(limiter.check_and_record("session-a").is_err());
        assert!(limiter.check_and_record("session-b").is_ok());
    }

    /// C-02: la poda ya no corre en cada llamada; corre amortizada y
    /// sigue desalojando las claves caducadas cuando le toca.
    #[test]
    fn test_prune_stale_sessions_amortized() {
        let limiter = RateLimiter::new(Some(10));
        for i in 0..105 {
            limiter.check_and_record(&format!("session-{i}")).unwrap();
        }
        assert_eq!(limiter.key_count(), 105);

        // Envejecer las 50 primeras más allá de la ventana (ver nota
        // histórica: checked_sub, un Instant recién arrancado no admite
        // restar 120 s; vaciar la ventana equivale a caducada).
        {
            let mut inner = limiter.inner.lock().unwrap();
            let ancient = Instant::now().checked_sub(Duration::from_secs(120));
            for i in 0..50 {
                if let Some(ts) = inner.windows.get_mut(&format!("session-{i}")) {
                    ts.clear();
                    if let Some(t) = ancient {
                        ts.push_back(t);
                    }
                }
            }
            // Dejar la poda amortizada a una llamada de dispararse.
            inner.calls_since_prune = PRUNE_EVERY - 1;
        }

        limiter.check_and_record("trigger-session").unwrap();
        let inner = limiter.inner.lock().unwrap();
        assert!(inner.windows.len() <= 56, "got {}", inner.windows.len());
        for i in 0..50 {
            assert!(!inner.windows.contains_key(&format!("session-{i}")));
        }
    }

    /// C-02/C-03: tope duro de claves; una clave nueva se rechaza en el
    /// tope pero las conocidas siguen funcionando (no hay escaneo O(n)
    /// por llamada ni crecimiento sin cota).
    #[test]
    fn test_max_keys_cap_fail_closed_for_new_keys_only() {
        let limiter = RateLimiter::with_limits(100, 3);
        for i in 0..3 {
            limiter.check_and_record(&format!("ip-{i}")).unwrap();
        }
        assert!(limiter.check_and_record("ip-nueva").is_err());
        assert_eq!(limiter.key_count(), 3);
        // La clave conocida no paga el ataque de claves nuevas.
        assert!(limiter.check_and_record("ip-0").is_ok());
    }

    /// C-03: una clave gigante no se guarda entera en el mapa.
    #[test]
    fn test_long_key_is_hashed() {
        let limiter = RateLimiter::new(Some(10));
        let long = "x".repeat(100_000);
        limiter.check_and_record(&long).unwrap();
        let inner = limiter.inner.lock().unwrap();
        let stored: Vec<&String> = inner.windows.keys().collect();
        assert_eq!(stored.len(), 1);
        assert!(stored[0].len() <= MAX_KEY_BYTES, "clave guardada: {} bytes", stored[0].len());
    }
}
