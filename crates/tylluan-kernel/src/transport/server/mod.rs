pub mod types;
pub mod tools;
pub mod handlers;
pub mod handler_do;
pub mod handler_remember;
pub mod handler_recall;
pub mod handler_think;
pub mod handler_graph;
pub mod handler_ingest;
pub mod handler_decide;
pub mod logic;
pub mod utils;
pub mod intent_enhancer;
pub mod background_jobs;
pub mod bootstrap;

use types::*;
use crate::registry::guild_process::GuildRegistry;
use crate::memory::silva::SilvaDB;
use crate::memory::mailbox::Mailbox;
use crate::memory::coloquio::ColoquioDb;
use crate::memory::agent_nodes::AgentNodeRouter;
use crate::router::matcher::GuildMatcher;
use crate::security::rate_limiter::RateLimiter;
use crate::security::circuit_breaker::CircuitBreaker;
use crate::transport::http::api_v1::api_journal::JournalDb;
use crate::doctor::Doctor;
use crate::hormones::HormoneSystem;
use crate::memory::agent_profile::AgentProfileStore;
use crate::mlp::MlpScorer;
use crate::mlp::replay::ReplayBuffer;

use rmcp::{
    Error as McpError,
    model::*,
    service::{Peer, RequestContext, RoleServer},
    handler::server::ServerHandler,
};
use std::sync::Arc;
use tokio::sync::RwLock;
use std::sync::Mutex;
use std::path::{Path, PathBuf};

use std::collections::{VecDeque};
use crate::transport::server::handler_recall::{RecallCache, HotContext};

