//! Pila de serie E2.1 (cap. D s3/s11.3): 7 perfiles con prompt VACIO
//! (solo un humano escribe el prompt, J3 pendiente de firma) y 4 workflows
//! sin asignaciones. Datos clonables, sin nombres de flota alguna.

use super::*;

#[allow(clippy::too_many_arguments)] // tabla de siembra legible en una linea por perfil
fn profile(id: &str, name: &str, desc: &str, tier: RoleTier, guilds: Option<Vec<String>>,
           scope: ScopeKind, allow: &[ToolClass], deny: &[ToolClass]) -> ProfileDef {
    ProfileDef { profile_id: id.into(), name: name.into(), description: desc.into(),
        prompt: String::new(), norms: String::new(), skills: vec![], role_tier: tier,
        guilds_allow: guilds, memory_scope: MemoryScope::Profile, scope_kind: scope,
        tool_classes_allow: Some(allow.to_vec()), tool_classes_deny: deny.to_vec(),
        tools_allow: vec![], tools_deny: vec![], effect_ceiling: EffectCeiling::Puerta }
}

pub fn builtin_profiles() -> Vec<ProfileDef> {
    use ToolClass::*;
    vec![
        profile("coordinador", "Coordinador (TL)", "Coordina el equipo, reparte encargos y prepara la puerta humana. Este perfil aun no tiene prompt: escribelo tu o aprueba el texto de serie.",
            RoleTier::Writer, None, ScopeKind::Coordinacion,
            &[Lectura, TareaGestion, MemoriaLectura, MemoriaEscritura, AvisoCrear, EscrituraAmbito],
            &[AclConfigSecretos]),
        profile("ejecutor", "Ejecutor", "Hace el trabajo encargado dentro de su ambito y entrega artefactos comprobables. Sin prompt todavia: lo escribe el operador.",
            RoleTier::Writer, None, ScopeKind::AmbitoTarea,
            &[Lectura, EscrituraAmbito, Comprobacion, MemoriaLectura, MemoriaEscritura],
            &[AclConfigSecretos, RedSaliente]),
        profile("revisor", "Revisor", "Revisa artefactos y da veredicto sobre su huella; no modifica lo que revisa con herramientas de Tylluan. Sin prompt todavia.",
            RoleTier::Reader, None, ScopeKind::Comprobaciones,
            &[Lectura, Comprobacion, MemoriaLectura, MemoriaEscritura],
            &[EscrituraAmbito, AclConfigSecretos, RedSaliente, Bash]),
        profile("auditor", "Auditor", "Audita en clon/sandbox y entrega informe; no escribe en produccion con herramientas de Tylluan. Sin prompt todavia.",
            RoleTier::Reader, None, ScopeKind::Clon,
            &[Lectura, Comprobacion, Sandbox, MemoriaLectura, MemoriaEscritura],
            &[EscrituraAmbito, AclConfigSecretos, RedSaliente]),
        profile("investigador", "Investigador", "Lee fuentes y entrega informe citado; no ejecuta lo que encuentra. Sin prompt todavia.",
            RoleTier::Reader, Some(vec![]), ScopeKind::WebLectura,
            &[Lectura, WebLectura, MemoriaLectura, MemoriaEscritura],
            &[EscrituraAmbito, AclConfigSecretos, Bash]),
        profile("archivista", "Archivista", "Cuida la memoria del equipo y propone consolidaciones; borrar es siempre puerta del operador. Sin prompt todavia.",
            RoleTier::Writer, Some(vec![]), ScopeKind::Memoria,
            &[MemoriaLectura, MemoriaEscritura, AvisoCrear],
            &[EscrituraAmbito, Bash, AclConfigSecretos, RedSaliente]),
        profile("vigia", "Vigia", "Explica avisos de salud en llano y propone arreglo; no cambia configuracion ni reinicia nada. Sin prompt todavia.",
            RoleTier::Reader, Some(vec![]), ScopeKind::SaludAvisos,
            &[Lectura, SaludLectura, AvisoCrear, MemoriaLectura, MemoriaEscritura],
            &[EscrituraAmbito, Bash, AclConfigSecretos, RedSaliente]),
    ]
}

/// Alias de las 5 filas historicas -> perfil (cap. D s1/s11.3).
pub const POST_PROFILE_ALIASES: [(&str, &str); 5] = [
    ("tl", "coordinador"), ("operario", "ejecutor"), ("worker", "ejecutor"),
    ("barredor", "vigia"), ("revisor", "revisor"),
];

fn n(id: &str, post: &str, entry: bool) -> WorkflowNode {
    WorkflowNode { node_id: id.into(), kind: NodeKind::Post, post_id: Some(post.into()),
        gate_kind: None, label: id.into(), is_entry: entry, is_terminal: false,
        pos_x: None, pos_y: None }
}
fn gate(id: &str, kind: GateKind, terminal: bool) -> WorkflowNode {
    WorkflowNode { node_id: id.into(), kind: NodeKind::HumanGate, post_id: None,
        gate_kind: Some(kind), label: id.into(), is_entry: false, is_terminal: terminal,
        pos_x: None, pos_y: None }
}
fn e(id: &str, from: &str, to: &str, kind: &str, cond: EdgeCondition, max: Option<i64>) -> WorkflowEdge {
    WorkflowEdge { edge_id: id.into(), from_node: from.into(), to_node: to.into(),
        kind: kind.into(), condition: cond, priority: 0, max_traversals: max }
}
use EdgeCondition::*;

