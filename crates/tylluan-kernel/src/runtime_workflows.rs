//! E2.1 (Runtime workflows, cap. D normativo + revision de arneses):
//! contrato de tipos y validacion pura de perfiles/puestos/workflows.
//! Sin motor y sin rutas nuevas: eso es E2.2/E4.
//!
//! Un puesto NO es un endpoint OpenAI ni un worker interno: lo ocupa un
//! agente completo con su propio arnes (Claude Code, Muse, opencode, pi,
//! DSH...) conectado por MCP/REST. Tylluan no lo ejecuta ni lo despierta;
//! registra encargos, artefactos, revisiones y puertas, e impone su ACL
//! solo sobre las herramientas que pasan por Tylluan.

pub mod crud;
pub mod delivery;
pub mod seed;
pub mod store;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Limite honesto que la pantalla (E6) y la doc deben mostrar tal cual.
pub const HARNESS_LIMIT_NOTE_ES: &str = "Tylluan no ejecuta ni despierta a los agentes: cada puesto lo ocupa un agente completo con su propio arnes, conectado por MCP o REST. El perfil limita las herramientas de Tylluan, no encierra al agente en su arnes ni puede obligarle a obedecer un prompt.";
pub const HARNESS_LIMIT_NOTE_EN: &str = "Tylluan does not run or wake agents: each post is held by a complete agent with its own harness, connected over MCP or REST. A profile limits Tylluan tools; it does not cage the agent inside its harness nor force it to obey a prompt.";

pub fn is_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleTier { Guest, Reader, Writer, Admin }
impl RoleTier {
    pub fn as_str(self) -> &'static str {
        match self { Self::Guest => "guest", Self::Reader => "reader", Self::Writer => "writer", Self::Admin => "admin" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind { Coordinacion, AmbitoTarea, Comprobaciones, Clon, WebLectura, Memoria, SaludAvisos, Libre }
impl ScopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coordinacion => "coordinacion", Self::AmbitoTarea => "ambito_tarea",
            Self::Comprobaciones => "comprobaciones", Self::Clon => "clon",
            Self::WebLectura => "web_lectura", Self::Memoria => "memoria",
            Self::SaludAvisos => "salud_avisos", Self::Libre => "libre",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectCeiling { Libre, Registro, Puerta }
impl EffectCeiling {
    pub fn as_str(self) -> &'static str {
        match self { Self::Libre => "libre", Self::Registro => "registro", Self::Puerta => "puerta" }
    }
}

/// Archivar un workflow en dos modos (decision de Jose via TL,
/// 2026-12-24; contrato escrito, las tareas vivas llegan en E4):
/// - `drain` (DEFECTO): no acepta tareas nuevas, pero las que ya corren
///   pueden terminar. Es lo que hace archivar sin decir modo.
/// - `stop_now` (solo si el operador humano lo pide explicitamente):
///   no acepta tareas nuevas y las que corren NO deben avanzar; E4
///   tendra que cerrarlas/cancelarlas al aplicar este modo. Hoy no hay
///   tabla de tareas: se registra el modo y la auditoria, no se finge
///   haber parado nada.
///
/// No es un interruptor global de `[workflows]`: es la eleccion del
/// operador en cada acto de archivar, con estas etiquetas en llano
/// para la pantalla (E6: dos botones, `drain` preseleccionado y
/// `stop_now` con confirmacion explicita). Reactivar (`activate`)
/// desarchiva y limpia el modo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveMode {
    #[default]
    Drain,
    StopNow,
}
impl ArchiveMode {
    pub fn as_str(self) -> &'static str {
        match self { Self::Drain => "drain", Self::StopNow => "stop_now" }
    }
    pub fn from_db(s: Option<&str>) -> Option<Self> {
        match s { Some("drain") => Some(Self::Drain),
                  Some("stop_now") => Some(Self::StopNow), _ => None }
    }
    pub fn label_es(self) -> &'static str {
        match self {
            Self::Drain => "Archivar y dejar terminar lo que corre",
            Self::StopNow => "Archivar y parar ya",
        }
    }
    pub fn label_en(self) -> &'static str {
        match self {
            Self::Drain => "Archive and let running work finish",
            Self::StopNow => "Archive and stop now",
        }
    }
}