/// The TylluanNexus MCP server. Routes tool calls to kernel builtins or guild proxies.
#[derive(Clone)]
pub struct TylluanServer {
    peer: Arc<RwLock<Option<Peer<RoleServer>>>>,
    pub info: ServerInfo,
    pub registry: Arc<RwLock<GuildRegistry>>,
    pub matcher: Arc<GuildMatcher>,
    pub silva: Arc<SilvaDB>,
    pub mailbox: Arc<Mailbox>,
    pub rate_limiter: Arc<RateLimiter>,
    /// Per-guild rate limiter (120 req/min). Backstop against one guild
    /// saturating guild_process/supervisor despite diverse agent_ids/IPs.
    pub guild_rate_limiter: Arc<RateLimiter>,
    pub breaker: Arc<CircuitBreaker>,
    pub doctor: Arc<Doctor>,
    pub notifier: Option<tokio::sync::broadcast::Sender<serde_json::Value>>,
    pub session_bridge: Arc<RwLock<VecDeque<BridgeEntry>>>,
    pub hormones: Arc<Mutex<HormoneSystem>>,
    pub agent_profiles: Option<Arc<Mutex<AgentProfileStore>>>,
    /// D-160 fase 2: hueco swappable (TTL + recarga bajo demanda). Antes era
    /// `Option<Arc<RerankEngine>>` fijo, y tras un recall se quedaba ~1,86 GB
    /// que el TTL del motor denso no podía tocar.
    pub reranker: Arc<crate::router::embeddings::RerankerSlot>,
    pub agent_memory: Option<Arc<crate::memory::agent_memory::AgentMemoryManager>>,
    /// Low memory mode: reduces guild timeouts by 50%.
    pub low_memory_mode: bool,
    /// Opt-in two-stage recall cascade ([silva] cascade_enabled). Set from main
    /// after construction; false keeps the legacy always-dense recall path.
    pub recall_cascade_enabled: bool,
    /// U98: ver `[silva] recall_exclude_action_echo`.
    pub recall_exclude_action_echo: bool,
    /// Opt-in gate for CoherenceGate Layer 4 calling llama_backend from every
    /// tylluan_recall ([security] coherence_gate_hybrid_enabled). Defaults to
    /// false: hybrid_classify() used to fire unconditionally, silently
    /// auto-starting a real llama-server subprocess on any recall whose
    /// trigger zone activated -- not just at night, any time of day, any
    /// agent. Contributed to a 4-day Unsloth training run being killed
    /// (Jose, 2026-08-28).
    pub coherence_gate_hybrid_enabled: bool,
    /// T-DSH-96: alcance de la penalización semántica del CoherenceGate
    /// ([security] coherence_semantic_scope). Default `"all"` = comportamiento
    /// histórico; `"conflicting_top"` es opt-in (solo fuertes en desacuerdo).
    pub coherence_gate_semantic_scope: String,
    /// T-DSH-154: política del DCR ([silva] dcr_policy). Default `"legacy"`;
    /// `"strict"` exige mismo agente, mismo tipo y similitud >= 0.95 para
    /// fusionar, y enlaza sin fusionar por debajo. Se inyecta desde main.
    pub dcr_policy: String,
    /// Opt-in gate for the DeepEvalPhase night phase ([eval] deep_eval_enabled).
    /// Defaults to false: the phase runs the J-6/J-7 DeepEval pilot as a
    /// subprocess whose llama_backend judge can auto-start a real
    /// llama-server — same class of side effect as coherence_gate_hybrid,
    /// must stay off until the human opts in.
    pub deep_eval_enabled: bool,
    /// Minimum hours between DeepEval attempts ([eval] deep_eval_interval_hours,
    /// default 24). Read by the phase each night cycle.
    pub deep_eval_interval_hours: u64,
    /// Opt-in gate for the SlmSocietyPhase night phase ([eval] slm_society_eval_enabled).
    /// Defaults to false: evaluates local SLM deliberation architectures (Arm A/B/C).
    pub slm_society_eval_enabled: bool,
    /// Minimum hours between SLM society evaluation runs ([eval] slm_society_eval_interval_hours,
    /// default 24). Read by the phase each night cycle.
    pub slm_society_eval_interval_hours: u64,
    pub recall_cache: Arc<tokio::sync::Mutex<RecallCache>>,
    pub hot_context: Arc<tokio::sync::Mutex<HotContext>>,
    pub coloquio: Option<Arc<ColoquioDb>>,
    pub node_router: Arc<AgentNodeRouter>,
    pub journal: Option<Arc<JournalDb>>,
    /// T-DSH-165 (F1): registro fiel append-only de las 4 herramientas
    /// soberanas (episodes.db en el DATA_DIR). `None` = sin registro.
    pub episodes: Option<Arc<crate::memory::episodes::EpisodeLog>>,
    pub expose_guild_tools: bool,
    pub jobs: Option<Arc<crate::memory::jobs::JobQueue>>,
    pub mlp_scorer: Option<Arc<MlpScorer>>,
    pub mlp_replay: Option<Arc<std::sync::Mutex<ReplayBuffer>>>,
    /// Read-only access to the shared background-work semaphore for
    /// observers (scheduler observation): "does at least one permit exist
    /// right now?". Acquiring remains exclusive to the background loops.
    pub background_budget: Option<Arc<crate::memory::background_budget::BackgroundBudget>>,
    /// M40-P3: last reversible action per agent_id (see ReversibleAction).
    /// In-memory only by design — survives within a kernel session; the
    /// rollback contract itself is declared in GuildDescriptor, not here.
    pub undo_log: Arc<std::sync::Mutex<std::collections::HashMap<String, ReversibleAction>>>,
    pub models_dir: PathBuf,
    /// 6th sovereign tool (ADR-021): the decision service behind `tylluan_decide`
    /// and `POST /api/v1/decide`. Built with default `[decision]` settings;
    /// `main` swaps in the real config via [`Self::set_decision_config`].
    pub decision_service: Arc<crate::router::decision::DecisionService>,
    /// Cached LightReranker instance — created once in `set_mlp` when
    /// models_dir is set, reused across all recall calls. Avoids reloading
    /// ONNX/weights on every request.
    pub light_reranker: Option<Arc<crate::router::light_reranker::LightReranker>>,
}

