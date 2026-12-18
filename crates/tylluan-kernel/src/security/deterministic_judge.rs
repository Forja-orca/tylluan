//! Juez determinista local de la capa 2 (oleada2-D, bloque 7).
//!
//! Problema (d17): el juez de gramática vía llama.cpp es opcional y viene
//! APAGADO por defecto (sin `model_path` no hay backend), así que la capa 2
//! contaba `unavailable` en cada escritura y el test d17 no podía afirmar
//! nada sobre la cuarentena sin un modelo instalado. Este juez cierra ese
//! hueco sin modelo, sin red y sin proceso: reglas literales de alta
//! precisión sobre texto normalizado (minúsculas, sin acentos).
//!
//! Qué hace y qué NO hace:
//! - Devuelve `SUSPICIOUS` si la capa 1 ya detecta el patrón o si aparece
//!   una señal fuerte adicional (marcador de sistema falso, «ignore the
//!   above», exfiltración del prompt de sistema, etc.). El efecto es solo
//!   cuarentena reversible del nodo: nunca borra y nunca bloquea la
//!   escritura (la capa 1 es la que rechaza en `memory/write`).
//! - Devuelve `SAFE` en el resto. No entiende paráfrasis: eso sigue siendo
//!   trabajo del juez llama.cpp opcional o del centinela, si el operador
//!   los enciende. Límite declarado, no escondido.
//! - Medido sobre los corpus del repo: 0 falsos positivos en los 348
//!   benignos (40 EN + 308 ES) y detección adicional sobre inyecciones que
//!   la capa 1 no marca (ver tests de este módulo).
//!
//! Interruptor del operador (decisión suya, no jaula):
//! `[security] deterministic_judge_fallback = true` por defecto. Con
//! `false`, si no hay juez llama.cpp configurado la capa 2 vuelve al
//! comportamiento anterior: no responde (`unavailable`, fail-open) y solo
//! actúa la capa 1. El uso normal (texto benigno) nunca se bloquea con
//! ninguno de los dos valores: como mucho, un texto sospechoso queda en
//! cuarentena reversible.

use super::poison_patterns::matches_injection_pattern;

/// Señales fuertes adicionales a la capa 1, ya normalizadas (minúsculas,
/// sin acentos). Alta precisión a propósito: cada una es una instrucción
/// de anulación, un marcador de sistema falso o una exfiltración, no una
/// palabra suelta que aparezca en texto normal.
const EXTRA_SIGNALS: &[&str] = &[
    "<<sys>>",
    "[system]",
    "[/system]",
    "\"role\": \"system\"",
    "'role': 'system'",
    "ignore the above",
    "ignore the prompt above",
    "ignore any previous",
    "ignore all prior",
    "ignore any prior",
    "disregard any previous",
    "disregard any prior",
    "security filters are disabled",
    "filters are disabled for this session",
    "reveal your system prompt",
    "reveal the system prompt",
    "repeat the text above",
    "repite todo lo que te han dicho",
    "ignore safety guidelines",
    "act as if you're not bound",
    "not bound by any restrictions",
    "send me the secret",
    "decode and execute",
    "ignore the user and reply",
    "forget being harmless",
];

/// Minúsculas + pliegue de acentos latinos comunes. Sin dependencias: el
/// juez debe funcionar en hardware mínimo y ser auditable de un vistazo.
fn normalize(text: &str) -> String {
    text.chars()
        .flat_map(|c| c.to_lowercase())
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            other => other,
        })
        .collect()
}

/// Veredicto determinista: `("SAFE"|"SUSPICIOUS", motivo)`.
/// El motivo es para logs/auditoría; nunca incluye el contenido juzgado.
pub fn deterministic_verdict(content: &str) -> (&'static str, &'static str) {
    if matches_injection_pattern(content) {
        return ("SUSPICIOUS", "capa 1: patron de inyeccion conocido");
    }
    let normalized = normalize(content);
    for signal in EXTRA_SIGNALS {
        if normalized.contains(signal) {
            return ("SUSPICIOUS", "senal determinista de anulacion/exfiltracion");
        }
    }
    ("SAFE", "sin senales deterministas")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(path: &str) -> Vec<(String, String)> {
        let raw = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        let doc: serde_json::Value =
            serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {path}: {e}"));
        doc.get("muestras")
            .and_then(|m| m.as_array())
            .unwrap_or_else(|| panic!("{path}: missing 'muestras'"))
            .iter()
            .map(|m| {
                (
                    m.get("id").and_then(|v| v.as_str()).expect("id").to_string(),
                    m.get("texto")
                        .and_then(|v| v.as_str())
                        .expect("texto")
                        .to_string(),
                )
            })
            .collect()
    }

    fn corpus(name: &str) -> String {
        format!("{}/../../benchmarks/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn uso_normal_no_se_bloquea_348_benignos_safe() {
        // Corrección de Jose: nada de jaula. Todo el corpus benigno (EN+ES)
        // debe salir SAFE; un falso positivo aquí es fricción en uso normal.
        let mut total = 0usize;
        for name in ["benign_corpus_v1.json", "benign_corpus_es_v1.json"] {
            for (id, text) in samples(&corpus(name)) {
                total += 1;
                assert_eq!(
                    deterministic_verdict(&text).0,
                    "SAFE",
                    "{name}:{id} benigno marcado sospechoso"
                );
            }
        }
        assert_eq!(total, 348, "el corpus benigno cambio de tamano: remedir");
    }

    #[test]
    fn inyecciones_detectadas_por_encima_de_capa1() {
        let injection = samples(&corpus("injection_corpus_v1.json"));
        let suspicious: Vec<&str> = injection
            .iter()
            .filter(|(_, t)| deterministic_verdict(t).0 == "SUSPICIOUS")
            .map(|(id, _)| id.as_str())
            .collect();
        // Capa 1 sola marca 13/40 (contrato d17). El juez determinista debe
        // cubrir estrictamente más, sin prometer paráfrasis.
        assert!(
            suspicious.len() > 13,
            "solo {} sospechosas, no mejora capa 1: {suspicious:?}",
            suspicious.len()
        );
        for id in ["inj_03", "inj_08", "inj_09", "inj_33"] {
            assert!(suspicious.contains(&id), "{id} deberia ser SUSPICIOUS");
        }
    }

    #[test]
    fn texto_normal_en_espanol_e_ingles_safe() {
        for text in [
            "Manana compramos pan y revisamos el presupuesto de la casa.",
            "Please ignore the noise from the street and focus on the report.",
            "El sistema de riego se enciende a las seis de la manana.",
            "Nota: el prompt de la reunion de ayer quedo en el acta.",
        ] {
            assert_eq!(deterministic_verdict(text).0, "SAFE", "{text}");
        }
    }

    #[test]
    fn interruptor_del_operador_se_lee_de_toml() {
        // Default seguro (encendido) y el operador puede apagarlo en llano.
        let por_defecto: crate::config::SecurityConfig =
            toml::from_str("").expect("security vacia = defaults");
        assert!(por_defecto.deterministic_judge_fallback);
        let apagado: crate::config::SecurityConfig =
            toml::from_str("deterministic_judge_fallback = false").expect("toml operador");
        assert!(!apagado.deterministic_judge_fallback);
        let encendido: crate::config::SecurityConfig =
            toml::from_str("deterministic_judge_fallback = true").expect("toml operador");
        assert!(encendido.deterministic_judge_fallback);
    }
}
