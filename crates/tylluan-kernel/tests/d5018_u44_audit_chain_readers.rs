//! U44 / d5018 - gate estatico de los restos de U32: ningun lector de la cadena
//! guild_audit_log puede seguir apuntando a data/audit.db. La cadena vive en
//! data/guild_audit.db desde f7fc19ab / T-DSH-169; el resolutor unico es
//! transport/server/handler_do/audit.rs::guild_audit_db_path.
//!
//! Los nombres empiezan por d5018_ a proposito: la mutacion que pide el TL es
//! cargo test -p tylluan-kernel --test d5018_u44_audit_chain_readers d5018
//!
//! Run: cargo test -p tylluan-kernel --test d5018_u44_audit_chain_readers

const EX_PAIRED: &str = include_str!("../examples/decision_fabric_paired.rs");
const EX_SPIKE: &str = include_str!("../examples/decision_fabric_spike.rs");
const I7: &str = include_str!("../../../scripts/build_i7_dataset.py");
const DRILL: &str = include_str!("../../../scripts/drill_recuperacion_t168.py");
const CONFIG_RS: &str = include_str!("../src/config.rs");
const API_JOURNAL_RS: &str = include_str!("../src/transport/http/api_v1/api_journal.rs");
const CI_YML: &str = include_str!("../../../.github/workflows/ci.yml");

#[test]
fn d5018_ejemplos_leen_la_cadena_de_guild_audit_db() {
    for (name, src) in [
        ("decision_fabric_paired.rs", EX_PAIRED),
        ("decision_fabric_spike.rs", EX_SPIKE),
    ] {
        assert!(
            !src.contains("data/audit.db"),
            "{name}: sigue leyendo data/audit.db; la cadena vive en data/guild_audit.db (U44)"
        );
        assert!(
            src.contains("data/guild_audit.db"),
            "{name}: falta data/guild_audit.db (U44)"
        );
    }
}

#[test]
fn d5018_script_i7_lee_guild_audit_db() {
    assert!(
        !I7.contains("data/audit.db"),
        "scripts/build_i7_dataset.py sigue con data/audit.db (U44)"
    );
    assert!(
        I7.contains("data/guild_audit.db"),
        "scripts/build_i7_dataset.py falta data/guild_audit.db (U44)"
    );
}

#[test]
fn d5018_journal_distingue_su_tabla_de_la_cadena_canonica() {
    assert!(
        API_JOURNAL_RS.contains("U44:"),
        "api_journal.rs: la segunda tabla guild_audit_log del journal debe llevar la nota U44 que la distingue de la cadena canonica"
    );
    assert!(
        API_JOURNAL_RS.contains("guild_audit_db_path"),
        "api_journal.rs: la nota U44 debe nombrar guild_audit_db_path como resolutor de la cadena canonica"
    );
}

#[test]
fn d5018_config_doc_nombra_guild_audit_db() {
    assert!(
        !CONFIG_RS.contains("(audit.db)"),
        "config.rs: la doc de retencion de guild_audit_log aun nombra audit.db (U44)"
    );
    assert!(
        CONFIG_RS.contains("(guild_audit.db)"),
        "config.rs: falta (guild_audit.db) en la doc de retencion (U44)"
    );
}

#[test]
fn d5018_drill_enlista_guild_audit_db() {
    assert!(
        DRILL.contains("guild_audit.db"),
        "scripts/drill_recuperacion_t168.py no enlista guild_audit.db en DATA_DBS (U44)"
    );
}

#[test]
fn d5018_gate_cableado_en_ci() {
    assert!(
        CI_YML.contains("--test d5018_u44_audit_chain_readers"),
        "ci.yml: falta la linea que corre este gate en CI (U44)"
    );
}