impl TylluanServer {
    pub fn new(
        registry: Arc<RwLock<GuildRegistry>>,
        matcher: Arc<GuildMatcher>,
        silva: Arc<SilvaDB>,
        mailbox: Arc<Mailbox>,
        doctor: Arc<Doctor>,
        node_router: Arc<AgentNodeRouter>,
    ) -> Self {
        let info = ServerInfo {
            server_info: Implementation {
                name: "tylluan-nexus-sovereign-hub".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
            capabilities: ServerCapabilities {
                tools: Some(ToolsCapability { list_changed: Some(true) }),
                prompts: Some(PromptsCapability { list_changed: Some(false) }),
                resources: Some(ResourcesCapability { subscribe: Some(false), list_changed: Some(false) }),
                ..Default::default()
            },
            ..Default::default()
        };

        let decision_service = Arc::new(crate::router::decision::DecisionService::new(
            Arc::new(RwLock::new(crate::config::TylluanConfig::default())),
            Some(silva.clone()),
        ));

        Self {
            peer: Arc::new(RwLock::new(None)),
            info,
            registry,
            matcher,
            silva,
            mailbox,
            rate_limiter: Arc::new(RateLimiter::new(Some(60))),
            guild_rate_limiter: Arc::new(RateLimiter::new(Some(120))),
            breaker: Arc::new(CircuitBreaker::new()),
            doctor,
            notifier: None,
            session_bridge: Arc::new(RwLock::new(VecDeque::with_capacity(15))),
            hormones: Arc::new(Mutex::new(HormoneSystem::new())),
            agent_profiles: None,
            reranker: Arc::new(crate::router::embeddings::RerankerSlot::new()),
            agent_memory: None,
            low_memory_mode: false,
            recall_cascade_enabled: false,
            recall_exclude_action_echo: true,
            coherence_gate_hybrid_enabled: false,
            coherence_gate_semantic_scope: "off".to_string(),
            dcr_policy: "legacy".to_string(),
            deep_eval_enabled: false,
            deep_eval_interval_hours: 24,
            slm_society_eval_enabled: false,
            slm_society_eval_interval_hours: 24,
            recall_cache: Arc::new(tokio::sync::Mutex::new(RecallCache::new(20))),
            hot_context: Arc::new(tokio::sync::Mutex::new(HotContext::new(20))),
            coloquio: None,
            node_router,
            journal: None,
            episodes: None,
            expose_guild_tools: false,
            jobs: None,
            mlp_scorer: None,
            mlp_replay: None,
            background_budget: None,
            undo_log: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            models_dir: PathBuf::from("models"),
            decision_service,
            light_reranker: None,
        }
    }

    /// T-DSH-169: migra por copia la cadena de auditoria heredada a
    /// `guild_audit.db` del DATA_DIR (no borra ni mueve el origen).
    pub fn migrate_legacy_guild_audit_chain() -> Result<Option<std::path::PathBuf>, String> {
        crate::transport::server::handler_do::audit::migrate_legacy_guild_audit_chain()
    }

    /// T-DSH-165: inyecta el registro de episodios (episodes.db del DATA_DIR).
    pub fn set_episode_log(&mut self, log: Arc<crate::memory::episodes::EpisodeLog>) {
        self.episodes = Some(log);
    }

    /// Rebuild the decision service from the loaded kernel config (`[decision]`).
    pub fn set_decision_config(&mut self, config: &crate::config::TylluanConfig) {
        self.decision_service = Arc::new(crate::router::decision::DecisionService::new(
            Arc::new(RwLock::new(config.clone())),
            Some(self.silva.clone()),
        ));
    }

    pub fn set_mlp(&mut self, scorer: MlpScorer, data_dir: &Path) {
        self.mlp_scorer = Some(Arc::new(scorer));
        self.mlp_replay = Some(Arc::new(std::sync::Mutex::new(ReplayBuffer::new(data_dir))));
        self.models_dir = data_dir.join("models");
        // Cache LightReranker now that models_dir is known.
        self.light_reranker = Some(Arc::new(
            crate::router::light_reranker::LightReranker::new(&self.models_dir),
        ));
    }

    pub fn set_jobs(&mut self, jobs: Arc<crate::memory::jobs::JobQueue>) {
        self.jobs = Some(jobs);
    }

    /// Read-only handle to the shared background-budget semaphore. Only
    /// consumers that need a non-acquiring snapshot (the Scheduler's
    /// observation path) should use it; heavy background loops receive their
    /// own clone in main.rs as before.
    pub fn set_background_budget(&mut self, budget: Arc<crate::memory::background_budget::BackgroundBudget>) {
        self.background_budget = Some(budget);
    }

    pub async fn push_to_bridge(&self, guild: &str, tool: &str, output: &str) {
        let mut bridge = self.session_bridge.write().await;
        if bridge.len() >= 15 { bridge.pop_front(); }
        let truncated = if output.chars().count() > 800 { format!("{}... [TRUNCADO]", output.chars().take(800).collect::<String>()) } else { output.to_string() };
        bridge.push_back(BridgeEntry { guild: guild.to_string(), tool: tool.to_string(), output: truncated, timestamp: chrono::Local::now().to_rfc3339() });
        self.thought(&format!("💡 Session Bridge: {guild} Result saved."), 0.9);
    }

    pub fn silva(&self) -> Arc<SilvaDB> { self.silva.clone() }
    pub fn doctor(&self) -> Arc<Doctor> { self.doctor.clone() }

    pub fn set_notifier(&mut self, tx: tokio::sync::broadcast::Sender<serde_json::Value>) {
        self.notifier = Some(tx);
    }

    pub fn notify(&self, method: &str, params: serde_json::Value) {
        if let Some(tx) = &self.notifier {
            let _ = tx.send(serde_json::json!({ "jsonrpc": "2.0", "method": method, "params": params }));
        }
    }

    pub fn thought(&self, thought: &str, confidence: f32) {
        self.notify("thought", serde_json::json!({ "thought": thought, "confidence": confidence, "timestamp": chrono::Local::now().to_rfc3339() }));
    }

    pub fn edge_added(&self, source: &str, target: &str, rel_type: &str, weight: f64) {
        self.notify("edge_added", serde_json::json!({ "source": source, "target": target, "type": rel_type, "weight": weight, "ts": chrono::Utc::now().timestamp_millis() }));
    }

    pub async fn list_prompts_internal(&self, _request: PaginatedRequestParam) -> Result<ListPromptsResult, McpError> {
        Ok(ListPromptsResult {
            prompts: vec![Prompt::new(
                "tylluan_capabilities",
                Some("What TylluanNexus can do — read this before your first call to understand the 6 sovereign tools and example intents"),
                None,
            )],
            next_cursor: None,
        })
    }

    pub async fn get_prompt_internal(&self, request: GetPromptRequestParam) -> Result<GetPromptResult, McpError> {
        if request.name != "tylluan_capabilities" {
            return Err(McpError::invalid_params("unknown prompt", None));
        }
        let text = concat!(
            "# TylluanNexus — 6 Sovereign Tools\n\n",
            "## tylluan_do\n",
            "Execute any task in natural language. The kernel routes to the right guild automatically.\n",
            "Examples:\n",
            "- tylluan_do(intent='list files in /tmp')\n",
            "- tylluan_do(intent='run git status', remember=true)\n",
            "- tylluan_do(intent='create a Python virtualenv in E:/myproject', guild='bash')\n\n",
            "## tylluan_remember\n",
            "Store information in long-term memory for future recall.\n",
            "Examples:\n",
            "- tylluan_remember(content='The API key rotates every 90 days', metadata={\"tag\":\"ops\"})\n",
            "- tylluan_remember(content='User prefers concise answers', agent_id='agent-1')\n\n",
            "## tylluan_recall\n",
            "Semantic search over long-term memory. Returns ranked results with scores.\n",
            "Examples:\n",
            "- tylluan_recall(query='what did we discuss about auth?', limit=5)\n",
            "- tylluan_recall(query='deployment steps', agent_id='agent-1')\n\n",
            "## tylluan_think\n",
            "Graph-based reasoning without side effects. Returns entities, relationships, evidence.\n",
            "Use BEFORE acting when you need to understand what the system knows about a topic.\n",
            "Examples:\n",
            "- tylluan_think(query='what is the architecture of this project?', depth=2)\n",
            "- tylluan_think(query='sovereign tools contract', chain=true)\n\n",
            "## tylluan_graph\n",
            "Direct knowledge graph operations: add triples, query paths, list neighbors.\n",
            "Examples:\n",
            "- tylluan_graph(command='stats')\n",
            "- tylluan_graph(command='add_triple', subject='auth', predicate='uses', object='JWT')\n",
            "- tylluan_graph(command='list_neighbors', entity='auth')\n\n",
            "## tylluan_decide\n",
            "Ask a bounded, typed question (choice, score or boolean) and get an answer from a closed set, or an explicit abstention. Never a permission gate.\n",
            "Examples:\n",
            "- tylluan_decide(state={\"risk\":0.2}, questions={\"route\":{\"kind\":\"choice\",\"options\":[\"local_fast\",\"human\"]}}, contract='scheduler_routing')\n\n",
            "## Workflow pattern for new sessions\n",
            "1. tylluan_think(query='<topic>') — understand what is known\n",
            "2. tylluan_recall(query='<topic>') — retrieve relevant memory\n",
            "3. tylluan_do(intent='<task>') — execute with context\n",
            "4. tylluan_remember(content='<insight>', agent_id='<your-id>') — persist what matters\n"
        );
        Ok(GetPromptResult {
            description: Some("TylluanNexus sovereign tool reference and workflow patterns".into()),
            messages: vec![PromptMessage::new_text(PromptMessageRole::User, text)],
        })
    }

    pub async fn list_resources_internal(&self, _request: PaginatedRequestParam) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult {
            resources: vec![Resource::new(
                RawResource {
                    uri: "tylluan://skills".into(),
                    name: "Tylluan Skill Catalog".into(),
                    description: Some("Example intents organized by guild — paste any of these into tylluan_do".into()),
                    mime_type: Some("text/plain".into()),
                    size: None,
                },
                None,
            ),
            Resource::new(
                RawResource {
                    uri: crate::transport::http::mcp_apps::GRAPH_APP_URI.into(),
                    name: "tylluan_knowledge_graph_canvas".into(),
                    description: Some("Interactive graph view for tylluan_graph results; stdio hosts use the text fallback.".into()),
                    mime_type: Some(crate::transport::http::mcp_apps::MCP_APP_MIME.into()),
                    size: Some(crate::transport::http::mcp_apps::GRAPH_APP_HTML.len() as u32),
                },
                None,
            ),
            ],
            next_cursor: None,
        })
    }

    pub async fn read_resource_internal(&self, request: ReadResourceRequestParam) -> Result<ReadResourceResult, McpError> {
        if request.uri == crate::transport::http::mcp_apps::GRAPH_APP_URI {
            return Ok(ReadResourceResult {
                contents: vec![ResourceContents::TextResourceContents {
                    uri: crate::transport::http::mcp_apps::GRAPH_APP_URI.into(),
                    mime_type: Some(crate::transport::http::mcp_apps::MCP_APP_MIME.into()),
                    text: crate::transport::http::mcp_apps::GRAPH_APP_HTML.into(),
                }],
            });
        }
        if request.uri != "tylluan://skills" {
            return Err(McpError::invalid_params("unknown resource uri", None));
        }
        let text = concat!(
            "# Tylluan Skill Catalog — example intents for tylluan_do\n\n",
            "## bash / shell\n",
            "- 'run ls -la in E:/myproject'\n",
            "- 'create directory E:/tmp/test'\n",
            "- 'check disk usage on C:'\n\n",
            "## git\n",
            "- 'git status in E:/myproject'\n",
            "- 'show last 5 commits'\n",
            "- 'diff HEAD~1'\n\n",
            "## filesystem\n",
            "- 'read file E:/myproject/tylluan.toml'\n",
            "- 'search for TODO in E:/myproject/src'\n",
            "- 'list all .rs files in crates/'\n\n",
            "## code\n",
            "- 'analyze E:/myproject/crates/tylluan-kernel/src/main.rs'\n",
            "- 'find all functions in handler_recall.rs'\n\n",
            "## monitor\n",
            "- 'show system resource usage'\n",
            "- 'check process list'\n\n",
            "## docker\n",
            "- 'list running containers'\n",
            "- 'show docker images'\n"
        );
        Ok(ReadResourceResult {
            contents: vec![ResourceContents::TextResourceContents {
                uri: "tylluan://skills".into(),
                mime_type: Some("text/plain".into()),
                text: text.into(),
            }],
        })
    }
}