/// Guarda de aceptacion que E4 debe consultar antes de crear una tarea
/// de un workflow: solo acepta si esta publicado y no archivado, en
/// cualquier modo de archivado.
pub fn accepts_new_tasks(archived: bool, active_version: Option<i64>) -> bool {
    !archived && active_version.is_some()
}
/// Guarda para las tareas ya vivas (E4): pueden avanzar/terminar salvo
/// archivado explicito `stop_now`. Sin archivar o en `drain`: si.
pub fn running_tasks_may_finish(archive_mode: Option<ArchiveMode>) -> bool {
    archive_mode != Some(ArchiveMode::StopNow)
}

/// Vocabulario cerrado de clases de herramienta (cap. D s3). El mapeo a
/// herramientas reales del inventario es E3; aqui no se inventan guilds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolClass {
    Lectura, Comprobacion, EscrituraAmbito, MemoriaLectura, MemoriaEscritura,
    WebLectura, SaludLectura, AvisoCrear, TareaGestion, Sandbox,
    AclConfigSecretos, RedSaliente, Bash,
}
impl ToolClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lectura => "lectura", Self::Comprobacion => "comprobacion",
            Self::EscrituraAmbito => "escritura_ambito", Self::MemoriaLectura => "memoria_lectura",
            Self::MemoriaEscritura => "memoria_escritura", Self::WebLectura => "web_lectura",
            Self::SaludLectura => "salud_lectura", Self::AvisoCrear => "aviso_crear",
            Self::TareaGestion => "tarea_gestion", Self::Sandbox => "sandbox",
            Self::AclConfigSecretos => "acl_config_secretos", Self::RedSaliente => "red_saliente",
            Self::Bash => "bash",
        }
    }
}

/// Memoria por perfil: `shared` no existe (cap. D s8); compartir es por
/// pares que el operador enciende, no propiedad del perfil que escribe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope { Profile, None }
impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self { Self::Profile => "profile", Self::None => "none" }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDef {
    pub profile_id: String,
    pub name: String,
    #[serde(default)] pub description: String,
    /// Solo lo escribe un humano (cap. D s5); la siembra lo deja vacio.
    #[serde(default)] pub prompt: String,
    #[serde(default)] pub norms: String,
    #[serde(default)] pub skills: Vec<String>,
    pub role_tier: RoleTier,
    /// None = hereda del rol de la credencial; [] = ninguna guild.
    #[serde(default)] pub guilds_allow: Option<Vec<String>>,
    #[serde(default = "default_memory_scope")] pub memory_scope: MemoryScope,
    pub scope_kind: ScopeKind,
    /// None = todas las que tier+guilds permitan.
    #[serde(default)] pub tool_classes_allow: Option<Vec<ToolClass>>,
    #[serde(default)] pub tool_classes_deny: Vec<ToolClass>,
    #[serde(default)] pub tools_allow: Vec<String>,
    #[serde(default)] pub tools_deny: Vec<String>,
    #[serde(default = "default_effect_ceiling")] pub effect_ceiling: EffectCeiling,
}
fn default_memory_scope() -> MemoryScope { MemoryScope::Profile }
fn default_effect_ceiling() -> EffectCeiling { EffectCeiling::Puerta }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind { Post, HumanGate, Subworkflow }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateKind { Efecto, Entrega }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeCondition { Always, Approved, ChangesRequested, Rejected, Error, EmptyPost, Timeout }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowNode {
    pub node_id: String,
    pub kind: NodeKind,
    #[serde(default)] pub post_id: Option<String>,
    #[serde(default)] pub gate_kind: Option<GateKind>,
    #[serde(default)] pub label: String,
    #[serde(default)] pub is_entry: bool,
    #[serde(default)] pub is_terminal: bool,
    #[serde(default)] pub pos_x: Option<f64>,
    #[serde(default)] pub pos_y: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowEdge {
    pub edge_id: String,
    pub from_node: String,
    pub to_node: String,
    /// Etiqueta en llano para pantalla; la puerta cuelga de la estructura.
    pub kind: String,
    #[serde(default = "default_condition")] pub condition: EdgeCondition,
    #[serde(default)] pub priority: i64,
    #[serde(default)] pub max_traversals: Option<i64>,
}
fn default_condition() -> EdgeCondition { EdgeCondition::Always }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDef {
    pub workflow_id: String,
    pub name: String,
    #[serde(default)] pub description: String,
    #[serde(default)] pub limit_to_step: bool,
    pub nodes: Vec<WorkflowNode>,
    pub edges: Vec<WorkflowEdge>,
}

