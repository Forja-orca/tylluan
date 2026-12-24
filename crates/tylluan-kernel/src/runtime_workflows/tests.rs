use super::*;

fn post(profile: &str, agent: Option<&str>) -> PostInfo {
    PostInfo { profile_id: Some(profile.into()), enabled: true, profile_enabled: true,
               connected_agent_id: agent.map(str::to_string) }
}
fn posts() -> BTreeMap<String, PostInfo> {
    BTreeMap::from([
        ("coordinador".into(), post("coordinador", Some("card-a"))),
        ("ejecutor".into(), post("ejecutor", Some("card-b"))),
        ("revisor".into(), post("revisor", Some("card-c"))),
    ])
}
fn node(id: &str, post_id: Option<&str>, entry: bool, terminal: bool) -> WorkflowNode {
    WorkflowNode { node_id: id.into(),
        kind: if post_id.is_some() { NodeKind::Post } else { NodeKind::HumanGate },
        post_id: post_id.map(str::to_string),
        gate_kind: if post_id.is_none() { Some(GateKind::Efecto) } else { None },
        label: id.into(), is_entry: entry, is_terminal: terminal, pos_x: None, pos_y: None }
}
fn edge(id: &str, from: &str, to: &str, cond: EdgeCondition, max: Option<i64>) -> WorkflowEdge {
    WorkflowEdge { edge_id: id.into(), from_node: from.into(), to_node: to.into(),
        kind: "asigna".into(), condition: cond, priority: 0, max_traversals: max }
}
fn desarrollo() -> WorkflowDef {
    WorkflowDef { workflow_id: "desarrollo".into(), name: "Desarrollo".into(),
        description: String::new(), limit_to_step: false,
        nodes: vec![node("coordinador", Some("coordinador"), true, false),
                    node("ejecutor", Some("ejecutor"), false, false),
                    node("revisor", Some("revisor"), false, false),
                    node("puerta", None, false, true)],
        edges: vec![
            edge("e1", "coordinador", "ejecutor", EdgeCondition::Always, None),
            edge("e2", "ejecutor", "revisor", EdgeCondition::Always, None),
            edge("e3", "revisor", "coordinador", EdgeCondition::ChangesRequested, Some(3)),
            // la cota vive en la reasignacion: corta el bucle de correccion
            WorkflowEdge { priority: 1, ..edge("e4", "coordinador", "ejecutor", EdgeCondition::ChangesRequested, Some(3)) },
            edge("e5", "revisor", "coordinador", EdgeCondition::Approved, Some(3)),
            WorkflowEdge { priority: 1, ..edge("e6", "coordinador", "puerta", EdgeCondition::Approved, None) },
            edge("e7", "ejecutor", "coordinador", EdgeCondition::Error, Some(3)),
            WorkflowEdge { priority: 2, ..edge("e8", "revisor", "coordinador", EdgeCondition::Error, Some(3)) },
            WorkflowEdge { priority: 3, ..edge("e9", "coordinador", "puerta", EdgeCondition::Error, None) },
        ] }
}
fn codes(r: &ValidationReport) -> Vec<&str> { r.errors.iter().map(|e| e.code.as_str()).collect() }

#[test]
fn desarrollo_con_cota_valida_y_sin_cota_no() {
    let ok = validate_workflow(&desarrollo(), &posts(), ValidationOptions::default());
    assert!(ok.valid, "errores: {:?}", ok.errors);
    let mut sin_cota = desarrollo();
    sin_cota.edges.iter_mut().for_each(|e| e.max_traversals = None);
    let bad = validate_workflow(&sin_cota, &posts(), ValidationOptions::default());
    assert!(codes(&bad).contains(&"cycle_without_gate"), "{:?}", bad.errors);
}

// Contraejemplo del revisor (cap. D s11.2): A->B->A con cota en B->A y
// B->C->B sin cota. La V6 vieja ("la componente contiene una cota") pasaba.
#[test]
fn todo_ciclo_cortado_no_solo_la_componente() {
    let mut def = desarrollo();
    def.nodes.push(node("extra", Some("revisor"), false, false));
    def.edges.push(edge("x1", "revisor", "extra", EdgeCondition::Rejected, None));
    def.edges.push(WorkflowEdge { priority: 9,
        ..edge("x2", "extra", "revisor", EdgeCondition::Always, None) });
    let r = validate_workflow(&def, &posts(), ValidationOptions::default());
    assert!(codes(&r).contains(&"cycle_without_gate"), "{:?}", r.errors);
}

#[test]
fn j1_mismo_agente_bloquea_por_defecto_y_avisa_si_operador_relaja() {
    let mut p = posts();
    p.get_mut("revisor").unwrap().connected_agent_id = Some("card-b".into());
    let strict = validate_workflow(&desarrollo(), &p, ValidationOptions::default());
    assert!(!strict.valid && codes(&strict).contains(&"same_agent_executor_reviewer"));
    let relaxed = validate_workflow(&desarrollo(), &p,
        ValidationOptions { strict_separation_same_agent: false, ..Default::default() });
    assert!(relaxed.valid, "{:?}", relaxed.errors);
    assert!(relaxed.warnings.iter().any(|w| w.code == "same_agent_executor_reviewer"));
}

