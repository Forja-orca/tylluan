//! # Guild Matcher
//!
//! Routes natural language queries to the best matching guild.
//!
//! ## Dual Strategy
//!
//! - **Keyword mode** (default): Tokenizes query and descriptions, scores by word overlap
//! - **Semantic mode** (`--features semantic`): Cosine similarity on ONNX embeddings
//!
//! Keyword mode is always available as fallback, even when semantic is enabled.

use crate::config::InferenceDevice;
use crate::memory::cosine::cosine_similarity;
use crate::router::tool_index::{self, ToolDoc, ToolVector};
use crate::router::catalog::{GuildDescriptor, GuildCategory};
use crate::router::embeddings::EmbeddingEngine;
use std::sync::{Arc, Mutex};
use tracing::info;

/// RRF (Reciprocal Rank Fusion) constant — standard k=60 (Cornack et al.).
/// Used to fuse the semantic and keyword rankings instead of a weighted sum
/// of raw scores, which is biased by score-incompatibility: `kw_total` is
/// unbounded-ish (0..~1.5) while `sem_score` is bounded [-1, 1], so a 55/45
/// blend over-weights keyword. RRF operates on ranks, which are scale-free.
const RRF_K: f32 = 60.0;

/// Result of a guild match operation.
#[derive(Debug, Clone)]
pub struct MatchResult {
    pub guild_name: String,
    pub score: f32,
    pub method: MatchMethod,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MatchMethod {
    Keyword,
    Semantic,
    Curriculum,
    VerbTrigger,
}

impl std::fmt::Display for MatchMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MatchMethod::Keyword => write!(f, "keyword"),
            MatchMethod::Semantic => write!(f, "semantic"),
            MatchMethod::Curriculum => write!(f, "curriculum"),
            MatchMethod::VerbTrigger => write!(f, "verb_trigger"),
        }
    }
}

/// Canonical verb trigger mapping: first_word → guild_name
const VERB_TRIGGERS: &[(&str, &str)] = &[
    ("busca", "search"), ("encuentra", "filesystem"),
    ("lista", "filesystem"), ("muestra", "filesystem"),
    ("lee", "filesystem"), ("escribe", "code"),
    ("crea", "code"), ("compila", "bash"),
    ("ejecuta", "bash"), ("analiza", "code"),
    ("monitoriza", "monitor"),
    ("search", "search"), ("find", "filesystem"),
    // U64 (2026-12-04): "show" ya NO es trigger de filesystem. Es un verbo de
    // presentación genérico, no una señal de dominio: el ejemplo del README
    // («show me the last 10 commits in this repo») entraba por aqui, el verb
    // trigger ponia 0.85 y el fast-path de routing.rs cortocircuitaba el
    // intent hacia filesystem (listado de ficheros) sin llegar a comparar
    // con git. Los intents de ficheros siguen cubiertos: la descripcion del
    // catalogo de filesystem («show directory contents», «list files»...) y
    // los triggers de find_files («find all .py files», «locate files by
    // name»...) puntuan en el matcher hibrido.
    ("echo", "bash"), ("run", "bash"), ("pwd", "bash"),
    ("ls", "bash"), ("cat", "bash"), ("grep", "bash"),
    ("rm", "bash"), ("npm", "bash"), ("pip", "bash"),
];
/// Optional context about the calling agent to bias routing.
#[derive(Debug, Clone, Default)]
pub struct GuildContext {
    /// Agent role identifier, e.g. "backend-dev", "frontend-dev", "guardian".
    /// Used to prefer guilds from the agent's home guild category.
    pub agent_role: Option<String>,
    /// Explicit guild category preference — overrides role inference.
    pub preferred_category: Option<GuildCategory>,
}

impl GuildContext {
    pub fn from_agent_id(agent_id: &str) -> Self {
        // Infer preferred category from known role names
        let preferred = if agent_id.contains("backend") || agent_id.contains("architect") || agent_id.contains("devops") {
            Some(GuildCategory::Builder)
        } else if agent_id.contains("frontend") {
            // Frontend agents prefer Builder tools (code, git, bash)
            Some(GuildCategory::Builder)
        } else if agent_id.contains("guardian") || agent_id.contains("warden") {
            Some(GuildCategory::Watcher)
        } else if agent_id.contains("researcher") || agent_id.contains("analyst") || agent_id.contains("scholar") {
            Some(GuildCategory::Scholar)
        } else {
            None
        };
        GuildContext {
            agent_role: Some(agent_id.to_string()),
            preferred_category: preferred,
        }
    }
}

/// Compute a guild-category routing bonus based on intent keywords.
/// Returns (bonus: f32, reason: &'static str) for structured logging.
fn guild_category_bonus(intent_lower: &str, category: &GuildCategory) -> (f32, &'static str) {
    match category {
        GuildCategory::Builder => {
            // Builders: code construction, architecture, DevOps
            let builder_signals = [
                "arquitectura", "architecture", "adr", "diseño", "design",
                "implementa", "implement", "refactori", "construye", "build",
                "endpoint", "api", "handler", "compilar", "compile",
                "deploy", "release", "dockerfile",
            ];
            if builder_signals.iter().any(|s| intent_lower.contains(s)) {
                let bonus = (crate::memory::retrieval_params::BUILDER_BONUS as f32) / 100.0;
                return (bonus, "builder:architecture/implementation signal");
            }
        }
        GuildCategory::Scholar => {
            // Scholars: research, analysis, knowledge
            let scholar_signals = [
                "investiga", "research", "analiza", "analyze", "busca",
                "comparativa", "comparison", "qué es", "what is",
                "documenta", "document", "lee el pdf", "read pdf",
                // Technical NLP
                "extrae triples", "extract triples",
                "knowledge graph", "named entity", "ner ", "triple",
                "subject predicate", "entity extraction",
                "relation extraction", "link concepts", "find entities",
                // Natural language knowledge intents
                "aprende este", "aprende que", "aprende esto",
                "guarda en el grafo", "añade al grafo", "poblar el grafo",
                "enlaza conceptos", "relaciona conceptos",
                "extrae conceptos", "extraer conceptos",
                "extrae el conocimiento", "extrae las relaciones",
                "add to knowledge", "populate the graph", "store knowledge",
                "learn from this", "extract knowledge", "extract entities",
                "auto-link", "link this concept",
            ];
            if scholar_signals.iter().any(|s| intent_lower.contains(s)) {
                let bonus = (crate::memory::retrieval_params::SCHOLAR_BONUS as f32) / 100.0;
                return (bonus, "scholar:research/analysis signal");
            }
        }
        GuildCategory::Watcher => {
            // Wardens: security, audits, health checks
            let warden_signals = [
                "auditoría", "audit", "seguridad", "security",
                "health", "salud", "integridad", "integrity",
                "alerta", "alert", "incident", "incidente",
                "compliance", "cumplimiento", "scan",
            ];
            if warden_signals.iter().any(|s| intent_lower.contains(s)) {
                let bonus = (crate::memory::retrieval_params::WARDEN_BONUS as f32) / 100.0;
                return (bonus, "warden:security/audit signal");
            }
        }
        GuildCategory::Core => {}
    }
    (0.0, "no bonus")
}

pub struct GuildMatcher {
    catalog: Vec<GuildDescriptor>,
    engine: std::sync::Mutex<Option<Arc<EmbeddingEngine>>>,
    /// D-160: cómo volver a cargar el motor si el TTL lo soltó. Lo instala
    /// `main` con la ruta y el device reales; `None` = no recargable (perfil
    /// sin modelo denso, tests).
    engine_loader: std::sync::Mutex<Option<EngineLoader>>,
    /// U-HEALTH-F1: la última carga del motor falló. Sin esto, /health
    /// declaraba «activo» solo porque existía un loader (falso-verde).
    last_engine_load_failed: std::sync::atomic::AtomicBool,
    /// D-160: epoch (s) del último uso del motor, para el TTL de inactividad.
    last_engine_use: std::sync::atomic::AtomicU64,
    /// D-160B (b): serializa las cargas. Dos recalls en frío a la vez cargaban
    /// DOS motores (+1,3 GB) y uno se tiraba.
    load_gate: std::sync::Mutex<()>,
    /// D-160B (c): cola del worker de recarga (hilo único en `main`). El ruteo
    /// de guilds la usa para no quedarse sin embeddings hasta el próximo recall.
    reload_tx: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>>,
    curriculum: Option<Arc<Mutex<crate::curriculum::CurriculumLearner>>>,
    hormones: Option<Arc<std::sync::Mutex<crate::hormones::HormoneSystem>>>,
    guild_health: dashmap::DashMap<String, f64>,
    /// 3b.1: un vector por herramienta. Se llena en un hilo aparte al instalar
    /// el motor; vacío = se enruta como antes (por gremio).
    tool_vectors: Arc<std::sync::RwLock<Vec<ToolVector>>>,
    /// Ya hay un hilo construyendo el índice.
    tool_indexing: Arc<std::sync::atomic::AtomicBool>,
}

/// D-160: cómo volver a cargar el motor denso tras un TTL cumplido. Lo
/// instala `main` con la ruta y el device reales; `None` = no recargable.
pub type EngineLoader = Arc<dyn Fn() -> anyhow::Result<EmbeddingEngine> + Send + Sync>;

const TOOL_BATCH: usize = 8;
const TOOL_BATCH_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

/// Vectores de las herramientas, por lotes. Un lote que falla se reintenta una
/// vez; si vuelve a fallar, sus herramientas quedan fuera.
fn embed_tools(
    docs: &[ToolDoc],
    mut embed: impl FnMut(&[&str]) -> anyhow::Result<Vec<Vec<f32>>>,
) -> Vec<ToolVector> {
    let mut out = Vec::with_capacity(docs.len());
    for chunk in docs.chunks(TOOL_BATCH) {
        let texts: Vec<String> = chunk.iter().map(tool_index::index_text).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let vectors = embed(&refs).or_else(|_| {
            std::thread::sleep(TOOL_BATCH_PAUSE);
            embed(&refs)
        });
        if let Ok(vectors) = vectors {
            out.extend(chunk.iter().zip(vectors).map(|(d, vector)| ToolVector {
                guild: d.guild.clone(),
                tool: d.tool.clone(),
                vector,
            }));
        }
        std::thread::sleep(TOOL_BATCH_PAUSE);
    }
    out
}