impl ServerHandler for TylluanServer {
    fn get_info(&self) -> ServerInfo { self.info.clone() }
    fn get_peer(&self) -> Option<Peer<RoleServer>> { None }
    fn set_peer(&mut self, peer: Peer<RoleServer>) {
        let peer_store = self.peer.clone();
        tokio::spawn(async move { *peer_store.write().await = Some(peer); });
    }

    async fn list_tools(&self, _request: PaginatedRequestParam, _context: RequestContext<RoleServer>) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult { tools: self.all_tools().await, next_cursor: None })
    }

    async fn call_tool(&self, request: CallToolRequestParam, _context: RequestContext<RoleServer>) -> Result<CallToolResult, McpError> {
        self.handle_call_internal(request, tylluan_common::types::Channel::Stdio, "stdio-default").await
    }

    async fn list_prompts(&self, request: PaginatedRequestParam, _context: RequestContext<RoleServer>) -> Result<ListPromptsResult, McpError> {
        self.list_prompts_internal(request).await
    }

    async fn get_prompt(&self, request: GetPromptRequestParam, _context: RequestContext<RoleServer>) -> Result<GetPromptResult, McpError> {
        self.get_prompt_internal(request).await
    }

    async fn list_resources(&self, request: PaginatedRequestParam, _context: RequestContext<RoleServer>) -> Result<ListResourcesResult, McpError> {
        self.list_resources_internal(request).await
    }

    async fn read_resource(&self, request: ReadResourceRequestParam, _context: RequestContext<RoleServer>) -> Result<ReadResourceResult, McpError> {
        self.read_resource_internal(request).await
    }
}