/// Foto de un puesto para validar sin tocar la base.
#[derive(Debug, Clone, PartialEq)]
pub struct PostInfo {
    pub profile_id: Option<String>,
    pub enabled: bool,
    pub profile_enabled: bool,
    /// Agente conectado que lo ocupa (card_id en rutas viejas).
    pub connected_agent_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidationOptions {
    /// J1 (condicion TL): bloqueo por defecto si el mismo agente trabaja y
    /// revisa; solo el interruptor del operador lo relaja a aviso.
    pub strict_separation_same_agent: bool,
    pub allow_bounded_cycles: bool,
    pub human_terminal_required: bool,
    pub max_nodes: usize,
    pub max_edges: usize,
}
impl Default for ValidationOptions {
    fn default() -> Self {
        Self { strict_separation_same_agent: true, allow_bounded_cycles: true,
               human_terminal_required: true, max_nodes: 256, max_edges: 1024 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidationIssue { pub code: String, pub path: String, pub message: String }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub errors: Vec<ValidationIssue>,
    pub warnings: Vec<ValidationIssue>,
}
impl ValidationReport {
    fn finish(mut errors: Vec<ValidationIssue>, mut warnings: Vec<ValidationIssue>) -> Self {
        let key = |i: &ValidationIssue| (i.code.clone(), i.path.clone());
        errors.sort_by_key(key); warnings.sort_by_key(key);
        Self { valid: errors.is_empty(), errors, warnings }
    }
}

fn issue(code: &str, path: String, message: &str) -> ValidationIssue {
    ValidationIssue { code: code.into(), path, message: message.into() }
}

/// Huella BLAKE3 hex de la forma canonica (JSON con claves ordenadas).
pub fn content_hash<T: Serialize>(value: &T) -> String {
    let json = serde_json::to_value(value).unwrap_or(serde_json::Value::Null);
    blake3::hash(canonical_json(&json).as_bytes()).to_hex().to_string()
}
fn canonical_json(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter()
                .map(|k| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), canonical_json(&map[*k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        serde_json::Value::Array(items) =>
            format!("[{}]", items.iter().map(canonical_json).collect::<Vec<_>>().join(",")),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

pub fn validate_profile(p: &ProfileDef, confirm_admin: bool) -> ValidationReport {
    let mut errors = Vec::new();
    if !is_slug(&p.profile_id) {
        errors.push(issue("invalid_field", "profile_id".into(), "El id del perfil debe ser un slug corto."));
    }
    if p.name.is_empty() || p.name.chars().count() > 80 {
        errors.push(issue("invalid_field", "name".into(), "El nombre visible es obligatorio y corto."));
    }
    if p.description.chars().count() > 500 {
        errors.push(issue("too_large", "description".into(), "La descripcion supera el tamano permitido."));
    }
    // Cap. D s9: prompt y normas <= 8192 bytes cada uno.
    if p.prompt.len() > 8192 {
        errors.push(issue("too_large", "prompt".into(), "El prompt supera 8192 bytes."));
    }
    if p.norms.len() > 8192 {
        errors.push(issue("too_large", "norms".into(), "Las normas superan 8192 bytes."));
    }
    for (field, list) in [("skills", &p.skills), ("tools_allow", &p.tools_allow), ("tools_deny", &p.tools_deny)] {
        if list.len() > 64 || list.iter().any(|s| !is_slug(s)) {
            errors.push(issue("invalid_field", field.into(), "Lista de slugs invalida o demasiado larga."));
        }
    }
    if let Some(guilds) = &p.guilds_allow
        && (guilds.len() > 64 || guilds.iter().any(|s| !is_slug(s)))
    {
        errors.push(issue("invalid_field", "guilds_allow".into(), "Lista de guilds invalida o demasiado larga."));
    }
    if let Some(allow) = &p.tool_classes_allow
        && allow.iter().any(|c| p.tool_classes_deny.contains(c))
    {
        errors.push(issue("invalid_field", "tool_classes_deny".into(),
            "Una clase no puede estar permitida y denegada a la vez."));
    }
    if p.role_tier == RoleTier::Admin && !confirm_admin {
        errors.push(issue("invalid_field", "role_tier".into(),
            "Un perfil admin exige confirmacion expresa del operador (confirm_admin)."));
    }
    ValidationReport::finish(errors, Vec::new())
}

/// ¿Queda un ciclo dirigido tras retirar nodos/aristas segun `keep_edge`?
fn has_cycle(nodes: &[String], edges: &[(String, String)]) -> bool {
    let mut indeg: HashMap<&str, usize> = nodes.iter().map(|n| (n.as_str(), 0)).collect();
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for (from, to) in edges {
        if indeg.contains_key(from.as_str()) && indeg.contains_key(to.as_str()) {
            adj.entry(from.as_str()).or_default().push(to.as_str());
            *indeg.get_mut(to.as_str()).unwrap() += 1;
        }
    }
    let mut queue: Vec<&str> = indeg.iter().filter(|&(_, &d)| d == 0).map(|(&n, _)| n).collect();
    let mut seen = 0usize;
    while let Some(n) = queue.pop() {
        seen += 1;
        for &m in adj.get(n).map(Vec::as_slice).unwrap_or(&[]) {
            let d = indeg.get_mut(m).unwrap();
            *d -= 1;
            if *d == 0 { queue.push(m); }
        }
    }
    seen < nodes.len()
}

fn reachable(starts: &[String], edges: &[(String, String)]) -> HashSet<String> {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for (from, to) in edges { adj.entry(from.as_str()).or_default().push(to.as_str()); }
    let mut seen: HashSet<String> = starts.iter().cloned().collect();
    let mut stack: Vec<String> = starts.to_vec();
    while let Some(n) = stack.pop() {
        for &m in adj.get(n.as_str()).map(Vec::as_slice).unwrap_or(&[]) {
            if seen.insert(m.to_string()) { stack.push(m.to_string()); }
        }
    }
    seen
}

/// Validacion al definir (cap. D s11.2 + A s5): pura y determinista.
pub fn validate_workflow(
    def: &WorkflowDef,
    posts: &BTreeMap<String, PostInfo>,
    opts: ValidationOptions,
) -> ValidationReport {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    if !is_slug(&def.workflow_id) {
        errors.push(issue("invalid_field", "workflow_id".into(), "El id del workflow debe ser un slug corto."));
    }
    if def.nodes.len() > opts.max_nodes || def.edges.len() > opts.max_edges {
        errors.push(issue("too_large", "workflow".into(), "El workflow supera el tamano permitido."));
    }
    let mut node_by_id: BTreeMap<&str, &WorkflowNode> = BTreeMap::new();
    for node in &def.nodes {
        if !is_slug(&node.node_id) || node.label.chars().count() > 80 {
            errors.push(issue("invalid_field", format!("nodes[{}]", node.node_id), "Nodo con id o etiqueta invalida."));
        }
        if node_by_id.insert(node.node_id.as_str(), node).is_some() {
            errors.push(issue("duplicate_node", format!("nodes[{}]", node.node_id), "Nodo repetido."));
        }
        match node.kind {
            NodeKind::Subworkflow => errors.push(issue("subworkflow_not_yet_supported",
                format!("nodes[{}]", node.node_id), "Los subworkflows aun no estan soportados.")),
            NodeKind::Post => match &node.post_id {
                None => errors.push(issue("unknown_post", format!("nodes[{}]", node.node_id),
                    "Un nodo de puesto debe nombrar su puesto.")),
                Some(post_id) => match posts.get(post_id) {
                    None => errors.push(issue("unknown_post", format!("nodes[{}]", node.node_id),
                        "El puesto del nodo no existe.")),
                    Some(info) => {
                        if !info.enabled {
                            errors.push(issue("disabled_post", format!("nodes[{}]", node.node_id),
                                "El puesto esta desactivado."));
                        }
                        if !info.profile_enabled {
                            errors.push(issue("disabled_profile", format!("nodes[{}]", node.node_id),
                                "El perfil del puesto esta desactivado."));
                        }
                        if info.connected_agent_id.is_none() {
                            warnings.push(issue("empty_post", format!("nodes[{}]", node.node_id),
                                "El puesto no tiene agente asignado; las tareas iran a la mesa del Coordinador."));
                        }
                    }
                },
            },
            NodeKind::HumanGate => {
                if node.post_id.is_some() || node.gate_kind.is_none() {
                    errors.push(issue("invalid_field", format!("nodes[{}]", node.node_id),
                        "Una puerta humana lleva gate_kind y ningun puesto."));
                }
            }
        }
    }
    let entries: Vec<&WorkflowNode> = def.nodes.iter().filter(|n| n.is_entry).collect();
    let terminals: Vec<&WorkflowNode> = def.nodes.iter().filter(|n| n.is_terminal).collect();
    if entries.is_empty() {
        errors.push(issue("no_entry", "nodes".into(), "El workflow necesita al menos una entrada."));
    }
    if terminals.is_empty() {
        errors.push(issue("no_terminal", "nodes".into(), "El workflow necesita un terminal."));
    }
    if terminals.len() > 1 {
        errors.push(issue("multiple_terminals", "nodes".into(), "El workflow debe tener exactamente un terminal."));
    }
    if let Some(term) = terminals.first() {
        if opts.human_terminal_required && term.kind != NodeKind::HumanGate {
            errors.push(issue("terminal_not_human", format!("nodes[{}]", term.node_id),
                "El terminal debe ser una puerta humana."));
        }
        if term.is_entry && !(def.nodes.len() == 1 && term.kind == NodeKind::HumanGate) {
            errors.push(issue("entry_is_terminal", format!("nodes[{}]", term.node_id),
                "La entrada no puede ser el terminal."));
        }
    }
    let mut edge_keys = BTreeSet::new();
    let mut route_keys = BTreeSet::new();
    for edge in &def.edges {
        if !is_slug(&edge.edge_id) || !is_slug(&edge.kind) {
            errors.push(issue("invalid_field", format!("edges[{}]", edge.edge_id), "Arista con id o etiqueta invalida."));
        }
        for end in [&edge.from_node, &edge.to_node] {
            if !node_by_id.contains_key(end.as_str()) {
                errors.push(issue("unknown_node", format!("edges[{}]", edge.edge_id),
                    "La arista apunta a un nodo que no existe."));
            }
        }
        if let Some(m) = edge.max_traversals && m < 1 {
            errors.push(issue("invalid_field", format!("edges[{}]", edge.edge_id),
                "La cota de vueltas debe ser al menos 1."));
        }
        if !edge_keys.insert((&edge.from_node, &edge.to_node, &edge.kind, edge.condition as u8)) {
            errors.push(issue("duplicate_edge", format!("edges[{}]", edge.edge_id), "Arista repetida."));
        }
        if !route_keys.insert((&edge.from_node, edge.condition as u8, edge.priority)) {
            errors.push(issue("ambiguous_edge", format!("edges[{}]", edge.edge_id),
                "Dos aristas con la misma condicion y prioridad: el enrutado seria ambiguo."));
        }
        if terminals.iter().any(|t| t.node_id == edge.from_node) {
            errors.push(issue("dead_end", format!("edges[{}]", edge.edge_id),
                "El terminal no tiene aristas salientes."));
        }
    }
    let pairs: Vec<(String, String)> = def.edges.iter()
        .filter(|e| node_by_id.contains_key(e.from_node.as_str()) && node_by_id.contains_key(e.to_node.as_str()))
        .map(|e| (e.from_node.clone(), e.to_node.clone())).collect();
    if !entries.is_empty() {
        let starts: Vec<String> = entries.iter().map(|n| n.node_id.clone()).collect();
        let seen = reachable(&starts, &pairs);
        for node in &def.nodes {
            if !seen.contains(&node.node_id) {
                errors.push(issue("unreachable_node", format!("nodes[{}]", node.node_id),
                    "Nodo no alcanzable desde ninguna entrada."));
            }
        }
    }
    if terminals.len() == 1 {
        let reversed: Vec<(String, String)> = pairs.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
        let can_finish = reachable(&[terminals[0].node_id.clone()], &reversed);
        for node in &def.nodes {
            // Una puerta de entrega no terminal es salida a la bandeja del
            // operador (cap. D s11.3): cierra bloqueada, no es callejon.
            let bandeja = node.kind == NodeKind::HumanGate && node.gate_kind == Some(GateKind::Entrega);
            if !can_finish.contains(&node.node_id) && !bandeja {
                errors.push(issue("dead_end", format!("nodes[{}]", node.node_id),
                    "Desde este nodo no se llega al terminal."));
            }
        }
    }
    // V6 (cap. D): TODO ciclo dirigido cortado por puerta humana o arista
    // con cota. Equivale a: sin puertas ni aristas acotadas, aciclico.
    let gate_ids: HashSet<&str> = def.nodes.iter()
        .filter(|n| n.kind == NodeKind::HumanGate).map(|n| n.node_id.as_str()).collect();
    let open_nodes: Vec<String> = def.nodes.iter()
        .filter(|n| n.kind != NodeKind::HumanGate).map(|n| n.node_id.clone()).collect();
    let open_edges: Vec<(String, String)> = def.edges.iter()
        .filter(|e| !gate_ids.contains(e.from_node.as_str()) && !gate_ids.contains(e.to_node.as_str()))
        .filter(|e| !(opts.allow_bounded_cycles && e.max_traversals.is_some_and(|m| m >= 1)))
        .map(|e| (e.from_node.clone(), e.to_node.clone())).collect();
    if has_cycle(&open_nodes, &open_edges) {
        errors.push(issue("cycle_without_gate", "edges".into(),
            "Hay un bucle que no pasa por una puerta humana ni tiene cota de vueltas."));
    }
    let always_edges: Vec<(String, String)> = def.edges.iter()
        .filter(|e| e.condition == EdgeCondition::Always
            && !gate_ids.contains(e.from_node.as_str()) && !gate_ids.contains(e.to_node.as_str()))
        .map(|e| (e.from_node.clone(), e.to_node.clone())).collect();
    if has_cycle(&open_nodes, &always_edges) {
        warnings.push(issue("unbounded_always_cycle", "edges".into(),
            "Bucle con condicion always en todas sus aristas: terminara por cota, revisalo."));
    }
    // J1: mismo agente en trabajo (ejecutor) y revision (revisor).
    let agents_of = |profile: &str| -> BTreeSet<&str> {
        def.nodes.iter().filter_map(|n| n.post_id.as_ref())
            .filter_map(|pid| posts.get(pid))
            .filter(|info| info.profile_id.as_deref() == Some(profile))
            .filter_map(|info| info.connected_agent_id.as_deref()).collect()
    };
    if !agents_of("ejecutor").is_disjoint(&agents_of("revisor")) {
        let msg = "El mismo agente ocupa Ejecutor y Revisor: la revision no seria independiente.";
        if opts.strict_separation_same_agent {
            errors.push(issue("same_agent_executor_reviewer", "nodes".into(), msg));
        } else {
            warnings.push(issue("same_agent_executor_reviewer", "nodes".into(), msg));
        }
    }
    ValidationReport::finish(errors, warnings)
}

/// E2.2: inventario de interruptores del operador (cap. D s15, los que
/// existen hoy en `[workflows]`). Cada uno tiene control en pantalla via
/// el esquema de Ajustes (`workflows.<clave>`, editable solo por humano:
/// guarda en config/edit y POST /config) y su hueco E6 declarado. Un
/// interruptor nuevo sin fila aqui y sin campo en el esquema pone rojo
/// el test de hueco de pantalla: ninguno vive solo en fichero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SwitchDef {
    pub key: &'static str,
    pub label_es: &'static str,
    pub label_en: &'static str,
    pub default_json: &'static str,
    /// Control en pantalla que lo cambia (contrato E6/Ajustes).
    pub screen_control: &'static str,
    pub note_es: &'static str,
}
pub const WORKFLOW_SWITCHES: &[SwitchDef] = &[
    SwitchDef { key: "enabled", label_es: "Usar equipos y workflows", label_en: "Use teams and workflows",
        default_json: "true", screen_control: "settings:workflows.enabled",
        note_es: "Apagarlo deja las rutas del Runtime en 503; no borra nada." },
    SwitchDef { key: "seed_builtins", label_es: "Sembrar la pila de serie al instalar", label_en: "Seed the built-in stack on install",
        default_json: "true", screen_control: "settings:workflows.seed_builtins",
        note_es: "Solo antes del primer arranque; despues no siembra en caliente." },
    SwitchDef { key: "strict_separation_same_agent", label_es: "Separacion estricta: quien hace no revisa", label_en: "Strict separation: maker does not review",
        default_json: "true", screen_control: "settings:workflows.strict_separation_same_agent",
        note_es: "J1 encendido por defecto: el mismo agente no se revisa. Apagarlo deja aviso visible y un agente enganado podra aprobarse su revision; la puerta humana sigue siendo tuya. Dos credenciales del mismo agente no se cazan." },
    SwitchDef { key: "allow_bounded_cycles", label_es: "Bucles con cota de vueltas sin humano dentro", label_en: "Bounded loops without a human inside",
        default_json: "true", screen_control: "settings:workflows.allow_bounded_cycles",
        note_es: "Apagarlo exige puerta humana en todo bucle." },
    SwitchDef { key: "human_terminal_required", label_es: "Todo workflow termina en puerta humana", label_en: "Every workflow ends at a human gate",
        default_json: "true", screen_control: "settings:workflows.human_terminal_required",
        note_es: "Apagarlo permite terminales sin puerta; declaralo en pantalla." },
    SwitchDef { key: "peer_delegation_enabled", label_es: "Los agentes pueden encargarse trabajo entre si", label_en: "Agents may delegate work to each other",
        default_json: "false", screen_control: "settings:workflows.peer_delegation_enabled",
        note_es: "Apagado por defecto; aun no hay motor de delegacion (E4)." },
    SwitchDef { key: "prompt_delivery", label_es: "Ofrecer el paquete del puesto al agente que llega", label_en: "Offer the post package to the arriving agent",
        default_json: "true", screen_control: "settings:workflows.prompt_delivery",
        note_es: "E3.1: paquete ofrecido por /runtime/me e initialize.instructions, no inyectado; apagarlo deja solo el indice de puestos. No concede permisos." },
    SwitchDef { key: "max_package_bytes", label_es: "Tamano maximo del paquete del perfil (bytes)", label_en: "Max profile package size (bytes)",
        default_json: "16384", screen_control: "settings:workflows.max_package_bytes",
        note_es: "Si el paquete no cabe se entrega el indice y se avisa; nunca se trunca en silencio." },
    SwitchDef { key: "max_nodes", label_es: "Nodos maximos por workflow", label_en: "Max nodes per workflow",
        default_json: "256", screen_control: "settings:workflows.max_nodes",
        note_es: "Tope de tamano al validar." },
    SwitchDef { key: "max_edges", label_es: "Aristas maximas por workflow", label_en: "Max edges per workflow",
        default_json: "1024", screen_control: "settings:workflows.max_edges",
        note_es: "Tope de tamano al validar." },
];
