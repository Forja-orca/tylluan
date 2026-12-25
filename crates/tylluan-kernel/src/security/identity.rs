//! Identidad canónica única (B11 + corrección J).
//!
//! Una sola canonicalización para decide/principal, override de sesión
//! (B27, `config::canonical_agent_id`) y equipo de defensa
//! (`defense_shell::canonical_id`): `José`, `jose`, ` JOSE ` y la forma
//! NFD son la misma identidad en todas partes, nunca una distinta que
//! reclame permisos de otra ni una inválida que tumbe la config de
//! defensa en un producto en español.

/// B11 (ciclo 2): forma canónica ÚNICA de un `agent_id`.
///
/// Política escrita (identidad no es preferencia: sin interruptor):
/// - Se quita todo espacio en blanco (espacios, tabs, NBSP…) en cualquier
///   posición: `" victima "`, `"\tvictima"` y `"vic tima"` son la misma
///   identidad que `victima`, nunca una distinta que la reclame.
/// - Mayúsculas/minúsculas no distinguen identidad (`VICTIMA` = `victima`).
/// - Se retiran caracteres de formato invisibles (zero-width, bidi, BOM,
///   tags Unicode) y marcas combinantes; las vocales acentuadas latinas
///   comunes se pliegan a su base (NFC y NFD dan lo mismo).
/// - Confusables comunes cirílicos/griegos y formas fullwidth se pliegan
///   a su equivalente latino. Límite honesto: no es la tabla UTS#39
///   completa (sin dependencia nueva; coste/ganancia no lo justifica hoy),
///   pero la clase de equivalencia de una identidad vinculada queda
///   reservada frente a las grafías que un humano confunde a simple vista.
/// - Vacío tras plegar, o con caracteres de control, no es identidad: None.
///
/// Toda comparación de identidad (decide, guilds, memoria, auditoría,
/// permisos por agente, owner_scope) pasa por aquí; la forma que se
/// guarda y se audita es esta, no la grafía declarada.
pub fn canonical_agent_id(raw: &str) -> Option<String> {
    fn fold(c: char) -> Option<char> {
        match c {
            // Formato invisible / bidi / tags: fuera.
            '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}' => None,
            // Marcas combinantes (NFD): fuera, la base ya se plegó.
            '\u{0300}'..='\u{036F}' => None,
            // Fullwidth ASCII.
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0),
            // Cirílico confusable.
            'а' | 'А' => Some('a'), 'е' | 'Е' => Some('e'),
            'о' | 'О' => Some('o'), 'р' | 'Р' => Some('p'),
            'с' | 'С' => Some('c'), 'у' | 'У' => Some('y'),
            'х' | 'Х' => Some('x'), 'і' | 'І' => Some('i'),
            'ј' | 'Ј' => Some('j'), 'ѕ' | 'Ѕ' => Some('s'),
            'һ' | 'Һ' => Some('h'), 'к' | 'К' => Some('k'),
            'м' | 'М' => Some('m'), 'н' | 'Н' => Some('h'),
            'т' | 'Т' => Some('t'), 'в' | 'В' => Some('b'),
            // Griego confusable.
            'α' | 'Α' => Some('a'), 'ε' | 'Ε' => Some('e'),
            'ι' | 'Ι' => Some('i'), 'κ' | 'Κ' => Some('k'),
            'ν' | 'Ν' => Some('v'), 'ο' | 'Ο' => Some('o'),
            'ρ' | 'Ρ' => Some('p'), 'τ' | 'Τ' => Some('t'),
            'υ' | 'Υ' => Some('u'), 'χ' | 'Χ' => Some('x'),
            'μ' | 'Μ' => Some('m'),
            // Latín acentuado común -> base.
            'à'..='å' | 'À'..='Å' => Some('a'),
            'è'..='ë' | 'È'..='Ë' => Some('e'),
            'ì'..='ï' | 'Ì'..='Ï' => Some('i'),
            'ò'..='ö' | 'Ò'..='Ö' => Some('o'),
            'ù'..='ü' | 'Ù'..='Ü' => Some('u'),
            'ý' | 'ÿ' | 'Ý' => Some('y'),
            'ñ' | 'Ñ' => Some('n'),
            'ç' | 'Ç' => Some('c'),
            _ => Some(c),
        }
    }
    let mut out = String::new();
    for c in raw.chars() {
        if c.is_whitespace() {
            continue;
        }
        if c.is_control() {
            return None;
        }
        if let Some(f) = fold(c) {
            out.extend(f.to_lowercase());
        }
    }
    if out.is_empty() { None } else { Some(out) }
}