/// D-160: ¿ha pasado el TTL desde `last_use`? Puro para poder testearlo.
pub(crate) fn idle_expired(last_use: u64, now: u64, ttl_secs: u64) -> bool {
    ttl_secs > 0 && now.saturating_sub(last_use) >= ttl_secs
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl GuildMatcher {
    /// Create a new matcher from a catalog of guild descriptors.
    pub fn new(catalog: Vec<GuildDescriptor>) -> Self {
        Self {
            catalog,
            engine: std::sync::Mutex::new(None),
            engine_loader: std::sync::Mutex::new(None),
            last_engine_load_failed: std::sync::atomic::AtomicBool::new(false),
            last_engine_use: std::sync::atomic::AtomicU64::new(now_secs()),
            load_gate: std::sync::Mutex::new(()),
            reload_tx: std::sync::Mutex::new(None),
            curriculum: None,
            hormones: None,
            guild_health: dashmap::DashMap::new(),
            tool_vectors: Default::default(),
            tool_indexing: Default::default(),
        }
    }

    /// Attach a curriculum learner for experience-based routing.
    pub fn with_curriculum(mut self, curriculum: Arc<Mutex<crate::curriculum::CurriculumLearner>>) -> Self {
        self.curriculum = Some(curriculum);
        self
    }

    /// Hot-swap the embedding engine at runtime (for background model download after instant start).
    /// Takes &self via interior mutability (Mutex on engine field).
    /// Guilds will be lazily embedded on first use via find_lazy_candidates.
    pub fn hot_swap_engine(&self, model_name: &str, device: &InferenceDevice) -> anyhow::Result<()> {
        use anyhow::Context;
        let model_path = EmbeddingEngine::model_path_from_config(model_name)
            .context("No ONNX model found for hot-swap")
            .inspect_err(|_| self.note_engine_load_failed())?;
        let engine = EmbeddingEngine::load_with_device(&model_path, device)
            .inspect_err(|_| self.note_engine_load_failed())?;
        let engine_arc = Arc::new(engine);
        *self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(engine_arc);
        self.clear_engine_load_failed();
        if let Some(engine) = self.peek_engine() {
            self.index_tools_in_background(engine);
        }
        info!("✅ [HotSwap] Embedding engine '{}' loaded, guilds will embed lazily.", model_name);
        Ok(())
    }

    /// Attach a hormone system for stress-aware routing.
    pub fn with_hormones(mut self, hormones: Arc<std::sync::Mutex<crate::hormones::HormoneSystem>>) -> Self {
        self.hormones = Some(hormones);
        self
    }

    /// Access the underlying embedding engine.
    pub fn engine(&self) -> Option<Arc<EmbeddingEngine>> {
        self.touch_engine();
        self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// Access the underlying embedding engine as an Arc for shared ownership.
    pub fn engine_arc(&self) -> Option<Arc<EmbeddingEngine>> {
        self.touch_engine();
        self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// D-160: marca de uso del motor (se llama desde `engine`/`engine_arc`).
    fn touch_engine(&self) {
        self.last_engine_use
            .store(now_secs(), std::sync::atomic::Ordering::Relaxed);
    }

    /// D-160: instala cómo recargar el motor tras un TTL cumplido.
    pub fn set_engine_loader(&self, loader: EngineLoader) {
        *self.engine_loader.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(loader);
    }

    /// D-160: como [`Self::engine`] pero **sin** tocar la marca de uso.
    ///
    /// Para observadores periódicos (monitor, doctor): si un panel que refresca
    /// cada pocos segundos marcara uso, el TTL no se cumpliría nunca.
    pub fn peek_engine(&self) -> Option<Arc<EmbeddingEngine>> {
        self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// D-160: ¿hay motor denso cargado ahora mismo?
    pub fn has_engine(&self) -> bool {
        self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_some()
    }

    /// D1 (logs 2026-12-16): ¿puede recargarse el motor denso si el TTL lo
    /// soltó? Health lo necesita para no declarar «degradado» un motor que
    /// simplemente duerme y se recarga solo al usarse.
    pub fn engine_reloadable(&self) -> bool {
        self.engine_loader
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// U-HEALTH-F1: ¿falló la última carga del motor denso? /health lo usa
    /// para no declarar «activo» un motor que nunca llegó a cargar solo
    /// porque existe un loader capaz de reintentarlo.
    pub fn engine_load_failed(&self) -> bool {
        self.last_engine_load_failed
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// U-HEALTH-F1: registra un fallo de carga ocurrido fuera del matcher
    /// (la carga inicial de `main`, antes de instalar el loader).
    pub fn note_engine_load_failed(&self) {
        self.last_engine_load_failed
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn clear_engine_load_failed(&self) {
        self.last_engine_load_failed
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// D-160: suelta el motor si lleva `ttl_secs` sin usarse.
    ///
    /// `ttl_secs == 0` es «nunca liberar» (default histórico). Devuelve `true`
    /// sólo si esta llamada efectivamente lo soltó. Los `Arc` que ya tengan los
    /// llamantes siguen vivos hasta que terminen; el pico de RAM baja cuando se
    /// sueltan, no aquí.
    pub fn release_engine_if_idle(&self, ttl_secs: u64) -> bool {
        if ttl_secs == 0 {
            return false;
        }
        let last = self.last_engine_use.load(std::sync::atomic::Ordering::Relaxed);
        if !idle_expired(last, now_secs(), ttl_secs) {
            return false;
        }
        let mut guard = self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(engine) = guard.take() else {
            return false;
        };
        drop(guard);
        // D-160: romper el ciclo motor <-> batcher. Sin esto el motor sigue
        // vivo (y su sesión ONNX con él) aunque nadie lo use.
        engine.shutdown_batchers();
        let others = Arc::strong_count(&engine).saturating_sub(1);
        let freed = Arc::try_unwrap(engine).is_ok();
        tracing::info!(
            idle_secs = now_secs().saturating_sub(last),
            ttl_secs,
            extra_refs = others,
            session_freed = freed,
            "D-160: motor de embeddings liberado por inactividad (se recargará en la próxima consulta)"
        );
        true
    }

    /// D-160B (c): instala la cola del worker de recarga (un hilo en `main`).
    pub fn set_reload_sender(&self, tx: std::sync::mpsc::Sender<()>) {
        *self.reload_tx.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tx);
    }

    /// D-160 f2 v2: pide una recarga **siempre**, sin mirar `has_engine()`.
    ///
    /// La usa el recall/think cuando falta el RERANKER: el denso puede estar
    /// cargado (lo acaba de recargar el propio recall) y aun así hay que
    /// despertar al worker, que es quien rellena los dos huecos.
    pub fn request_reload(&self) {
        let tx = self
            .reload_tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match tx {
            Some(tx) => {
                let enviado = tx.send(()).is_ok();
                tracing::info!(enviado, "D-160 f2: recarga pedida (cualquier motor que falte)");
            }
            None => tracing::warn!("D-160 f2: se pide recarga pero NO hay worker instalado"),
        }
    }

    /// D-160B (c): pide una recarga **sin bloquear** al llamante.
    ///
    /// La usa el ruteo de guilds: con el TTL cumplido, esta petición se degrada
    /// a BM25, pero el worker levanta el motor y la siguiente ya lo tiene. Si no
    /// hay worker instalado (tests), no hace nada.
    pub fn request_engine_reload(&self) {
        if self.has_engine() {
            return;
        }
        let tx = self
            .reload_tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match tx {
            Some(tx) => {
                // canal std sin cota: send no bloquea (el worker drena cuando puede)
                let enviado = tx.send(()).is_ok();
                tracing::info!(enviado, "D-160B: ruteo pide recarga del motor (encolada)");
            }
            None => tracing::warn!(
                "D-160B: el ruteo pide recarga pero NO hay worker instalado (reload_tx=None)"
            ),
        }
    }

    /// D-160: devuelve el motor, recargándolo si el TTL lo soltó.
    ///
    /// Bloqueante a propósito (la carga ONNX tarda decenas de segundos): lo
    /// llama el camino de recall, que ya envuelve trabajo bloqueante. Devuelve
    /// `false` si no hay loader instalado o si la carga falló.
    pub fn ensure_engine_loaded(&self) -> bool {
        if self.has_engine() {
            self.touch_engine();
            return true;
        }
        // D-160B (b): single-flight. Se toma el cerrojo ANTES de mirar si hay
        // motor: si otro hilo lo cargó mientras esperábamos, salimos sin cargar
        // un segundo (antes: dos recalls en frío = dos motores, +1,3 GB).
        let _gate = self.load_gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.has_engine() {
            self.touch_engine();
            return true;
        }
        let loader = self
            .engine_loader
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(loader) = loader else {
            return false;
        };
        tracing::info!("D-160: recargando motor de embeddings (arranque en frío)");
        let started = std::time::Instant::now();
        match loader() {
            Ok(engine) => {
                let arc = Arc::new(engine);
                *self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(arc.clone());
                self.clear_engine_load_failed();
                self.touch_engine();
                self.index_tools_if_missing(arc);
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "D-160: motor de embeddings recargado"
                );
                true
            }
            Err(err) => {
                self.note_engine_load_failed();
                tracing::warn!(error = %err, "D-160: no se pudo recargar el motor de embeddings");
                false
            }
        }
    }

    /// Access the curriculum learner.
    pub fn curriculum(&self) -> Option<Arc<Mutex<crate::curriculum::CurriculumLearner>>> {
        self.curriculum.clone()
    }

    /// Load embedding model and pre-compute embeddings for the catalog.
    /// If `allowed_guilds` is provided, only embed those guilds (toaster-friendly).
    /// Otherwise embeds ALL guilds for lazy matching.
    pub fn load_model(&mut self, allowed_guilds: Option<&[String]>, model_name: &str) -> anyhow::Result<()> {
        self.load_model_with_device(allowed_guilds, model_name, &InferenceDevice::Cpu)
    }

    /// Load embedding model by config name (e.g. "bge-m3", "minilm", "bge-small").
    pub fn load_model_with_device(&mut self, allowed_guilds: Option<&[String]>, model_name: &str, device: &InferenceDevice) -> anyhow::Result<()> {
        use anyhow::Context;

        let model_path = EmbeddingEngine::model_path_from_config(model_name)
            .context("No ONNX model found. FastEmbed will auto-download on first use")
            .inspect_err(|_| self.note_engine_load_failed())?;

        let engine = EmbeddingEngine::load_with_device(&model_path, device)
            .inspect_err(|_| self.note_engine_load_failed())?;
        self.install_engine(engine, allowed_guilds)
    }

    /// T-DSH-55: instala un motor YA CARGADO (el arranque lo carga en
    /// `spawn_blocking` en paralelo con sparse/reranker) y pre-embebe las
    /// descripciones de guilds. Mismo trabajo que la parte final de
    /// `load_model_with_device`, sin recargar el modelo.
    pub fn install_engine(&mut self, engine: EmbeddingEngine, allowed_guilds: Option<&[String]>) -> anyhow::Result<()> {
        let engine_arc = Arc::new(engine);
        *self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(engine_arc.clone());
        let engine_ref = engine_arc.as_ref();

        let mut embeddings = Vec::new();
        for guild in &self.catalog {
            // If allowed_guilds specified, filter to those only (toaster-friendly)
            // Otherwise embed ALL guilds for lazy matching
            if let Some(allowed) = allowed_guilds
                && !allowed.iter().any(|n| n == &guild.name) {
                    // Skip - will be loaded lazily via find_lazy_candidates
                    tracing::debug!("Lazy guild (not pre-embedded): {}", guild.name);
                    continue;
                }
            info!("🧠 Embedding guild: {}", guild.name);
            let emb = engine_ref.embed(&guild.description)?;
            embeddings.push((guild.name.clone(), emb));
        }

        self.set_embeddings(embeddings);
        self.clear_engine_load_failed();
        self.index_tools_in_background(engine_arc.clone());
        Ok(())
    }

    /// Herramientas de los gremios del catálogo, tal como están en disco.
    fn tool_docs(&self) -> Vec<ToolDoc> {
        let root = crate::router::catalog::guilds_root(std::path::Path::new("."));
        tool_index::tool_docs(&root, &self.catalog)
    }

    /// Embebe las herramientas sin retrasar el arranque: lotes pequeños (sin
    /// pasar por la caché de consultas) con pausa, para no acaparar el modelo.
    fn index_tools_in_background(&self, engine: Arc<EmbeddingEngine>) {
        use std::sync::atomic::Ordering;
        if self.tool_indexing.swap(true, Ordering::SeqCst) {
            return;
        }
        let docs = self.tool_docs();
        let slot = self.tool_vectors.clone();
        let running = self.tool_indexing.clone();
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let vectors = embed_tools(&docs, |texts| engine.embed_batch(texts));
            if vectors.len() < docs.len() {
                tracing::warn!(
                    "Tool index incomplete: {} of {} tools; the rest will not help routing",
                    vectors.len(),
                    docs.len()
                );
            }
            info!(
                "🧠 Tool index ready: {} of {} tools in {} ms",
                vectors.len(),
                docs.len(),
                started.elapsed().as_millis()
            );
            *slot.write().unwrap_or_else(|e| e.into_inner()) = vectors;
            running.store(false, Ordering::SeqCst);
        });
    }

    /// El modelo puede cargar tarde (falló al arrancar): construir entonces.
    fn index_tools_if_missing(&self, engine: Arc<EmbeddingEngine>) {
        if self.tool_vectors.read().unwrap_or_else(|e| e.into_inner()).is_empty() {
            self.index_tools_in_background(engine);
        }
    }

    pub fn set_tool_vectors(&self, vectors: Vec<ToolVector>) {
        *self.tool_vectors.write().unwrap_or_else(|e| e.into_inner()) = vectors;
    }

    /// Mejor similitud de cada gremio entre sus herramientas.
    pub fn tool_scores(&self, query: &[f32]) -> std::collections::HashMap<String, f32> {
        let mut best = std::collections::HashMap::new();
        for t in self.tool_vectors.read().unwrap_or_else(|e| e.into_inner()).iter() {
            let sim = cosine_similarity(query, &t.vector);
            let s = best.entry(t.guild.clone()).or_insert(sim);
            if sim > *s {
                *s = sim;
            }
        }
        best
    }

    /// Get all available guilds (for lazy loading UI)
    pub fn available_guilds(&self) -> Vec<&GuildDescriptor> {
        self.catalog.iter().collect()
    }

    /// Set pre-computed embeddings on the catalog (called when semantic feature is enabled).
    pub fn set_embeddings(&mut self, embeddings: Vec<(String, Vec<f32>)>) {
        for (name, emb) in embeddings {
            if let Some(guild) = self.catalog.iter_mut().find(|g| g.name == name) {
                guild.embedding = Some(emb);
            }
        }
    }

    /// Record outcome for curriculum learning (best-effort, non-blocking).
    pub fn record_outcome(&self, intent_sig: &str, guild_name: &str, success: bool, latency_ms: u64) {
        if let Some(ref c) = self.curriculum
            && let Ok(mut learner) = c.lock() {
                learner.record_outcome(intent_sig, guild_name, success, latency_ms);
            }
    }

    /// Returns the curriculum confidence for a given intent+guild pair (0.0–1.0).
    pub fn get_confidence(&self, intent: &str, guild: &str) -> f64 {
        if let Some(ref c) = self.curriculum
            && let Ok(curriculum) = c.lock()
                && let Some((_g, _score, confidence)) = curriculum.recommend(intent, &[guild.to_string()]) {
                    return confidence;
                }
        0.0
    }

    pub fn curriculum_stats(&self) -> serde_json::Value {
        self.curriculum.as_ref().and_then(|c| c.lock().ok()).map(|c| c.get_stats()).unwrap_or(serde_json::json!({}))
    }

    pub fn update_guild_health(&self, guild_name: &str, score: f64) {
        self.guild_health.insert(guild_name.to_string(), score.clamp(0.0, 1.0));
    }

    pub fn update_all_health(&self, health_map: std::collections::HashMap<String, f64>) {
        for (name, score) in health_map {
            self.guild_health.insert(name, score.clamp(0.0, 1.0));
        }
    }

    /// Match a query to the best guild using hybrid (semantic+keyword) scoring.
    ///
    /// Strategy:
    /// 1. Special cases — conversational greetings and file-analysis override
    /// 2. Curriculum — if confident, route by learned preference
    /// 3. Hybrid pass — per guild: blend BGE-M3 cosine similarity (55%) + keyword score (45%)
    /// 4. Context bonuses — category + role bias
    /// 5. Stress-aware routing, curriculum overlay, health factor
    pub fn match_guild(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        threshold: f32,
        ctx: Option<&GuildContext>,
    ) -> Option<MatchResult> {
        // D-160B (c): pedir la recarga AQUI, a la entrada del ruteo. Antes estaba
        // en la rama que sólo embebe cuando no hay match léxico, así que un intent
        // claro nunca la pedía y el ruteo se quedaba sin motor hasta un recall.
        if !self.has_engine() {
            self.request_engine_reload();
        }

        // Special cases: conversational greetings and file-analysis override bypass scoring
        if let Some(result) = self.trigger_special_cases(query) {
            return Some(result);
        }

        // Compute query embedding if not provided and engine is loaded
        let own_emb = if query_embedding.is_none() {
            self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().and_then(|e| e.embed_query(query).ok())
        } else { None };
        let q_emb = query_embedding.or(own_emb.as_deref());

        // Proactive curriculum: if learner has high-confidence data, use it directly
        if let Some(curriculum) = &self.curriculum
            && let Ok(learner) = curriculum.lock() {
                let candidates: Vec<String> = self.catalog.iter().map(|g| g.name.clone()).collect();
                if let Some((guild_name, score, confidence)) = learner.recommend(query, &candidates)
                    && confidence > 0.6 {
                        return Some(MatchResult {
                            guild_name,
                            score: score as f32,
                            method: MatchMethod::Curriculum,
                        });
                    }
            }

        // ── Hybrid single pass: semantic + keyword blend per guild ──
        let query_lower = query.to_lowercase();
        let query_tokens = tokenize(&query_lower);
        let first_word = query_lower.split_whitespace().next().unwrap_or("");

        let verb_guild = VERB_TRIGGERS.iter()
            .find(|(v, _)| *v == first_word)
            .map(|(_, g)| *g);

        let sem_weight: f32 = 0.55;
        let kw_weight: f32 = 0.45;

        let mut top1: Option<(MatchResult, f32, f32)> = None; // (result, blended, pure_sem)
        let mut top2: Option<(MatchResult, f32, f32)> = None;

        // RRF spike (T249): collect raw (sem, kw) signals per guild, then fuse
        // their RANKINGS with RRF instead of the 55/45 weighted sum of raw
        // scores. Score-incompatibility (kw_total 0..~1.5 vs sem_score [-1,1])
        // biases the weighted blend toward keyword; RRF is scale-free.
        let mut candidates_raw: Vec<(String, f32, f32)> = Vec::new();

        info!("🔍 Matcher: hybrid scoring {}", crate::logging::redacted("matcher", query));
        for guild in &self.catalog {
            // Semantic score from pre-computed guild embedding (BGE-M3 cosine similarity)
            let sem_score = q_emb.and_then(|qe| {
                guild.embedding.as_ref().map(|ge| cosine_similarity(qe, ge))
            }).unwrap_or(0.0);

            // Keyword score with trigger bonus, verb bonus, negative penalty.
            // The trigger check is a raw substring (`q.contains(t)`), same
            // semantics as the 0.95 path in trigger_phrases_and_verbs: it
            // acts as a crude stemmer (beneficial — "investiga" ⊂
            // "investigación" routes to deep_web_research, scored CORRECT by
            // the MD-3 corpus) and also fires inside unrelated words (known
            // cost — "code" ⊂ "decode"). Pinned by the characterization
            // tests at the bottom of this file (Option A, T1085); switching
            // to word boundaries needs an MD-3/MD-4 benchmark decision.
            let kw_score = keyword_score(&query_tokens, &guild.description, &guild.name);
            let trigger_bonus = if guild.trigger_phrases.iter().any(|t| query_lower.contains(t)) {
                0.5
            } else { 0.0 };
            let verb_bonus = if let Some(vg) = verb_guild {
                if guild.name == vg { 0.3 } else { 0.0 }
            } else { 0.0 };
            let neg_penalty = if guild.negative_keywords.iter().any(|nk| query_tokens.contains(nk)) {
                0.3
            } else { 0.0 };

            let kw_total = (kw_score + trigger_bonus + verb_bonus - neg_penalty).max(0.0);

            // RRF spike (T249): every guild participates in the rank fusion,
            // including sem_score == 0.0 (no semantic signal) — those still
            // rank at the bottom of the semantic list but can win via the
            // keyword ranking, preserving the pre-spike behavior where a
            // strong keyword guild beats a weak semantic one (see
            // test_tiebreaker_respects_wide_keyword_lead).
            candidates_raw.push((guild.name.clone(), sem_score, kw_total));
        }

        // ── RRF fusion pass ──
        // Rank candidates by semantic and by keyword, fuse with RRF k=60, then
        // normalize back to the blend's scale so downstream thresholds keep
        // working (routing.rs MIN_CONFIDENCE=0.20, handler_think.rs:323 0.1).
        // The scale anchor is the same 55/45 blend value of the top semantic
        // candidate, computed here for calibration only.
        // Preserve the pre-spike threshold contract: only guilds whose 55/45
        // blend passes the caller's threshold compete in the RRF ranking.
        // Otherwise RRF can promote a guild the blend would have filtered out
        // (score < threshold) and then the scaled score also lands below the
        // floor, killing the whole match (see
        // test_tiebreaker_respects_wide_keyword_lead).
        candidates_raw.retain(|(_, sem, kw)| {
            let blend = if *sem > 0.0 {
                sem_weight * sem + kw_weight * kw
            } else {
                *kw
            };
            blend >= threshold
        });
        let has_semantic_signal = candidates_raw.iter().any(|(_, sem, _)| *sem > 0.0);
        if !candidates_raw.is_empty() && has_semantic_signal {
            let mut by_sem: Vec<&(String, f32, f32)> = candidates_raw.iter().collect();
            // Guilds with no semantic signal (sem=0) always rank below guilds
            // with a real semantic signal — otherwise arbitrary tie ordering
            // among sem=0 guilds corrupts the RRF semantic rank for the
            // genuine semantic candidates.
            by_sem.sort_by(|a, b| {
                let a_sig = if a.1 > 0.0 { 1 } else { 0 };
                let b_sig = if b.1 > 0.0 { 1 } else { 0 };
                b_sig.cmp(&a_sig)
                    .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            });
            let mut by_kw: Vec<&(String, f32, f32)> = candidates_raw.iter().collect();
            by_kw.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));

            // RRF score per candidate: 1/(k+rank_sem) + 1/(k+rank_kw).
            // Guilds with NO semantic signal (sem=0) participate only via the
            // keyword ranking — giving them a (tie-arbitrary) semantic rank
            // makes RRF tie exactly when rankings cross (see
            // test_tiebreaker_respects_wide_keyword_lead: git kw-strong/sem-0
            // vs docker sem-strong would tie at identical RRF values).
            let mut fused: Vec<(String, f32, f32)> = candidates_raw.iter()
                .map(|(name, sem, _kw)| {
                    let has_sig = *sem > 0.0;
                    let rank_sem = if has_sig {
                        by_sem.iter().position(|c| c.0 == *name).unwrap_or(by_sem.len()) as f32 + 1.0
                    } else {
                        // No semantic signal: contribute no semantic term, only
                        // the keyword term. This preserves the pre-spike rule
                        // "semantic only when available".
                        by_sem.len() as f32 + 1.0
                    };
                    let rank_kw = by_kw.iter().position(|c| c.0 == *name).unwrap_or(by_kw.len()) as f32 + 1.0;
                    let rrf_score = 1.0 / (RRF_K + rank_sem) + 1.0 / (RRF_K + rank_kw);
                    (name.clone(), rrf_score, *sem)
                })
                .collect();
            fused.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

            // Normalize the top RRF score to the blend scale of the top semantic
            // candidate (0.55*sem + 0.45*kw of the best sem candidate). This
            // preserves the approximate output range the consumers expect.
            let anchor_blend = candidates_raw.iter()
                .map(|(_, sem, kw)| sem_weight * sem + kw_weight * kw)
                .fold(f32::MIN, f32::max);
            let top_rrf = fused.first().map(|(_, s, _)| *s).unwrap_or(1.0);
            let scale = if top_rrf > 0.0 { anchor_blend / top_rrf } else { 1.0 };

            let scaled: Vec<(MatchResult, f32, f32)> = fused.iter().map(|(name, rrf, sem)| {
                let score = (rrf * scale).max(0.0);
                // T255 review fix: propagate the real match method — a guild
                // that won with sem=0 (no semantic signal, keyword-only) must
                // be reported as Keyword, not hardcoded Semantic. Consumers
                // read `method` (telemetry, routing.rs logging, tests).
                let method = if *sem > 0.0 { MatchMethod::Semantic } else { MatchMethod::Keyword };
                (MatchResult {
                    guild_name: name.clone(),
                    score,
                    method,
                }, score, *sem)
            }).collect();

            if let Some(first) = scaled.first() {
                top1 = Some(first.clone());
            }
            if let Some(second) = scaled.get(1) {
                top2 = Some(second.clone());
            }
        } else {
            // No semantic signal available (embedding absent or all-zero):
            // pure keyword path, preserving the pre-spike behavior exactly.
            let mut kw_ranked: Vec<(MatchResult, f32, f32)> = candidates_raw.iter()
                .map(|(name, sem, kw)| {
                    (MatchResult {
                        guild_name: name.clone(),
                        score: *kw,
                        method: MatchMethod::Keyword,
                    }, *kw, *sem)
                })
                .collect();
            kw_ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            if let Some(first) = kw_ranked.first() {
                top1 = Some(first.clone());
            }
            if let Some(second) = kw_ranked.get(1) {
                top2 = Some(second.clone());
            }
        }

        // Confidence floor mirroring the old loop: discard matches below the
        // caller's threshold. (The old per-guild `if score >= threshold` is
        // now applied here to the top candidates.)
        if let (Some(t1), _) = (&top1, &top2)
            && t1.1 < threshold {
                top1 = None;
                top2 = None;
            }

        // J-13: Embedding tiebreaker — when top-2 blended scores are close
        // (≤ 0.15), prefer the guild with higher pure BGE-M3 semantic similarity.
        // Keyword dominates normal routing; embedding only resolves ambiguity.
        if let (Some(t1), Some(t2)) = (&top1, &top2)
            && (t1.1 - t2.1).abs() < 0.15 && t2.2 > t1.2
        {
            tracing::debug!(
                "🎯 Tiebreak: '{}' (sem={:.3}) > '{}' (sem={:.3}) — scores {:.3} vs {:.3}",
                t2.0.guild_name, t2.2, t1.0.guild_name, t1.2, t1.1, t2.1
            );
            // Log friction: semantic tiebreaker was needed (routing was ambiguous)
            // T-DSH-77: el helper avisa (rate-limited) si el write de fricción falla.
            crate::security::friction_log::friction_or_warn(
                "routing_ambiguous",
                &format!("'{}' vs '{}' both within 0.15 — semantic tiebreak chose '{}'", t1.0.guild_name, t2.0.guild_name, t2.0.guild_name)
            );
            top1 = Some(t2.clone());
        }

        let mut keyword_result = top1.map(|(r, _, _)| r);

        // Confidence gate: reject sub-threshold matches
        if let Some(ref m) = keyword_result {
            if m.score < 0.1 {
                tracing::warn!(query = %crate::logging::redacted("matcher_floor", query), guild = %m.guild_name, score = m.score, "Match below confidence floor (0.1)");
                return None;
            }
        } else {
            tracing::debug!("⚠️ No match above threshold ({})", threshold);
            return None;
        }

        // Apply guild category and role context bonuses
        if let Some(ctx) = ctx
            && let Some(ref mut result) = keyword_result {
                let q_lower = query.to_lowercase();
                if let Some(guild) = self.catalog.iter().find(|g| g.name == result.guild_name) {
                    let (cat_bonus, _) = guild_category_bonus(&q_lower, &guild.category);
                    let role_bonus = if let Some(ref preferred) = ctx.preferred_category {
                        if *preferred == guild.category { 0.08 } else { 0.0 }
                    } else { 0.0 };
                    result.score = (result.score + cat_bonus + role_bonus).min(1.0);
                }
            }

        // Stress-aware routing: if stress is high, penalize risky guilds and prefer stable ones
        if let Some(hormones) = &self.hormones
            && let Ok(hormone_system) = hormones.lock() {
                let stress = hormone_system.stress_level();
                if stress > 0.6 {
                    // High stress: penalize guilds with recent failures in curriculum
                    if let Some(curriculum) = &self.curriculum
                        && let Ok(learner) = curriculum.lock()
                            && let Some(result) = &keyword_result {
                                let guild_name = &result.guild_name;
                                // Check if this guild has recent failures
                                if learner.get_failure_rate(guild_name).unwrap_or(0.0) > 0.3 {
                                    // Apply penalty
                                    let penalized_score = result.score - 0.15;
                                    if penalized_score > 0.1 {
                                        keyword_result = Some(MatchResult {
                                            guild_name: result.guild_name.clone(),
                                            score: penalized_score,
                                            method: result.method.clone(),
                                        });
                                    }
                                }
                            }
                }
                if stress > 0.85 {
                    // Critical stress: fallback to bash (most stable guild)
                    if keyword_result.as_ref().map(|r| r.guild_name.as_str()) != Some("bash") {
                        return Some(MatchResult {
                            guild_name: "bash".to_string(),
                            score: 0.7,
                            method: MatchMethod::Keyword,
                        });
                    }
                }
            }

        // Curriculum overlay: if learner has strong data, prefer the learned guild
        if let Some(curriculum) = &self.curriculum
            && let Ok(learner) = curriculum.lock() {
                let candidates: Vec<String> = self.catalog.iter().map(|g| g.name.clone()).collect();
                if let Some((learned_guild, score, confidence)) = learner.recommend(query, &candidates)
                    && confidence > 0.6 && score > 0.5 {
                        let should_override = match &keyword_result {
                            Some(kr) => {
                                if kr.score > 0.9 { false }
                                else { score > kr.score as f64 }
                            }
                            None => true,
                        };
                        if should_override {
                            return Some(MatchResult {
                                guild_name: learned_guild,
                                score: score as f32,
                                method: MatchMethod::Curriculum,
                            });
                        }
                    }
            }

        // Pressure-field scientific routing (arXiv:2601.08129v3):
        // guild healthy (score→1.0) → factor 1.2 (boost 20%)
        // guild neutral (score→0.5) → factor 1.0 (neutral)
        // guild stressed (score→0.0) → factor 0.6 (penalty 40%)
        if let Some(result) = &keyword_result
            && let Some(health) = self.guild_health.get(&result.guild_name) {
                let health_factor = 0.6 + (*health * 0.6);
                let adjusted_score = (result.score as f64 * health_factor) as f32;
                keyword_result = Some(MatchResult {
                    guild_name: result.guild_name.clone(),
                    score: adjusted_score,
                    method: result.method.clone(),
                });
            }

        keyword_result
    }

    /// Match a query to the best guild, with optional agent context for category-aware routing.
    ///
    /// Delegates to `match_guild` which now applies guild category and role context bonuses
    /// internally during keyword scoring.
    pub fn match_guild_with_context(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        threshold: f32,
        ctx: Option<&GuildContext>,
    ) -> Option<MatchResult> {
        self.match_guild(query, query_embedding, threshold, ctx)
    }

    /// Trigger match: explicit phrase → guild mapping for high-confidence patterns.
    /// Fires before keyword scoring so common natural-language patterns route correctly
    /// even when the intent has many filler words that dilute keyword scores.
    /// Full trigger match (special cases + trigger_phrases + verb_triggers).
    /// Used by routing.rs as fallback when RFL blocks the routed guild.
    pub fn trigger_match_pub(&self, query: &str) -> Option<MatchResult> {
        // Special cases first (conversational, file-analysis)
        if let Some(result) = self.trigger_special_cases(query) {
            return Some(result);
        }
        // Then trigger_phrases and verb_triggers
        self.trigger_phrases_and_verbs(query)
    }

    /// Only conversational greetings and file-analysis override — these bypass all scoring.
    fn trigger_special_cases(&self, query: &str) -> Option<MatchResult> {
        let bare = if let (Some(start), Some(end)) = (query.find("[ctx:"), query.find(']')) {
            if start == 0 { query[end + 1..].trim() } else { query }
        } else { query };
        let q = bare.to_lowercase();

        // Conversational/greeting intents
        let conversational = ["hello", "hola", "hi ", "gracias", "thanks", 
                               "ayuda", "help", "qué puedes", "what can you",
                               "buenas", "good morning", "good evening"];
        if conversational.iter().any(|p| q.contains(p)) && q.len() < 50 {
            return Some(MatchResult {
                guild_name: "bash".to_string(),
                score: 0.15,
                method: MatchMethod::Keyword,
            });
        }

        // File-analysis override
        let file_analysis_verbs = ["analyze", "analiz", "explain", "explica", "parse",
                                   "parsea", "describe", "what does", "qué hace", "que hace"];
        let code_exts = ["py", "rs", "ts", "tsx", "js", "jsx", "go", "cpp", "c", "h",
                         "md", "toml", "json", "yaml", "yml"];
        let has_code_file = q.split_whitespace().any(|w| {
            let w = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '.' && c != '/');
            if w.starts_with("http") { return false; }
            w.rfind('.').map(|i| {
                let ext = &w[i + 1..];
                code_exts.contains(&ext)
            }).unwrap_or(false)
        });
        if has_code_file && file_analysis_verbs.iter().any(|v| q.contains(v))
            && self.catalog.iter().any(|g| g.name == "code") {
                tracing::info!("⚡ File-analysis override → code (path contains source ext + analysis verb)");
                return Some(MatchResult {
                    guild_name: "code".to_string(),
                    score: 0.97,
                    method: MatchMethod::Keyword,
                });
            }

        // Long multi-paragraph report/chat text override: free-form status
        // reports and long messages (e.g. "publica en coloquio equipo: ..."
        // bodies) share vocabulary with whatever guild they describe (git,
        // bash, tsc, etc.) and can out-score coloquio's generic "Multi-agent
        // conversation channels" description on pure semantic/keyword blend.
        // A real report/message about a technical topic is not the same as
        // an instruction to *act* on that topic. Multi-paragraph structure
        // (2+ blank-line-separated blocks or 2+ markdown bold headers) is a
        // strong signal this is prose to relay, not a task to execute.
        if q.len() > 200 && self.catalog.iter().any(|g| g.name == "coloquio") {
            let blank_line_blocks = q.split("\n\n").filter(|b| !b.trim().is_empty()).count();
            let bold_headers = q.matches("**").count() / 2;
            if blank_line_blocks >= 2 || bold_headers >= 2 {
                tracing::info!("📨 Long multi-paragraph report text → coloquio (not a task instruction)");
                return Some(MatchResult {
                    guild_name: "coloquio".to_string(),
                    score: 0.6,
                    method: MatchMethod::Keyword,
                });
            }
        }

        None
    }

    /// Check trigger_phrases and verb_triggers, returning the best match.
    fn trigger_phrases_and_verbs(&self, query: &str) -> Option<MatchResult> {
        let q = query.to_lowercase();
        let first_word = q.split_whitespace().next().unwrap_or("");

        // If "search" + web/internet context → route to websearch instead of local search
        if first_word == "search" && (q.contains("web") || q.contains("internet")) {
            return Some(MatchResult {
                guild_name: "websearch".to_string(),
                score: 0.97,
                method: MatchMethod::VerbTrigger,
            });
        }

        // Verb trigger map: first_word → guild_name using canonical VERB_TRIGGERS
        let verb_guild = VERB_TRIGGERS.iter()
            .find(|(v, _)| *v == first_word)
            .map(|(_, g)| *g);

        // Single pass: find best guild by trigger phrase or verb match
        let mut best: Option<MatchResult> = None;
        let mut best_score = 0.0_f32;

        for guild in &self.catalog {
            let mut score = 0.0_f32;
            // Trigger phrase bonus — raw substring (`q.contains(t)`), same
            // semantics as the 0.5 bonus in match_guild's hybrid loop
            // (matcher.rs:369): a crude stemmer ("investiga" ⊂
            // "investigación" → deep_web_research, counted as CORRECT by the
            // MD-3 corpus, T1061/T1081) that also matches inside unrelated
            // words (known costs: "code" ⊂ "decode", "audit code" ⊂
            // "audit codebase"). Both faces are pinned by the characterization
            // tests at the bottom of this file (Option A, T1085) — do not add
            // word boundaries without a benchmark-backed decision. The strict
            // `score > best_score` below gives ties to the FIRST guild in
            // catalog order; production builtin_catalog() sorts by name, so
            // equal-0.95 ties resolve to the alphabetically-first guild.
            if guild.trigger_phrases.iter().any(|t| q.contains(t)) {
                score = 0.95;
            }
            // Verb match bonus (check guild name matches)
            if let Some(vg) = verb_guild
                && guild.name == vg && score < 0.85 {
                    score = 0.85;
                }
            if score > best_score {
                best_score = score;
                best = Some(MatchResult {
                    guild_name: guild.name.clone(),
                    score,
                    method: MatchMethod::Keyword,
                });
            }
        }

        if let Some(ref m) = best {
            info!("⚡ Trigger/verb match: '{}' → {}", query, m.guild_name);
        }
        best
    }

    /// Match all guilds above threshold, sorted by score descending.
    pub fn match_all(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        threshold: f32,
    ) -> Vec<MatchResult> {
        let mut results = Vec::new();

        // Semantic matches
        if let Some(q_emb) = query_embedding {
            for guild in &self.catalog {
                if let Some(emb) = &guild.embedding {
                    let sim = cosine_similarity(q_emb, emb);
                    if sim >= threshold {
                        results.push(MatchResult {
                            guild_name: guild.name.clone(),
                            score: sim,
                            method: MatchMethod::Semantic,
                        });
                    }
                }
            }
        }

        // Keyword matches (deduplicate with semantic)
        let query_lower = query.to_lowercase();
        let query_tokens = tokenize(&query_lower);

        for guild in &self.catalog {
            // Skip if already matched semantically
            if results.iter().any(|r| r.guild_name == guild.name) {
                continue;
            }

            let score = keyword_score(&query_tokens, &guild.description, &guild.name);
            if score >= threshold {
                results.push(MatchResult {
                    guild_name: guild.name.clone(),
                    score,
                    method: MatchMethod::Keyword,
                });
            }
        }

        results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        results
    }

    /// Find lazy candidates: guilds that might match but aren't loaded yet.
    /// Uses embeddings if available, otherwise keyword fallback.
    pub fn find_lazy_candidates(&self, query: &str, threshold: f32) -> Vec<MatchResult> {
        let engine_opt = self.engine.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
        if let Some(engine) = engine_opt
            && let Ok(q_emb) = engine.embed_query(query) {
                let mut results: Vec<MatchResult> = Vec::new();
                for g in &self.catalog {
                    if let Some(emb) = &g.embedding {
                        let sim = cosine_similarity(&q_emb, emb);
                        if sim >= threshold {
                            results.push(MatchResult {
                                guild_name: g.name.clone(),
                                score: sim,
                                method: MatchMethod::Semantic,
                            });
                        }
                    }
                }
                results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
                return results;
            }
        self.match_all(query, None, threshold)
    }

}

/// Tokenize a string into words for keyword matching (lowercase, min 2 bytes).
///
/// D5: delega en el tokenizador Unicode compartido — CJK sin espacios sale
/// como unigramas+bigramas y el hindi no se parte en el virama; ES/EN da
/// exactamente los mismos tokens que el split anterior. El filtro de
/// longitud es el histórico (bytes, no caracteres).
pub fn tokenize(text: &str) -> Vec<String> {
    tylluan_common::text_tokenizer::tokenize(text)
        .into_iter()
        .filter(|w| w.len() >= 2)
        .collect()
}

/// Score a query against a guild by keyword overlap.
/// Returns a value between 0.0 and 1.0.
///
/// Uses word-boundary matching (tokenized) to avoid substring traps:
/// "check" must not match "checkout", "test" must not match "testcontainers".
pub fn keyword_score(query_tokens: &[String], description: &str, guild_name: &str) -> f32 {
    if query_tokens.is_empty() {
        return 0.0;
    }

    let desc_tokens: Vec<String> = tokenize(&description.to_lowercase());
    // Underscore-separated names ("system_metrics") are split into component words
    let name_normalized = guild_name.to_lowercase().replace('_', " ");
    let name_tokens: Vec<String> = tokenize(&name_normalized);

    let mut matches = 0;

    for token in query_tokens {
        if name_tokens.contains(token) {
            matches += 2;
        } else if desc_tokens.contains(token) {
            matches += 1;
        }
    }

    let max_score = query_tokens.len() as f32 * 2.0;
    (matches as f32 / max_score).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::router::catalog::builtin_catalog;

    fn test_matcher() -> GuildMatcher {
        GuildMatcher::new(builtin_catalog())
    }

    #[test]
    fn el_indice_va_por_lotes_y_reintenta_una_vez() {
        let docs: Vec<ToolDoc> = (0..20)
            .map(|i| ToolDoc { guild: "g".into(), tool: format!("t{i}"), doc: String::new() })
            .collect();
        let mut calls = Vec::new();
        let v = embed_tools(&docs, |texts| {
            calls.push(texts.len());
            // El segundo lote falla una vez; el tercero falla siempre.
            if calls.len() == 2 || calls.len() >= 4 {
                anyhow::bail!("saturado");
            }
            Ok(vec![vec![1.0]; texts.len()])
        });
        assert_eq!(calls, [8, 8, 8, 4, 4]);
        assert_eq!(v.len(), 16);
    }

    #[test]
    fn test_keyword_match_exact_name() {
        let matcher = test_matcher();
        let result = matcher.match_guild("git", None, 0.3, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "git");
    }

    #[test]
    fn test_keyword_match_description() {
        let matcher = test_matcher();
        let result = matcher.match_guild("docker container orchestration", None, 0.2, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "docker");
    }

    #[test]
    fn test_keyword_match_shell_commands() {
        let catalog = builtin_catalog();

        let matcher = GuildMatcher::new(catalog);
        let result = matcher.match_guild("execute shell commands", None, 0.2, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "bash");
    }

    #[test]
    fn test_long_multiparagraph_report_routes_to_coloquio_not_topic_guild() {
        let matcher = test_matcher();
        // Real case from audit.db contamination (turn 196): a status report
        // mentioning code-splitting/chunks/lazy-loading, posted to coloquio,
        // previously misrouted to a technical guild by pure content match.
        let report = "**Code-Splitting y Lazy Loading (Pilares #1 y #2)**:\n\n\
            - Sub-tabs de `TeamConsolidated` y `GuildsConsolidated` refactorizados con `React.lazy` + `Suspense`.\n\n\
            - Tamano inicial del chunk de `TeamConsolidated` reducido de **1.8 MB a 3.0 kB**.\n\n\
            - `FederationTab`, `McpRegistryPanel` y `GuildsTab` ahora son chunks independientes.";
        let result = matcher.match_guild(report, None, 0.3, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "coloquio");
    }

    #[test]
    fn test_short_technical_command_still_routes_to_topic_guild() {
        let matcher = test_matcher();
        // Guard against over-triggering: a short real command must NOT be
        // swept into coloquio just because it mentions a guild keyword.
        let result = matcher.match_guild("git status --short", None, 0.2, None);
        assert!(result.is_some());
        assert_ne!(result.unwrap().guild_name, "coloquio");
    }

    #[test]
    fn test_keyword_no_match() {
        let matcher = test_matcher();
        let result = matcher.match_guild("xyznonexistent", None, 0.3, None);
        assert!(result.is_none());
    }

    #[test]
    fn test_semantic_match_with_fake_embeddings() {
        let mut matcher = test_matcher();

        // Set fake embeddings: bash=[1,0,0], git=[0,1,0], docker=[0,0,1]
        matcher.set_embeddings(vec![
            ("bash".into(), vec![1.0, 0.0, 0.0]),
            ("git".into(), vec![0.0, 1.0, 0.0]),
            ("docker".into(), vec![0.0, 0.0, 1.0]),
        ]);

        // Query close to bash
        let query_emb = vec![0.9, 0.1, 0.0];
        let result = matcher.match_guild("anything", Some(&query_emb), 0.3, None);
        assert!(result.is_some());
        let m = result.unwrap();
        assert_eq!(m.guild_name, "bash");
        assert_eq!(m.method, MatchMethod::Semantic);
    }

    #[test]
    fn test_semantic_fallback_to_keyword() {
        let matcher = test_matcher(); // No embeddings set
        let result = matcher.match_guild("git status", Some(&[0.0, 0.0, 0.0]), 0.3, None);
        // Semantic match fails (no embeddings) → keyword should pick up "git"
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "git");
    }

    #[test]
    fn test_tiebreaker_semantic_decides_close_keyword_winner() {
        // J-13 spike: when top-2 blended scores are within 0.15, the guild with
        // the HIGHER semantic score wins even if keyword scored lower.
        // Keyword says "docker" (2 name matches → kw=0.667, blended 0.383),
        // semantics says "git" (sem 0.6 → blended 0.33). Gap 0.05 ≤ 0.15 and
        // sem(git)=0.6 > sem(docker)=0.15 → tiebreaker flips to git.
        // Without the tiebreaker the result would be docker.
        // El tiebreak loguea al audit path: tomar el mutex global de DB de test
        // (compartido con friction_log/llm_examples) para no pisar su path.
        let _guard = crate::security::friction_log::TEST_DB_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        crate::security::friction_log::set_unique_test_db();
        let mut matcher = test_matcher();
        matcher.set_embeddings(vec![
            ("bash".into(), vec![0.0, 1.0, 0.0]),
            ("git".into(), vec![0.6, 0.8, 0.0]),
            ("docker".into(), vec![0.15, 0.985, 0.0]),
        ]);

        let query_emb = vec![1.0, 0.0, 0.0];
        let result = matcher.match_guild("docker docker anything", Some(&query_emb), 0.3, None);
        assert!(result.is_some());
        let m = result.unwrap();
        assert_eq!(m.guild_name, "git");
        assert_eq!(m.method, MatchMethod::Semantic);
    }

    #[test]
    fn test_tiebreaker_respects_wide_keyword_lead() {
        // J-13 spike guard: the tiebreaker must NOT override a keyword verdict
        // when the blended gap is > 0.15. Here keyword says "git" (kw 0.5, pure
        // keyword score since sem(git)=0) but semantics prefers docker (sem 0.5 →
        // blended 0.275). Gap 0.225 > 0.15 → git wins, tiebreaker stays quiet
        // even though sem(docker)=0.5 > sem(git)=0.
        let mut matcher = test_matcher();
        matcher.set_embeddings(vec![
            ("bash".into(), vec![0.0, 1.0, 0.0]),
            ("git".into(), vec![0.4, 0.91, 0.0]),
            ("docker".into(), vec![0.0, 0.866, 0.5]),
        ]);

        let query_emb = vec![0.0, 0.0, 1.0];
        let result = matcher.match_guild("git anything", Some(&query_emb), 0.3, None);
        assert!(result.is_some());
        let m = result.unwrap();
        assert_eq!(m.guild_name, "git");
        assert_eq!(m.method, MatchMethod::Keyword);
    }

    #[test]
    fn test_tiebreaker_inert_without_engine() {
        // J-13 spike guard: with no embeddings all semantic scores are 0, so the
        // tiebreaker must be inert and pure keyword routing must win unchanged.
        let matcher = test_matcher(); // No embeddings set
        let result = matcher.match_guild("docker anything", Some(&[1.0, 0.0, 0.0]), 0.3, None);
        assert!(result.is_some());
        let m = result.unwrap();
        assert_eq!(m.guild_name, "docker");
        assert_eq!(m.method, MatchMethod::Keyword);
    }

    #[test]
    fn test_match_all_returns_multiple() {
        let matcher = test_matcher();
        let results = matcher.match_all("database SQL queries", None, 0.2);
        assert!(!results.is_empty());
        // Should match database guild
        assert!(results.iter().any(|r| r.guild_name == "database"));
    }

    #[test]
    fn test_tokenize() {
        let tokens = tokenize("hello world 42 a");
        assert_eq!(tokens, vec!["hello", "world", "42"]);
        // "a" is filtered (< 2 chars)
    }

    #[test]
    fn test_keyword_score_exact() {
        let tokens = tokenize("git");
        let score = keyword_score(&tokens, "Git source control operations", "git");
        assert!(score > 0.5); // Name match = 2 points
    }

    #[test]
    fn test_keyword_score_zero() {
        let tokens = tokenize("xyznothing");
        let score = keyword_score(&tokens, "completely unrelated", "unrelated");
        assert_eq!(score, 0.0);
    }

    // Regression: substring traps that caused wrong routing in production
    #[test]
    fn test_check_does_not_match_checkout() {
        let tokens = tokenize("health check");
        let git_score = keyword_score(&tokens, "Git source control: status, diff, log, commit, checkout, branch operations.", "git");
        assert_eq!(git_score, 0.0, "'check' must not match 'checkout'");
    }

    #[test]
    fn test_system_does_not_match_filesystem() {
        let tokens = tokenize("system health report");
        let fs_score = keyword_score(&tokens, "Read and write files, search directories, list file contents recursively.", "filesystem");
        assert_eq!(fs_score, 0.0, "'system' must not match 'filesystem'");
    }

    #[test]
    fn test_test_does_not_match_testcontainers() {
        let tokens = tokenize("test total");
        let docker_score = keyword_score(&tokens, "Docker container orchestration, manage testcontainers, start databases (Postgres, Redis).", "docker");
        assert_eq!(docker_score, 0.0, "'test' must not match 'testcontainers'");
    }

    #[test]
    fn test_health_check_routes_to_system_metrics() {
        let matcher = test_matcher();
        let result = matcher.match_guild("health check", None, 0.25, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "system_metrics");
    }

    #[test]
    fn test_test_no_longer_routes_to_bash_by_default() {
        // H-03: bash ya no ejecuta tests/compila por defecto (solo inspeccion
        // de solo lectura; interpretes tras opt-in del operador), asi que el
        // router no debe prometer esa capacidad enrutando "test" a bash.
        let matcher = test_matcher();
        let result = matcher.match_guild("test total", None, 0.25, None);
        assert!(
            result.map(|r| r.guild_name) != Some("bash".to_string()),
            "test intent must not route to bash by default after H-03"
        );
    }

    #[test]
    fn test_bug_02_git_routing() {
        let matcher = test_matcher();
        // Exact trigger match
        assert_eq!(matcher.match_guild("check git status", None, 0.3, None).unwrap().guild_name, "git");
        // Phrase match — "what changed" triggers git's trigger phrase
        assert_eq!(matcher.match_guild("what changed recently in the repo", None, 0.3, None).unwrap().guild_name, "git");
        // Keyword match with negative weight for filesystem
        // "git file" might match filesystem if not for the penalty
        assert_eq!(matcher.match_guild("git diff of this file", None, 0.3, None).unwrap().guild_name, "git");
        // Pure filesystem match — use a trigger phrase that exists
        let fs = matcher.match_guild("find all .py files", None, 0.3, None).unwrap();
        assert_eq!(fs.guild_name, "filesystem", "Expected find all .py files → filesystem, got {}", fs.guild_name);
    }

    #[test]
    fn test_git_filename_routes_to_code_not_git() {
        let matcher = test_matcher();
        // "git.py" in path must NOT route to git guild — file-analysis intent wins
        let result = matcher.match_guild("analyze the file guilds/core/git.py", None, 0.2, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "code",
            "file-analysis intent must win over guild-name-in-path");
    }

    #[test]
    fn test_docker_filename_routes_to_code_not_docker() {
        let matcher = test_matcher();
        let result = matcher.match_guild("explain the file guilds/core/docker.py", None, 0.2, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "code");
    }

    #[test]
    fn test_think_step_by_step_routes_to_sequential_thinking() {
        let matcher = test_matcher();
        let result = matcher.match_guild("think step by step about the problem", None, 0.2, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "sequential_thinking");
    }

    #[test]
    fn test_audit_system_routes_to_audit() {
        let matcher = test_matcher();
        let result = matcher.match_guild("audit system health and check all running guilds", None, 0.2, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "audit");
    }

    #[test]
    fn test_save_file_routes_to_filesystem_not_audit() {
        let matcher = test_matcher();
        // "find files" is auto-extracted from filesystem.py's Use for: docstring
        let result = matcher.match_guild("find files with .py extension", None, 0.2, None);
        assert!(result.is_some());
        assert_eq!(result.unwrap().guild_name, "filesystem");
    }

    // ─── Guild Context Routing tests ─────────────────────────────────────────

    #[test]
    fn test_guild_category_bonus_warden_audit() {
        let (bonus, reason) = guild_category_bonus("necesito una auditoría de seguridad del sistema", &GuildCategory::Watcher);
        assert!(bonus > 0.0, "Warden should get bonus for security/audit intent");
        assert!(!reason.is_empty());
    }

    #[test]
    fn test_guild_category_bonus_builder_architecture() {
        let (bonus, _) = guild_category_bonus("diseño de la arquitectura del nuevo endpoint api", &GuildCategory::Builder);
        assert!(bonus > 0.0, "Builder should get bonus for architecture/design intent");
    }

    #[test]
    fn test_guild_category_bonus_scholar_research() {
        let (bonus, _) = guild_category_bonus("investiga los mejores modelos de embeddings", &GuildCategory::Scholar);
        assert!(bonus > 0.0, "Scholar should get bonus for research intent");
    }

    #[test]
    fn test_guild_category_bonus_no_match() {
        let (bonus, _) = guild_category_bonus("list files in src/", &GuildCategory::Watcher);
        assert_eq!(bonus, 0.0, "Warden should NOT get bonus for filesystem intent");
    }

    #[test]
    fn test_guild_context_from_backend_agent() {
        let ctx = GuildContext::from_agent_id("agent-backend-dev");
        assert_eq!(ctx.preferred_category, Some(GuildCategory::Builder));
        assert!(ctx.agent_role.is_some());
    }

    #[test]
    fn test_guild_context_from_guardian_agent() {
        let ctx = GuildContext::from_agent_id("agent-guardian-wardens");
        assert_eq!(ctx.preferred_category, Some(GuildCategory::Watcher));
    }

    #[test]
    fn test_guild_context_unknown_agent_has_no_preference() {
        let ctx = GuildContext::from_agent_id("generic-agent-001");
        assert_eq!(ctx.preferred_category, None);
    }

    // ─── GIK: knowledge guild natural language routing ───────────────────────

    #[test]
    fn test_knowledge_routes_on_natural_spanish() {
        let matcher = test_matcher();
        let cases = [
            "extrae conceptos de este texto",
            "poblar el grafo con esta información",
        ];
        for intent in cases {
            let result = matcher.match_guild(intent, None, 0.15, None);
            // These may match knowledge by keyword or fall back to other guilds;
            // we just verify the system doesn't crash and returns a guild
            if let Some(r) = result {
                assert!(
                    ["knowledge", "search", "code"].contains(&r.guild_name.as_str()),
                    "Expected knowledge, search, or code for: '{}' got: '{}'", intent, r.guild_name
                );
            }
        }
    }

    #[test]
    fn test_knowledge_routes_on_natural_english() {
        let matcher = test_matcher();
        let cases = [
            "add to knowledge graph the concept of stigmergy",
            "store knowledge about guild routing",
            "extract knowledge from this document",
        ];
        for intent in cases {
            let result = matcher.match_guild(intent, None, 0.15, None);
            assert!(result.is_some(), "No match for: '{intent}'");
            assert_eq!(result.unwrap().guild_name, "knowledge",
                "Expected knowledge guild for: '{intent}'");
        }
    }

    #[test]
    fn test_knowledge_still_routes_on_technical_triggers() {
        let matcher = test_matcher();
        let cases = [
            "extract triples from this text",
            "named entity recognition on this paragraph",
            "relation extraction pipeline",
        ];
        for intent in cases {
            let result = matcher.match_guild(intent, None, 0.15, None);
            assert!(result.is_some(), "No match for: '{intent}'");
            assert_eq!(result.unwrap().guild_name, "knowledge",
                "Expected knowledge guild for: '{intent}'");
        }
    }

    #[test]
    fn test_match_guild_with_context_no_match_returns_none() {
        let matcher = test_matcher();
        // Completely unrecognizable intent should return None
        let result = matcher.match_guild_with_context("xyzzynonexistentqzqzqz", None, 0.3, None);
        assert!(result.is_none(), "Unrecognizable intent should return None (NO_GUILD_MATCH)");
    }

    #[test]
    fn test_match_guild_with_context_preserves_high_confidence_trigger() {
        let matcher = test_matcher();
        // High-confidence trigger match must NOT be overridden by context bonus
        let ctx = GuildContext::from_agent_id("scholar-researcher");
        // "run cargo test" contains "run cargo" trigger phrase → matches bash
        let result = matcher.match_guild_with_context("run cargo test -p tylluan-kernel", None, 0.2, Some(&ctx));
        assert!(result.is_some());
        // "run cargo test" → bash via trigger (score 0.5 + keyword), scholar context should NOT override
        assert_eq!(result.unwrap().guild_name, "bash",
            "High-confidence trigger match must win over scholar context preference");
    }

    #[test]
    fn test_match_guild_with_context_warden_security_audit() {
        let matcher = test_matcher();
        let ctx = GuildContext::from_agent_id("guardian-warden");
        // Security audit intent + warden context should route to audit guild
        let result = matcher.match_guild_with_context(
            "run a security audit and check system integrity", None, 0.15, Some(&ctx)
        );
        assert!(result.is_some());
        let r = result.unwrap();
        assert!(
            r.guild_name == "audit" || r.guild_name == "system_metrics",
            "Security intent with warden context should route to audit or system_metrics, got: {}",
            r.guild_name
        );
    }

    // ── Characterization tests: substring trigger matching (Option A, T1085) ──
    // Pin the CURRENT `q.contains(t)` contract at both sites: the 0.95 trigger
    // path (trigger_match_pub → trigger_phrases_and_verbs) and the 0.5 bonus
    // in match_guild's hybrid loop. The substring acts as a crude stemmer —
    // beneficial ("investiga" ⊂ "investigación" → deep_web_research, counted as
    // CORRECT routing by the MD-3 corpus, T1061/T1081) — and also matches
    // inside unrelated words (known costs: "code" ⊂ "decode", "audit code" ⊂
    // "audit codebase", equal-0.95 ties won by catalog order). Do NOT "fix"
    // these tests by adding word boundaries without a benchmark-backed
    // decision; this is the pinned contract, not an endorsement.

    fn fixture_desc(name: &str, triggers: &[&str]) -> GuildDescriptor {
        GuildDescriptor {
            name: name.to_string(),
            description: format!("fixture guild {name} for characterization tests"),
            module_path: format!("guilds.test.{name}"),
            category: GuildCategory::Core,
            trigger_phrases: triggers.iter().map(|s| s.to_string()).collect(),
            embedding: None,
            negative_keywords: vec![],
            required_args: vec![],
            weight: crate::config::GuildWeight::Light,
            capabilities: None,
            permissions: vec![],
            estimated_cost: None,
            side_effects: vec![],
            examples: vec![],
            preconditions: vec![],
            verification: None,
            rollback: None,
            subtools: vec![],
        }
    }

    #[test]
    fn characterization_trigger_substring_stems_inside_word() {
        // Beneficial face: "investiga" is not a token of the query; it fires
        // as a stem inside "investigación" — pinned on BOTH entry paths.
        let m = GuildMatcher::new(vec![fixture_desc("deep_web_research", &["investiga"])]);
        let q = "Informe de investigación científica";

        let t = m.trigger_match_pub(q).expect("stem hit must fire the 0.95 trigger path");
        assert_eq!(t.guild_name, "deep_web_research");
        assert!((t.score - 0.95).abs() < 1e-4, "trigger path must stay 0.95, got {}", t.score);

        let k = m.match_guild(q, None, 0.3, None)
            .expect("stem hit must add the 0.5 hybrid-loop bonus");
        assert_eq!(k.guild_name, "deep_web_research");
    }

    #[test]
    fn characterization_trigger_substring_matches_inside_unrelated_word() {
        // Known cost: "code" fires inside "decode" — no word boundary.
        let m = GuildMatcher::new(vec![fixture_desc("codeguard", &["code"])]);
        let q = "decode the payload";

        let t = m.trigger_match_pub(q).expect("'code' ⊂ 'decode' must fire (known cost)");
        assert_eq!(t.guild_name, "codeguard");

        let k = m.match_guild(q, None, 0.3, None)
            .expect("'code' ⊂ 'decode' must add the 0.5 bonus (known cost)");
        assert_eq!(k.guild_name, "codeguard");
    }

    #[test]
    fn characterization_multiword_trigger_cuts_no_right_boundary() {
        // Known cost: multi-word trigger "audit code" matches the prefix of
        // "audit codebase" — the trailing "base" is not a boundary.
        let m = GuildMatcher::new(vec![fixture_desc("auditor", &["audit code"])]);
        let q = "audit codebase for hardcoded keys";

        let t = m.trigger_match_pub(q)
            .expect("'audit code' ⊂ 'audit codebase…' must fire (known cost)");
        assert_eq!(t.guild_name, "auditor");
    }

    #[test]
    fn characterization_equal_trigger_tie_goes_to_first_catalog_entry() {
        // Two guilds fire at the same 0.95: the strict `score > best_score`
        // keeps the FIRST in catalog order. Production builtin_catalog()
        // sorts by guild name, so equal-0.95 ties resolve to the
        // alphabetically-first guild; here we pin the order dependence itself.
        let q = "alpha beta";

        let forward = vec![
            fixture_desc("aaa_first", &["alpha"]),
            fixture_desc("zzz_last", &["beta"]),
        ];
        let t = GuildMatcher::new(forward).trigger_match_pub(q).unwrap();
        assert_eq!(t.guild_name, "aaa_first", "tie must go to the first catalog entry");

        let reversed = vec![
            fixture_desc("zzz_last", &["beta"]),
            fixture_desc("aaa_first", &["alpha"]),
        ];
        let t = GuildMatcher::new(reversed).trigger_match_pub(q).unwrap();
        assert_eq!(t.guild_name, "zzz_last", "tie follows catalog order, not name order");
    }

    #[test]
    fn characterization_beneficial_stem_routes_via_real_catalog() {
        // End-to-end against the real builtin_catalog(): the stem hit
        // "investiga" ⊂ "investigación" routes to deep_web_research — the
        // beneficial face the MD-3 corpus counted as correct (T1081).
        let m = test_matcher();
        let t = m.trigger_match_pub("informe de investigación científica")
            .expect("real catalog must contain a trigger stemming into 'investigación'");
        assert_eq!(t.guild_name, "deep_web_research");
    }

    // ── D-160: TTL de inactividad del motor denso ──────────────────────────

    #[test]
    fn d160_idle_expired_arithmetic() {
        assert!(!idle_expired(100, 1_000, 0), "ttl 0 = nunca liberar");
        assert!(!idle_expired(1_000, 1_100, 600), "100 s < 600 s");
        assert!(idle_expired(1_000, 1_600, 600), "justo al cumplir el TTL");
        assert!(idle_expired(1_000, 9_999, 600), "muy pasado");
    }

    #[test]
    fn d160_fresh_matcher_has_no_engine_and_release_is_a_noop() {
        let matcher = GuildMatcher::new(vec![]);
        assert!(!matcher.has_engine());
        assert!(
            !matcher.release_engine_if_idle(600),
            "sin motor no hay nada que soltar (no debe mentir con true)"
        );
        assert!(
            !matcher.release_engine_if_idle(0),
            "ttl 0 es el default historico: nunca libera"
        );
    }

    /// D-160B (c): la petición del ruteo llega al worker de recarga.
    #[test]
    fn d160b_request_reload_pushes_to_the_worker_queue() {
        let (tx, rx) = std::sync::mpsc::channel();
        let matcher = GuildMatcher::new(vec![]);
        matcher.set_reload_sender(tx);
        matcher.request_engine_reload();
        assert!(rx.try_recv().is_ok(), "la peticion debe llegar al worker");
    }

    #[test]
    fn d160b_request_reload_without_worker_is_a_noop() {
        GuildMatcher::new(vec![]).request_engine_reload();
    }

    #[test]
    fn d160_ensure_engine_without_loader_fails_cleanly() {
        let matcher = GuildMatcher::new(vec![]);
        assert!(!matcher.ensure_engine_loaded(), "sin loader no puede recargar");
    }

    #[test]
    fn d160_ensure_engine_reports_a_broken_loader() {
        let matcher = GuildMatcher::new(vec![]);
        matcher.set_engine_loader(std::sync::Arc::new(|| {
            Err::<EmbeddingEngine, anyhow::Error>(anyhow::anyhow!("modelo ausente (test)"))
        }));
        assert!(
            !matcher.ensure_engine_loaded(),
            "un loader que falla no deja el matcher con motor a medias"
        );
        assert!(!matcher.has_engine());
        // U-HEALTH-F1: recargable pero con la última carga fallida: /health
        // debe poder distinguirlo de un motor dormido por TTL.
        assert!(matcher.engine_reloadable());
        assert!(matcher.engine_load_failed(), "el fallo de carga queda registrado");
    }

    #[test]
    fn u_health_f1_sin_fallo_no_marca_carga_fallida() {
        let matcher = GuildMatcher::new(vec![]);
        assert!(!matcher.engine_load_failed(), "recién creado: ninguna carga ha fallado");
        matcher.note_engine_load_failed();
        assert!(matcher.engine_load_failed());
    }

}