#[test]
fn subworkflow_rechazado_y_puesto_vacio_avisa() {
    let mut def = desarrollo();
    def.nodes[1].kind = NodeKind::Subworkflow;
    let r = validate_workflow(&def, &posts(), ValidationOptions::default());
    assert!(codes(&r).contains(&"subworkflow_not_yet_supported"));
    let mut p = posts();
    p.get_mut("ejecutor").unwrap().connected_agent_id = None;
    let r = validate_workflow(&desarrollo(), &p, ValidationOptions::default());
    assert!(r.valid && r.warnings.iter().any(|w| w.code == "empty_post"));
}

#[test]
fn terminal_humano_y_ambiguedad() {
    let mut def = desarrollo();
    def.nodes[3].kind = NodeKind::Post;
    def.nodes[3].post_id = Some("coordinador".into());
    def.nodes[3].gate_kind = None;
    let r = validate_workflow(&def, &posts(), ValidationOptions::default());
    assert!(codes(&r).contains(&"terminal_not_human"), "{:?}", r.errors);
    let mut def = desarrollo();
    def.edges.push(edge("dup", "coordinador", "revisor", EdgeCondition::Always, None));
    let r = validate_workflow(&def, &posts(), ValidationOptions::default());
    assert!(codes(&r).contains(&"ambiguous_edge"), "{:?}", r.errors);
}

#[test]
fn perfil_admin_exige_confirmacion_y_prompt_acotado() {
    let mut p = ProfileDef { profile_id: "x".into(), name: "X".into(), description: String::new(),
        prompt: String::new(), norms: String::new(), skills: vec![], role_tier: RoleTier::Admin,
        guilds_allow: None, memory_scope: MemoryScope::Profile, scope_kind: ScopeKind::Libre,
        tool_classes_allow: None, tool_classes_deny: vec![], tools_allow: vec![],
        tools_deny: vec![], effect_ceiling: EffectCeiling::Puerta };
    assert!(!validate_profile(&p, false).valid);
    assert!(validate_profile(&p, true).valid);
    p.role_tier = RoleTier::Reader;
    p.prompt = "a".repeat(8193);
    assert!(codes(&validate_profile(&p, false)).contains(&"too_large"));
}

#[test]
fn hash_canonico_estable_y_limite_arnes_declarado() {
    let a = content_hash(&desarrollo());
    assert_eq!(a, content_hash(&desarrollo()));
    assert_eq!(a.len(), 64);
    assert!(HARNESS_LIMIT_NOTE_ES.contains("no ejecuta"));
    assert!(HARNESS_LIMIT_NOTE_EN.contains("does not run"));
}

#[test]
fn defectos_tl_j1_bloqueo_y_delegacion_pares_apagada() {
    let cfg = crate::config::WorkflowsConfig::default();
    assert!(cfg.strict_separation_same_agent, "J1: bloqueo por defecto");
    assert!(!cfg.peer_delegation_enabled, "delegacion entre pares apagada por defecto");
    assert!(cfg.seed_builtins && cfg.human_terminal_required);
    assert!(ValidationOptions::default().strict_separation_same_agent);
}

#[test]
fn e22_todo_interruptor_tiene_hueco_de_pantalla() {
    // Las claves reales de [workflows] salen de serializar la config:
    // anadir un campo sin fila en WORKFLOW_SWITCHES pone esto en rojo.
    let cfg = serde_json::to_value(crate::config::WorkflowsConfig::default()).unwrap();
    let keys: Vec<&str> = cfg.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.len(), WORKFLOW_SWITCHES.len(), "claves {keys:?} vs registro");
    for key in keys {
        let sw = WORKFLOW_SWITCHES.iter().find(|s| s.key == key)
            .unwrap_or_else(|| panic!("interruptor {key} sin fila de pantalla"));
        assert_eq!(sw.screen_control, format!("settings:workflows.{key}"));
        assert!(!sw.label_es.is_empty() && !sw.label_en.is_empty() && !sw.note_es.is_empty());
        let declared: serde_json::Value = serde_json::from_str(sw.default_json).unwrap();
        assert_eq!(declared, cfg[key], "defecto de {key}");
    }
    // J1: defecto encendido y residual escrito junto al interruptor.
    let j1 = WORKFLOW_SWITCHES.iter().find(|s| s.key == "strict_separation_same_agent").unwrap();
    assert_eq!(j1.default_json, "true");
    assert!(j1.note_es.contains("Dos credenciales"));
}

#[test]
fn e22_j1_se_lee_del_toml_real_y_sin_clave_es_bloqueo() {
    // Lectura desde el fichero real del operador (mutacion: ignorar la
    // clave o cambiar el defecto pone esto en rojo).
    let sin: crate::config::TylluanConfig = toml::from_str("").unwrap();
    assert!(sin.workflows.strict_separation_same_agent, "sin clave: bloqueo J1");
    assert!(!sin.workflows.peer_delegation_enabled);
    let relajado: crate::config::TylluanConfig =
        toml::from_str("[workflows]\nstrict_separation_same_agent = false\n").unwrap();
    assert!(!relajado.workflows.strict_separation_same_agent,
        "solo el operador, en su config, relaja J1");
    assert!(relajado.workflows.enabled && relajado.workflows.human_terminal_required,
        "el resto conserva defectos seguros");
}