/// Workflows de serie. `post_for` resuelve perfil -> puesto elegido
/// (menor sort_order, desempate post_id) en la instalacion concreta.
pub fn builtin_workflows(post_for: &dyn Fn(&str) -> String) -> Vec<WorkflowDef> {
    let (c, ej, r, a, i, ar, v) = (post_for("coordinador"), post_for("ejecutor"),
        post_for("revisor"), post_for("auditor"), post_for("investigador"),
        post_for("archivista"), post_for("vigia"));
    let wf = |id: &str, name: &str, nodes: Vec<WorkflowNode>, edges: Vec<WorkflowEdge>| WorkflowDef {
        workflow_id: id.into(), name: name.into(), description: String::new(),
        limit_to_step: false, nodes, edges };
    vec![
        wf("desarrollo", "Desarrollo",
            vec![n("coordinador", &c, true), n("ejecutor", &ej, false),
                 n("revisor", &r, false), gate("puerta-efecto", GateKind::Efecto, true),
                 gate("puerta-entrega", GateKind::Entrega, false)],
            vec![e("asigna", "coordinador", "ejecutor", "asigna", Always, None),
                 e("entrega", "ejecutor", "revisor", "entrega", Always, None),
                 e("devuelve", "revisor", "coordinador", "devuelve", ChangesRequested, Some(3)),
                 e("reasigna", "coordinador", "ejecutor", "reasigna", ChangesRequested, Some(3)),
                 e("aprueba", "revisor", "coordinador", "devuelve", Approved, Some(3)),
                 e("fusiona", "coordinador", "puerta-efecto", "fusiona", Approved, None),
                 e("escala-ejecutor", "ejecutor", "coordinador", "escala", Error, Some(3)),
                 e("escala-revisor", "revisor", "coordinador", "escala", Error, Some(3)),
                 e("escala-coordinador", "coordinador", "puerta-entrega", "escala", Error, None)]),
        wf("auditoria-seguridad", "Auditoria de seguridad",
            vec![n("coordinador", &c, true), n("auditor", &a, false),
                 n("revisor", &r, false), gate("puerta-entrega", GateKind::Entrega, true)],
            vec![e("asigna", "coordinador", "auditor", "asigna", Always, None),
                 e("entrega", "auditor", "revisor", "entrega", Always, None),
                 e("devuelve", "revisor", "coordinador", "devuelve", ChangesRequested, Some(3)),
                 e("reasigna", "coordinador", "auditor", "reasigna", ChangesRequested, Some(3)),
                 e("aprueba", "revisor", "coordinador", "devuelve", Approved, Some(3)),
                 e("informa", "coordinador", "puerta-entrega", "informa", Approved, None),
                 e("escala-auditor", "auditor", "coordinador", "escala", Error, Some(3)),
                 e("escala-revisor", "revisor", "coordinador", "escala", Error, Some(3)),
                 e("escala-coordinador", "coordinador", "puerta-entrega", "escala", Error, None)]),
        wf("investigacion", "Investigacion",
            vec![n("coordinador", &c, true), n("investigador", &i, false),
                 n("revisor", &r, false), gate("puerta-entrega", GateKind::Entrega, true)],
            vec![e("asigna", "coordinador", "investigador", "asigna", Always, None),
                 e("entrega", "investigador", "revisor", "entrega", Always, None),
                 e("devuelve", "revisor", "coordinador", "devuelve", ChangesRequested, Some(3)),
                 e("reasigna", "coordinador", "investigador", "reasigna", ChangesRequested, Some(3)),
                 e("aprueba", "revisor", "coordinador", "devuelve", Approved, Some(3)),
                 e("entrega-operador", "coordinador", "puerta-entrega", "entrega", Approved, None),
                 e("escala-investigador", "investigador", "coordinador", "escala", Error, Some(3)),
                 e("escala-revisor", "revisor", "coordinador", "escala", Error, Some(3)),
                 e("escala-coordinador", "coordinador", "puerta-entrega", "escala", Error, None)]),
        wf("mantenimiento", "Mantenimiento",
            vec![n("vigia", &v, true), n("archivista", &ar, true),
                 n("coordinador", &c, false), gate("puerta-entrega", GateKind::Entrega, true)],
            vec![e("informa-vigia", "vigia", "coordinador", "informa", Always, None),
                 e("propone-archivista", "archivista", "coordinador", "propone", Always, None),
                 e("entrega", "coordinador", "puerta-entrega", "entrega", Always, None),
                 e("escala-vigia", "vigia", "coordinador", "escala", Error, None),
                 e("escala-archivista", "archivista", "coordinador", "escala", Error, None),
                 e("escala-coordinador", "coordinador", "puerta-entrega", "escala", Error, None)]),
    ]
}