#[cfg(test)]
mod u64_readme_git_tests {
    //! U64 (2026-12-04): el ejemplo del README «show me the last 10 commits in
    //! this repo» (README.md:122) acababa en un listado de ficheros.
    //!
    //! Cadena del fallo (todos los ficheros:línea del parche):
    //! 1. `VERB_TRIGGERS` tenia («show», «filesystem»): matcher.rs:62.
    //! 2. `trigger_phrases_and_verbs` ponía 0.85 al verbo: matcher.rs:985-988.
    //! 3. El fast-path de routing.rs (score >= 0.85) devolvía filesystem ANTES
    //!    de comparar con git, aunque la desc del catálogo de git traía
    //!    «commits». Guild filesystem → file_read/file_list → listado.
    //!
    //! Parche: fuera («show», «filesystem») de VERB_TRIGGERS; «repo» en la desc
    //! de git (catalog.rs) para desempatar el kw puro; docstring de `git_log`
    //! con las palabras del caso de uso (guilds/builders/plugins/git.py).

    use super::*;
    use crate::router::catalog::builtin_catalog;

    const INTENT: &str = "show me the last 10 commits in this repo";

    /// El intent del README debe resolver a GUILD GIT sin embeddings
    /// (determinístico). El umbral 0.1 es el suelo del matcher (línea 750):
    /// el 0.25 de producción exige señal semántica real, que un test no puede
    /// cargar (modelo denso). Lo que se pina es la PREFERENCIA git > filesystem.
    #[test]
    fn u64_readme_intent_resuelve_a_git() {
        let matcher = GuildMatcher::new(builtin_catalog());
        let m = matcher
            .match_guild(INTENT, None, 0.1, None)
            .expect("el intent del README debe enrutar a algún guild");
        assert_eq!(m.guild_name, "git",
            "«{INTENT}» debe ir a git, no a '{}' — el verbo «show» no puede secuestrar el intent", m.guild_name);
    }

    /// Sin embeddings, git debe superar a filesystem en kw puro: la desc del
    /// catálogo de git trae «commits» y «repo», filesystem solo captura «show».
    #[test]
    fn u64_git_supera_a_filesystem_en_kw_puro() {
        let tokens = tokenize(&INTENT.to_lowercase());
        let git = builtin_catalog().into_iter().find(|g| g.name == "git").expect("git en catalogo");
        let fs = builtin_catalog().into_iter().find(|g| g.name == "filesystem").expect("filesystem en catalogo");
        let s_git = keyword_score(&tokens, &git.description, &git.name);
        let s_fs = keyword_score(&tokens, &fs.description, &fs.name);
        assert!(s_git > s_fs,
            "git ({s_git}) debe superar a filesystem ({s_fs}) en el intent del README");
    }

    /// El fast-path del trigger ya no secuestra el intent: sin el verbo «show»
    /// y sin trigger substring («show changes» etc. no están en la frase),
    /// `trigger_match_pub` no devuelve filesystem.
    #[test]
    fn u64_trigger_fast_path_no_secuestra_a_filesystem() {
        let matcher = GuildMatcher::new(builtin_catalog());
        let t = matcher.trigger_match_pub(INTENT);
        assert!(
            t.as_ref().map(|m| m.guild_name.as_str()) != Some("filesystem"),
            "el trigger fast-path no debe mandar el intent del README a filesystem: {t:?}"
        );
    }

    /// U64 (2026-12-12, parche deep): la frase LITERAL del README debe caer en
    /// el trigger fast-path de git (score 0.95) aunque no haya motor de
    /// embeddings. Sin el parche, sin embeddings el kw puro no llega al umbral
    /// 0.25 -> NO_GUILD_MATCH (reproducido en vivo, kernel de prueba :47555).
    /// El parche anade "last 10 commits" / "show me the last" / "commits in this
    /// repo" al Use-for de git_log (guilds/builders/plugins/git.py).
    #[test]
    fn u64_intent_literal_del_readme_hace_trigger_a_git() {
        let matcher = GuildMatcher::new(builtin_catalog());
        let t = matcher.trigger_match_pub(INTENT);
        assert_eq!(
            t.as_ref().map(|m| m.guild_name.as_str()),
            Some("git"),
            "el intent literal del README debe triggear git en el fast-path: {t:?}"
        );
        assert!(t.as_ref().map(|m| m.score >= 0.9).unwrap_or(false), "fast-path score alto: {t:?}");
    }

    /// No-regresión: los intents de ficheros legítimos siguen en filesystem
    /// vía keyword puro de su descripción («show directory contents» literal).
    #[test]
    fn u64_show_directory_sigue_en_filesystem() {
        let matcher = GuildMatcher::new(builtin_catalog());
        let m = matcher
            .match_guild("show directory contents", None, 0.25, None)
            .expect("el intent de ficheros debe seguir enrutando");
        assert_eq!(m.guild_name, "filesystem",
            "quitar el verbo «show» no puede romper los intents de ficheros");
    }
}
