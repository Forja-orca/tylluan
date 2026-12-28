//! Tokenizador léxico Unicode compartido (D5, OPORTUNIDADES-LOGS 2026-12-16).
//!
//! Antes cada camino léxico partía por `!char::is_alphanumeric`, y eso:
//! - chino/japonés sin espacios = UN token gigante: una consulta que es una
//!   subfrase no coincidía nunca con el documento (recall léxico 0);
//! - hindi se partía en el virama (U+094D no es alfanumérico): उल्लू →
//!   «उल» + «लू», स्मृति → «स» + «मृति» (fragmentos que además colisionan
//!   entre palabras distintas);
//! - en FTS5, `unicode61` parte además en TODAS las marcas combinantes
//!   (matras, tanwín árabe…), así que el índice y la consulta fragmentaban
//!   aunque el tokenizador Rust conservara la palabra.
//!
//! Este módulo es el único tokenizador léxico: lo usan el matcher de guilds,
//! el BM25 de descriptores, la puerta de coherencia y —pre-tokenizando el
//! texto indexado y la consulta con la misma función— los índices FTS5 de
//! silva e híbrido. Sin dependencia nueva (nada de unicode-segmentation):
//! segmentación grafémica aproximada a UAX #29 con rangos de marcas
//! combinantes curados; los límites están escritos abajo y en los tests.
//!
//! Reglas:
//! - Palabra = secuencia de alfanuméricos Unicode + marcas combinantes
//!   internas (virama, matras, acentos combinantes, puntos hebreos…).
//!   ZWJ/ZWNJ unen sin dejar rastro (la misma palabra con o sin ZWNJ
//!   tokeniza igual). Minúsculas Unicode.
//! - Árabe: se quitan harakat (U+064B–U+0652, U+0670) y tatweel (U+0640),
//!   y las variantes de alef (أ إ آ ٱ) se pliegan a ا, para que la consulta
//!   sin vocalizar encuentre el texto vocalizado y viceversa. No se pliegan
//!   ة/ه ni ى/ي (distinguen palabras).
//! - CJK (Han, hiragana, katakana): una racha sin espacios emite unigramas
//!   y bigramas entrelazados (猫头鹰 → 猫, 猫头, 头, 头鹰, 鹰). Una subfrase
//!   de la consulta comparte todos sus unigramas/bigramas con el documento;
//!   un carácter suelto también es buscable. Hangul no se parte: el coreano
//!   escribe con espacios.
//! - ES/EN: idéntico al tokenizador anterior (partir por no-alfanumérico,
//!   minúsculas); verificado token a token en los tests. No se pliegan
//!   diacríticos latinos aquí (ñ ≠ n); FTS5 `unicode61` ya los pliega en el
//!   índice de silva como antes.
//!
//! Límites conocidos (aprox. UAX #29, no conformidad completa):
//! - Tailandés/lao/khmer escriben sin espacios y no se segmentan: quedan
//!   como una palabra por racha (igual que antes; no empeora).
//! - Los rangos de marcas son los de los bloques principales; una marca
//!   exótica fuera de la lista parte la palabra como antes.
//! - Sin stemming ni sinónimos fuera del porter de FTS5: la paráfrasis
//!   sigue necesitando embeddings o diccionario.

/// ¿Es un carácter CJK que se escribe sin espacios (Han/hiragana/katakana)?
pub fn is_cjk(c: char) -> bool {
    matches!(c,
        '\u{3400}'..='\u{4DBF}'   // Han extensión A
        | '\u{4E00}'..='\u{9FFF}' // Han unificado
        | '\u{F900}'..='\u{FAFF}' // Han compatibilidad
        | '\u{20000}'..='\u{2FA1F}' // Han extensiones B+
        | '\u{3040}'..='\u{309F}' // hiragana
        | '\u{30A0}'..='\u{30FF}' // katakana
        | '\u{31F0}'..='\u{31FF}' // katakana fonético extendido
        | '\u{FF66}'..='\u{FF9D}' // katakana mitad de ancho
    )
}

/// Rangos de marcas combinantes (Mn/Mc/Me de los bloques principales).
/// Una marca nunca parte una palabra: se pega a la base anterior.
/// También es la lista que se pasa a FTS5 como `tokenchars` para que
/// `unicode61` no vuelva a partir lo que este tokenizador conservó.
const COMBINING_RANGES: &[(u32, u32)] = &[
    (0x0300, 0x036F), // diacríticos combinantes
    (0x0483, 0x0489), // cirílico
    (0x0591, 0x05BD), // hebreo (puntos/acentos)
    (0x05BF, 0x05BF),
    (0x05C1, 0x05C2),
    (0x05C4, 0x05C7),
    (0x0610, 0x061A), // árabe
    (0x064B, 0x065F),
    (0x0670, 0x0670),
    (0x06D6, 0x06DC),
    (0x06DF, 0x06E4),
    (0x06E7, 0x06E8),
    (0x06EA, 0x06ED),
    (0x0711, 0x0711), // siríaco
    (0x0730, 0x074A),
    (0x07A6, 0x07B0), // thaana
    (0x07EB, 0x07F3), // nko
    (0x0816, 0x082D), // samaritano/mandaico
    (0x0859, 0x085B),
    (0x08E3, 0x0902), // árabe extendido + devanagari inicial
    // Bloques índicos (devanagari…malayalam): virama, matras, nukta.
    // Las letras ya son alfanuméricas; lo no alfanumérico del bloque es
    // casi todo marcas. El danda (। ॥) se excluye en `is_combining_mark`.
    (0x0900, 0x0D7F),
    (0x0E31, 0x0E3A), // tailandés
    (0x0E47, 0x0E4E),
    (0x0EB1, 0x0EBC), // lao
    (0x0EC8, 0x0ECD),
    (0x0F18, 0x0F19), // tibetano
    (0x0F35, 0x0F39),
    (0x0F71, 0x0F84),
    (0x0F86, 0x0F87),
    (0x0F8D, 0x0F97),
    (0x0F99, 0x0FBC),
    (0x0FC6, 0x0FC6),
    (0x102B, 0x103E), // birmano
    (0x1056, 0x1060),
    (0x1062, 0x1064),
    (0x1067, 0x106D),
    (0x1071, 0x1074),
    (0x1082, 0x108D),
    (0x109D, 0x109D),
    (0x17B4, 0x17D3), // khmer
    (0x17DD, 0x17DD),
    (0x180B, 0x180D), // mongol
    (0x1885, 0x1886),
    (0x1AB0, 0x1AFF), // diacríticos extendidos
    (0x1B00, 0x1B7F), // balinés (marcas del bloque)
    (0x1DC0, 0x1DFF), // diacríticos suplemento
    (0x20D0, 0x20F0), // marcas para símbolos
    (0x2CEF, 0x2CF1),
    (0x2DE0, 0x2DFF),
    (0x302A, 0x302F),
    (0x3099, 0x309A), // japonés
    (0xA66F, 0xA672),
    (0xA674, 0xA67D),
    (0xA69E, 0xA69F),
    (0xA6F0, 0xA6F1),
    (0xA802, 0xA802),
    (0xA806, 0xA806),
    (0xA80B, 0xA80B),
    (0xA825, 0xA826),
    (0xA8C4, 0xA8C4),
    (0xA8E0, 0xA8F1),
    (0xA926, 0xA92D),
    (0xA947, 0xA951),
    (0xA980, 0xA982),
    (0xA9B3, 0xA9B3),
    (0xA9B6, 0xA9B9),
    (0xA9BC, 0xA9BC),
    (0xA9E5, 0xA9E5),
    (0xAA29, 0xAA2E),
    (0xAA31, 0xAA32),
    (0xAA35, 0xAA36),
    (0xAA43, 0xAA43),
    (0xAA4C, 0xAA4C),
    (0xAA7C, 0xAA7C),
    (0xAAB0, 0xAAB0),
    (0xAAB2, 0xAAB4),
    (0xAAB7, 0xAAB8),
    (0xAABE, 0xAABF),
    (0xAAC1, 0xAAC1),
    (0xAAEC, 0xAAED),
    (0xAAF6, 0xAAF6),
    (0xABE5, 0xABE5),
    (0xABE8, 0xABE8),
    (0xABED, 0xABED),
    (0xFB1E, 0xFB1E),
    (0xFE00, 0xFE0F), // selectores de variación
    (0xFE20, 0xFE2F),
    (0x101FD, 0x101FD),
    (0x102E0, 0x102E0),
    (0x10376, 0x1037A),
    (0x10A01, 0x10A0F),
    (0x10AE5, 0x10AE6),
    (0x11001, 0x11001),
    (0x11038, 0x11046),
    (0x1107F, 0x11081),
    (0x110B3, 0x110B6),
    (0x110B9, 0x110BA),
    (0x11100, 0x11102),
    (0x11127, 0x1112B),
    (0x1112D, 0x11134),
    (0x11173, 0x11173),
    (0x11180, 0x11181),
    (0x111B6, 0x111BE),
    (0x111CA, 0x111CC),
    (0x1122F, 0x11231),
    (0x11234, 0x11234),
    (0x11236, 0x11237),
    (0x112DF, 0x112DF),
    (0x112E3, 0x112EA),
    (0x11300, 0x11301),
    (0x1133C, 0x1133C),
    (0x1133E, 0x11344),
    (0x11347, 0x11348),
    (0x1134B, 0x1134D),
    (0x11357, 0x11357),
    (0x11362, 0x11363),
    (0x11366, 0x1136C),
    (0x11370, 0x11374),
    (0x11438, 0x1143F),
    (0x11442, 0x11444),
    (0x11446, 0x11446),
    (0x114B3, 0x114B8),
    (0x114BA, 0x114BA),
    (0x114BF, 0x114C0),
    (0x114C2, 0x114C3),
    (0x115B2, 0x115B5),
    (0x115BC, 0x115BD),
    (0x115BF, 0x115C0),
    (0x115DC, 0x115DD),
    (0x11633, 0x1163A),
    (0x1163D, 0x1163D),
    (0x1163F, 0x11640),
    (0x116AB, 0x116AB),
    (0x116AD, 0x116AD),
    (0x116B0, 0x116B5),
    (0x116B7, 0x116B7),
    (0x1171D, 0x1171F),
    (0x11722, 0x11725),
    (0x11727, 0x1172B),
    (0x11A01, 0x11A0A),
    (0x11A33, 0x11A38),
    (0x11A3B, 0x11A3E),
    (0x11A47, 0x11A47),
    (0x11A51, 0x11A56),
    (0x11A59, 0x11A5B),
    (0x11A8A, 0x11A96),
    (0x11A98, 0x11A99),
    (0x11C30, 0x11C36),
    (0x11C38, 0x11C3D),
    (0x11C3F, 0x11C3F),
    (0x11C92, 0x11CA7),
    (0x11CAA, 0x11CB0),
    (0x11CB2, 0x11CB3),
    (0x11CB5, 0x11CB6),
    (0x16AF0, 0x16AF4),
    (0x16B30, 0x16B36),
    (0x16F4F, 0x16F4F),
    (0x16F8F, 0x16F92),
    (0x16FE4, 0x16FE4),
    (0x1BC9D, 0x1BC9E),
    (0x1D165, 0x1D169),
    (0x1D16D, 0x1D172),
    (0x1D17B, 0x1D182),
    (0x1D185, 0x1D18B),
    (0x1D1AA, 0x1D1AD),
    (0x1D242, 0x1D244),
    (0x1DA00, 0x1DA36),
    (0x1DA3B, 0x1DA6C),
    (0x1DA75, 0x1DA75),
    (0x1DA84, 0x1DA84),
    (0x1DA9B, 0x1DA9F),
    (0x1DAA1, 0x1DAAF),
    (0x1E000, 0x1E006),
    (0x1E008, 0x1E018),
    (0x1E01B, 0x1E021),
    (0x1E023, 0x1E024),
    (0x1E026, 0x1E02A),
    (0x1E130, 0x1E136),
    (0x1E2AE, 0x1E2AE),
    (0x1E2EC, 0x1E2EF),
    (0x1E8D0, 0x1E8D6),
    (0x1E944, 0x1E94A),
    (0xE0100, 0xE01EF), // selectores de variación suplemento
];

/// ¿Es una marca combinante que debe pegarse a la base anterior?
pub fn is_combining_mark(c: char) -> bool {
    // Danda: puntuación de frase en bloques índicos, no marca.
    if matches!(c, '\u{0964}' | '\u{0965}') {
        return false;
    }
    let cp = c as u32;
    // Bloques índicos: el rango de la tabla cubre el bloque entero (vale
    // como superconjunto para `tokenchars` de FTS5), pero aquí las letras
    // base NO son marcas. Los bloques índicos comparten plantilla de 128:
    // marcas en los desplazamientos de abajo (virama = 0x4D, matras
    // 0x3E–0x4C, nukta 0x3C, signos vocálicos dependientes…).
    if (0x0900..=0x0D7F).contains(&cp) {
        let off = cp & 0x7F;
        return matches!(off, 0x00..=0x03 | 0x3A..=0x3C | 0x3E..=0x4F | 0x51..=0x57 | 0x62..=0x63 | 0x70..=0x74);
    }
    // Balinés: idem, letras base fuera.
    if (0x1B00..=0x1B7F).contains(&cp) {
        return matches!(cp, 0x1B00..=0x1B03 | 0x1B34..=0x1B44 | 0x1B80..=0x1B81);
    }
    COMBINING_RANGES
        .iter()
        .any(|&(lo, hi)| (lo..=hi).contains(&cp))
}

/// Cadena para el argumento `tokenchars` de FTS5 `unicode61`: las marcas
/// combinantes como caracteres de token, para que el índice conserve las
/// palabras que este tokenizador ya conservó (hindi entero, no fragmentos).
/// Incluye también letras de esos bloques (inofensivo: ya eran de token) —
/// el texto indexado va pre-tokenizado, así que ningún separador real
/// llega al índice dentro de un token.
pub fn fts_tokenchars() -> String {
    let mut out = String::new();
    for &(lo, hi) in COMBINING_RANGES {
        for cp in lo..=hi {
            if let Some(c) = char::from_u32(cp) {
                if c != '\'' && c != '"' {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// Argumento `tokenize=` completo para las tablas FTS5 de memoria:
/// porter (stemming ES/EN como hasta ahora) + unicode61 con las marcas
/// combinantes como caracteres de token (D5: sin esto, unicode61 parte
/// el hindi en fragmentos aunque el texto llegue pre-tokenizado).
pub fn fts5_tokenize_arg() -> String {
    format!("unicode61 remove_diacritics 0 tokenchars '{}'", fts_tokenchars())
}

/// Normalización por carácter antes de clasificar. `None` = se descarta
/// sin partir la palabra (harakat, tatweel, ZWJ/ZWNJ).
fn normalize(c: char) -> Option<char> {
    match c {
        // Harakat árabes + alef sobrescrita + tatweel: vocalización
        // opcional; fuera, para igualar texto vocalizado y sin vocalizar.
        '\u{0640}' | '\u{064B}'..='\u{0652}' | '\u{0670}' => None,
        // Variantes de alef → alef.
        '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0671}' => Some('\u{0627}'),
        // ZWJ/ZWNJ: unen (conjuntos índicos, persa/urdu) sin dejar rastro,
        // así la misma palabra con o sin ellos tokeniza igual.
        '\u{200C}' | '\u{200D}' => None,
        _ => Some(c),
    }
}

fn flush_word(word: &mut String, out: &mut Vec<String>) {
    if !word.is_empty() {
        out.push(std::mem::take(word));
    }
}

fn flush_cjk(run: &mut Vec<char>, out: &mut Vec<String>) {
    if run.is_empty() {
        return;
    }
    if run.len() == 1 {
        out.push(run[0].to_string());
    } else {
        // Unigramas + bigramas entrelazados: el orden conserva la
        // adyacencia de la racha original y una subfrase comparte todos
        // sus tokens con el documento que la contiene.
        for i in 0..run.len() {
            out.push(run[i].to_string());
            if i + 1 < run.len() {
                let mut bigram = String::with_capacity(8);
                bigram.push(run[i]);
                bigram.push(run[i + 1]);
                out.push(bigram);
            }
        }
    }
    run.clear();
}

/// Tokeniza texto para búsqueda léxica. Ver reglas del módulo.
/// No filtra por longitud: cada llamante aplica su mínimo histórico.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut cjk: Vec<char> = Vec::new();
    for raw in text.chars() {
        let Some(c) = normalize(raw) else {
            // Descartado sin partir: si no hay palabra en curso, tampoco
            // crea una (un harakat suelto no es un token).
            continue;
        };
        if is_cjk(c) {
            flush_word(&mut word, &mut out);
            cjk.push(c);
            continue;
        }
        // Minúsculas Unicode (puede expandir: İ → i + punto combinante,
        // que se pega como marca a la palabra en curso).
        for lc in c.to_lowercase() {
            if lc.is_alphanumeric() {
                flush_cjk(&mut cjk, &mut out);
                word.push(lc);
            } else if is_combining_mark(lc) {
                if !word.is_empty() {
                    word.push(lc);
                }
                // Marca suelta al principio: se descarta, no es token.
            } else {
                flush_word(&mut word, &mut out);
                flush_cjk(&mut cjk, &mut out);
            }
        }
    }
    flush_word(&mut word, &mut out);
    flush_cjk(&mut cjk, &mut out);
    out
}


/// Versión de las reglas de normalización española del índice FTS
/// (oleada 1.7). Cambiar las reglas exige subirla: la migración de
/// esquema la guarda en `silva_kv.norm_version` y reindexa una vez.
pub const NORM_VERSION: u32 = 2;

/// Stopwords españolas (ya plegadas). Fuera a propósito las señales de
/// negación (no, sin, ni, nunca, tampoco, jamás) y los modales puede/debe:
/// cargan significado en «no puede comer» y el MATCH debe distinguirlos.
const STOPWORDS_ES: &[&str] = &[
    "el", "la", "los", "las", "un", "una", "unos", "unas", "de", "del",
    "al", "a", "ante", "bajo", "con", "contra", "desde", "durante", "en",
    "entre", "hacia", "hasta", "mediante", "para", "por", "segun", "sobre",
    "tras", "y", "o", "u", "e", "que", "es", "son", "esta", "estan", "ser",
    "se", "su", "sus", "mi", "mis", "tu", "tus", "le", "les", "lo", "me",
    "te", "nos", "este", "estos", "estas", "ese", "esa", "esos", "esas",
    "eso", "esto", "como", "cuando", "donde", "quien", "quienes", "cuanto",
    "cuanta", "cual", "cuales", "muy", "mas", "ya", "tambien", "pero", "si",
    "hay", "han", "ha", "he", "fue", "era", "eran", "tiene", "tienen",
    "tengo", "sea",
];

/// Plegado de tildes conservando la ñ: áéíóúü→aeiouu (y variantes latinas
/// comunes), ñ intacta (año≠ano, uña≠una). Precio conocido: quien teclea
/// «cumpleanos» no casa con «cumpleaños» en ese token.
fn fold_accents_keep_enye(token: &str) -> String {
    token
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ý' | 'ÿ' => 'y',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

/// Stemmer ligero español (~25 reglas auditables, no Snowball; portado del
/// prototipo bm25-es medido: recall@5 0,795→0,886 en su dataset congelado).
/// Funde género/número y formas verbales regulares; no resuelve diptongos
/// ni derivación irregular. Se aplica igual a índice y consulta.
fn stem_es(token: &str) -> String {
    let n = token.chars().count();
    if n <= 3 || token.chars().any(|c| c.is_ascii_digit()) {
        return token.to_string();
    }
    // (sufijo, reemplazo, longitud mínima, raíz mínima, verbal: sin recorte final)
    const REGLAS: &[(&str, &str, usize, usize, bool)] = &[
        ("aciones", "", 9, 3, false),
        ("acion", "", 8, 3, false),
        ("mente", "", 9, 3, false),
        ("iendo", "", 7, 3, true),
        ("ando", "", 7, 3, true),
        ("ados", "", 7, 4, true), ("adas", "", 7, 4, true),
        ("ado", "", 6, 4, true), ("ada", "", 6, 4, true),
        ("idos", "", 7, 4, true), ("idas", "", 7, 4, true),
        ("ido", "", 6, 4, true), ("ida", "", 6, 4, true),
        ("aron", "", 7, 3, true), ("aban", "", 7, 3, true),
        ("amos", "", 7, 3, true), ("emos", "", 7, 3, true),
        ("ais", "", 6, 3, true), ("eis", "", 6, 3, true),
        ("icos", "", 7, 3, false), ("icas", "", 7, 3, false),
        ("ico", "", 6, 3, false), ("ica", "", 6, 3, false),
        ("ia", "", 7, 3, false),
        ("ar", "", 5, 3, true), ("er", "", 5, 3, true), ("ir", "", 5, 3, true),
        ("an", "", 5, 3, true), ("en", "", 5, 3, true),
        ("ces", "z", 5, 3, false),
        ("es", "", 5, 3, false),
        ("s", "", 4, 3, false),
    ];
    let mut t = token.to_string();
    let mut verbal = false;
    for (sufijo, reemplazo, minimo, raiz_min, es_verbal) in REGLAS {
        if n >= *minimo && t.ends_with(sufijo) {
            let raiz = t.len() - sufijo.len() + reemplazo.len();
            // Raíz en caracteres, no bytes (la ñ ocupa 2 bytes).
            let raiz_chars = t[..t.len() - sufijo.len()].chars().count() + reemplazo.len();
            if raiz_chars >= *raiz_min {
                t.truncate(t.len() - sufijo.len());
                t.push_str(reemplazo);
                let _ = raiz;
                verbal = *es_verbal;
                break;
            }
        }
    }
    if verbal {
        return t;
    }
    // Vocal final de género/persona: niña/niño→niñ, come→com.
    if t.chars().count() >= 4 && matches!(t.chars().last(), Some('a' | 'e' | 'o')) {
        t.pop();
    }
    t
}

/// Normalización española de un token ya tokenizado para el índice FTS:
/// `None` = stopword (fuera del índice y de la consulta). Solo toca tokens
/// latinos; CJK/árabe/hindi pasan intactos (sus reglas ya van en
/// [`tokenize`]). La ñ se conserva siempre.
pub fn normalize_es_token(token: &str) -> Option<String> {
    if !token.chars().all(|c| c.is_ascii_alphanumeric() || ('\u{00C0}'..='\u{024F}').contains(&c)) {
        return Some(token.to_string());
    }
    let folded = fold_accents_keep_enye(token);
    if STOPWORDS_ES.contains(&folded.as_str()) {
        return None;
    }
    Some(stem_es(&folded))
}

/// Texto pre-tokenizado para indexar en FTS5: los tokens unidos por
/// espacios. La consulta se construye con los mismos tokens, así índice
/// y consulta coinciden en cualquier escritura.
pub fn fts_index_text(text: &str) -> String {
    // Oleada 1.7 (BM25-es): el índice guarda la forma plegada Y el stem
    // (si difieren); la consulta busca por el stem. Así la morfología
    // casa sin perder el término exacto del documento.
    let mut out: Vec<String> = Vec::new();
    for tok in tokenize(text) {
        let Some(stem) = normalize_es_token(&tok) else { continue };
        let folded = fold_accents_keep_enye(&tok);
        if folded != stem {
            out.push(folded);
        }
        out.push(stem);
    }
    out.join(" ")
}

/// Stopwords inglesas de la CONSULTA (las españolas ya las quita
/// [`normalize_es_token`] en índice y consulta). Solo se quitan al
/// consultar: el índice puede seguir conteniéndolas, nadie las busca, y
/// así no hace falta reindexar ni subir `NORM_VERSION`. Negación fuera
/// de la lista a propósito, como en las ES: «not/no» cargan significado.
/// Se comprueban sobre el token crudo en minúsculas, antes del stemming
/// español (this→thi si no). Misma lista que usa el centrado de ventana
/// de recall: una sola fuente para las dos.
pub const STOPWORDS_EN: &[&str] = &[
    "the", "a", "an", "and", "or", "of", "to", "in", "on", "for", "with",
    "is", "are", "was", "were", "be", "been", "at", "by", "from", "as",
    "it", "its", "this", "that", "these", "those", "i", "you", "he", "she",
    "we", "they", "my", "your", "his", "her", "our", "their", "me", "him",
    "us", "them", "what", "when", "where", "who", "how", "which", "do",
    "does", "did", "have", "has", "had", "will", "would", "can", "could",
    "should", "over", "under", "about", "into", "through", "after",
    "before", "between",
];

/// Consulta FTS5 MATCH sobre el índice pre-tokenizado.
///
/// Cierre 2.1 (U98): todos los términos van en OR y BM25 ordena. Con
/// AND, una pregunta en lenguaje normal exigía TODAS sus palabras en el
/// nodo y el banco del TL daba 0/40 (con OR sin vacías, 25/40 fuera del
/// kernel). Las palabras vacías ES/EN no entran: con OR, «the/of» o
/// «de/la» casarían en casi cualquier nodo y diluirían el ranking.
/// Los bigramas CJK también van en OR, como ya iban: el documento con
/// la frase contigua casa más bigramas y BM25 lo pone antes; exigir
/// cada unigrama con AND rompía las palabras clave concatenadas
/// («猫头鹰守护记忆» genera bigramas de frontera 鹰守/护记 que no
/// existen si las palabras no son adyacentes en el documento).
/// Términos repetidos entran una sola vez: no inflan BM25 ni gastan el
/// tope de términos del llamador.
pub fn fts_match_query(text: &str) -> String {
    fts_match_query_terms(&tokenize(text))
}

/// Igual que [`fts_match_query`] desde tokens ya calculados (para que el
/// llamador pueda acotar el número de términos antes).
pub fn fts_match_query_terms(tokens: &[String]) -> String {
    let mut terms: Vec<String> = Vec::new();
    for tok in tokens {
        if STOPWORDS_EN.contains(&tok.as_str()) {
            continue;
        }
        let Some(normalized) = normalize_es_token(tok) else {
            continue;
        };
        if !terms.contains(&normalized) {
            terms.push(normalized);
        }
    }
    terms
        .iter()
        .map(|tok| format!("\"{tok}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Segmentación en grafemas aproximada a UAX #29 (sin dependencia):
/// base + marcas combinantes; conjunto índico (consonante + virama +
/// consonante) en un grafema; ZWJ une el siguiente; indicadores
/// regionales en pares; modificadores de emoji y selectores de variación
/// pegados. Suficiente para contar/medir grafemas hindi sin partirlos;
/// no es conformidad UAX #29 completa (p. ej. reglas GB9c nuevas de
/// Unicode 15.1 para otros conjuntos se aproximan vía virama).
pub fn grapheme_clusters(text: &str) -> Vec<String> {
    fn is_virama(c: char) -> bool {
        // Virama/halant de los bloques índicos principales.
        matches!(c,
            '\u{094D}' | '\u{09CD}' | '\u{0A4D}' | '\u{0ACD}' | '\u{0B4D}'
            | '\u{0BCD}' | '\u{0C4D}' | '\u{0CCD}' | '\u{0D4D}' | '\u{0DCA}'
            | '\u{17D1}' | '\u{17D3}' | '\u{1B45}' | '\u{A98B}' | '\u{A9C0}'
            | '\u{AAF6}' | '\u{EB9}' | '\u{1039}' | '\u{103A}')
    }
    fn is_regional(c: char) -> bool {
        ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
    }
    fn is_emoji_modifier(c: char) -> bool {
        ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
    }

    let mut clusters: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev: Option<char> = None;
    let mut regional_run = 0usize;
    for c in text.chars() {
        if cur.is_empty() {
            cur.push(c);
            regional_run = usize::from(is_regional(c));
            prev = Some(c);
            continue;
        }
        let p = prev.unwrap_or('\0');
        let join = is_combining_mark(c)
            || is_emoji_modifier(c)
            || c == '\u{200D}' // ZWJ se pega al anterior…
            || p == '\u{200D}' // …y une el siguiente
            || is_virama(p)    // conjunto índico: tras virama no se parte
            || (is_regional(c) && is_regional(p) && regional_run % 2 == 1)
            || (p == '\r' && c == '\n');
        if join {
            cur.push(c);
            if is_regional(c) {
                regional_run += 1;
            }
        } else {
            clusters.push(std::mem::take(&mut cur));
            cur.push(c);
            regional_run = usize::from(is_regional(c));
        }
        prev = Some(c);
    }
    if !cur.is_empty() {
        clusters.push(cur);
    }
    clusters
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tokenizador anterior (partir por no-alfanumérico), para medir
    /// antes/después y verificar que ES/EN no cambia.
    fn tokenize_old(text: &str) -> Vec<String> {
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn es_en_identico_al_anterior() {
        for frase in [
            "La lechuza vigila siempre la memoria de la familia",
            "The owl always watches over the family memory",
            "portability-roundtrip-marker agent: ci-portability-test",
            "¿Cuánto cuesta el café con leche? ¡3,50 euros!",
            "don't stop believin' in state-of-the-art tools_v2",
            "Ünïcödé naïve façade señor niño pingüino",
        ] {
            assert_eq!(tokenize(frase), tokenize_old(frase), "frase: {frase}");
        }
    }

    #[test]
    fn arabe_palabras_enteras_y_sin_vocalizar() {
        // Con tanwín (دائمًا) y sin vocalizar debe dar lo mismo.
        assert_eq!(
            tokenize("البومة تراقب دائمًا ذاكرة العائلة"),
            vec!["البومة", "تراقب", "دائما", "ذاكرة", "العائلة"]
        );
        assert_eq!(
            tokenize("البومة تراقب دائما ذاكرة العائلة"),
            tokenize("البومة تراقب دائمًا ذاكرة العائلة")
        );
        // Variantes de alef plegadas; tatweel fuera.
        assert_eq!(tokenize("أحمد إبراهيم آمن"), vec!["احمد", "ابراهيم", "امن"]);
        assert_eq!(tokenize("البومـــة"), vec!["البومة"]);
    }

    #[test]
    fn chino_bigramas_y_unigramas() {
        assert_eq!(
            tokenize("猫头鹰"),
            vec!["猫", "猫头", "头", "头鹰", "鹰"]
        );
        // Carácter suelto buscable; mezcla con latino y espacios.
        assert_eq!(tokenize("猫"), vec!["猫"]);
        assert_eq!(
            tokenize("la 猫头鹰 vigila"),
            vec!["la", "猫", "猫头", "头", "头鹰", "鹰", "vigila"]
        );
        // Japonés kana igual; hangul con espacios queda por palabras.
        assert!(tokenize("ふくろうは見守る").contains(&"ふく".to_string()));
        assert_eq!(tokenize("부엉이는 지킨다"), vec!["부엉이는", "지킨다"]);
    }

    #[test]
    fn hindi_palabras_enteras_sin_partir_en_virama() {
        assert_eq!(
            tokenize("उल्लू हमेशा परिवार की स्मृति की रक्षा करता है"),
            vec!["उल्लू", "हमेशा", "परिवार", "की", "स्मृति", "की", "रक्षा", "करता", "है"]
        );
        // El anterior fragmentaba: esa es la avería D5 en hindi.
        let viejos = tokenize_old("उल्लू स्मृति रक्षा");
        assert_eq!(viejos, vec!["उल", "लू", "स", "मृति", "रक", "षा"]);
        // ZWNJ/ZWJ no cambian el token.
        assert_eq!(tokenize("उल्\u{200D}लू"), vec!["उल्लू"]);
    }

    #[test]
    fn grafemas_hindi_no_se_parten() {
        assert_eq!(grapheme_clusters("उल्लू"), vec!["उ", "ल्लू"]);
        assert_eq!(grapheme_clusters("स्मृति"), vec!["स्मृ", "ति"]);
        assert_eq!(grapheme_clusters("रक्षा"), vec!["र", "क्षा"]);
        assert_eq!(grapheme_clusters("परिवार"), vec!["प", "रि", "वा", "र"]);
        assert_eq!(grapheme_clusters("café"), vec!["c", "a", "f", "é"]);
        assert_eq!(grapheme_clusters("e\u{0301}"), vec!["e\u{0301}"]);
    }

    #[test]
    fn fts_match_query_terminos_en_or() {
        // Cierre 2.1: todo en OR (el caso CJK completo va en el test
        // siguiente). Con BM25-es (1.7) los términos van con stem, igual
        // que en el índice (lechuza→lechuz, vigila→vigil).
        assert_eq!(fts_match_query("lechuza vigila"), "\"lechuz\" OR \"vigil\"");
        assert_eq!(fts_match_query("उल्लू स्मृति"), "\"उल्लू\" OR \"स्मृति\"");
        assert_eq!(fts_match_query(""), "");
        assert_eq!(fts_match_query("猫"), "\"猫\"");
    }

    /// Cierre 2.1 (U98): la consulta FTS va en OR y sin palabras vacías
    /// ES/EN; BM25 ordena (más términos casados = antes). Con AND, una
    /// pregunta en lenguaje normal exigía TODAS sus palabras en el nodo
    /// y el recall caía a 0/40 en el banco del TL.
    #[test]
    fn fts_match_query_or_sin_vacias_ni_repetidas() {
        // ES: «qué/la/del» fuera; el resto en OR, con stem como el índice.
        assert_eq!(
            fts_match_query("¿qué lechuza vigila la memoria del zorro?"),
            "\"lechuz\" OR \"vigil\" OR \"memor\" OR \"zorr\""
        );
        // EN: «what/does/the/over» fuera (antes solo salían las ES y con
        // OR habrían casado en casi cualquier nodo inglés).
        assert_eq!(
            fts_match_query("what does the owl watch over the family"),
            "\"owl\" OR \"watch\" OR \"family\""
        );
        // Negación se queda, como en el índice.
        assert_eq!(fts_match_query("no puede comer"), "\"no\" OR \"pued\" OR \"com\"");
        // Repetidas una sola vez: no inflan BM25 ni gastan el tope.
        assert_eq!(fts_match_query("memoria memoria memoria"), "\"memor\"");
        // CJK: unigramas y bigramas todos en OR (la frase contigua casa
        // más bigramas y BM25 la pone antes; sin grupo AND que exija
        // cada unigrama).
        assert_eq!(
            fts_match_query("猫头鹰守护记忆"),
            "\"猫\" OR \"猫头\" OR \"头\" OR \"头鹰\" OR \"鹰\" OR \"鹰守\" OR \"守\" \
             OR \"守护\" OR \"护\" OR \"护记\" OR \"记\" OR \"记忆\" OR \"忆\""
        );
        // Solo vacías = consulta vacía (el llamante decide el respaldo).
        assert_eq!(fts_match_query("de la que the of and"), "");
    }

    /// Banco léxico mínimo por idioma: 8 documentos, 4 consultas-subfrase
    /// cuyo documento diana es el primero. Recall@5 = diana entre los 5
    /// primeros por solape de tokens (score > 0). Mide antes (tokenizador
    /// viejo) y después; ES/EN no puede bajar.
    #[test]
    fn banco_recall_lexico_antes_despues() {
        // (idioma, documentos, consultas) — diana = documentos[0] por consulta
        // rotando: cada consulta apunta a un documento distinto (i % 8).
        let bancos: &[(&str, &[&str], &[(usize, &str)])] = &[
            (
                "es",
                &[
                    "la lechuza vigila siempre la memoria de la familia",
                    "el perro duerme en el jardín de la casa",
                    "la receta de pan lleva harina agua y sal",
                    "el tren llega a la estación por la mañana",
                    "mi hermana estudia medicina en la universidad",
                    "el río baja tranquilo entre los árboles verdes",
                    "compramos fruta fresca en el mercado del pueblo",
                    "la biblioteca abre los sábados hasta tarde",
                ],
                &[
                    (0, "lechuza vigila memoria"),
                    (1, "perro duerme jardín"),
                    (2, "receta pan harina"),
                    (3, "tren estación mañana"),
                ],
            ),
            (
                "en",
                &[
                    "the owl always watches over the family memory",
                    "the dog sleeps in the garden of the house",
                    "the bread recipe needs flour water and salt",
                    "the train arrives at the station in the morning",
                    "my sister studies medicine at the university",
                    "the river flows quietly between the green trees",
                    "we buy fresh fruit at the village market",
                    "the library opens on saturdays until late",
                ],
                &[
                    (0, "owl watches memory"),
                    (1, "dog sleeps garden"),
                    (2, "bread recipe flour"),
                    (3, "train station morning"),
                ],
            ),
            (
                "ar",
                &[
                    "البومة تراقب دائما ذاكرة العائلة",
                    "الكلب ينام في حديقة المنزل",
                    "وصفة الخبز تحتاج دقيق وماء وملح",
                    "القطار يصل إلى المحطة في الصباح",
                    "أختي تدرس الطب في الجامعة",
                    "النهر يجري بهدوء بين الأشجار الخضراء",
                    "نشتري فاكهة طازجة من سوق القرية",
                    "المكتبة تفتح أيام السبت حتى وقت متأخر",
                ],
                &[
                    (0, "البومة تراقب ذاكرة"),
                    (1, "الكلب ينام حديقة"),
                    (2, "وصفة الخبز دقيق"),
                    (3, "القطار المحطة الصباح"),
                    (0, "ٱلْبُومَةُ تُرَاقِبُ ذَاكِرَةَ ٱلْعَائِلَةِ"),
                ],
            ),
            (
                "zh",
                &[
                    "猫头鹰始终守护着家庭的记忆",
                    "狗在房子的花园里睡觉",
                    "面包食谱需要面粉水和盐",
                    "火车早上到达车站",
                    "我姐姐在大学学习医学",
                    "河流在绿树之间静静流淌",
                    "我们在村庄市场买新鲜水果",
                    "图书馆星期六开到很晚",
                ],
                &[(0, "猫头鹰守护记忆"), (1, "狗花园睡觉"), (2, "面包面粉"), (3, "火车车站"), (0, "守护着家庭")],
            ),
            (
                "hi",
                &[
                    "उल्लू हमेशा परिवार की स्मृति की रक्षा करता है",
                    "कुत्ता घर के बगीचे में सोता है",
                    "रोटी की विधि में आटा पानी और नमक चाहिए",
                    "ट्रेन सुबह स्टेशन पर पहुँचती है",
                    "मेरी बहन विश्वविद्यालय में चिकित्सा पढ़ती है",
                    "नदी हरे पेड़ों के बीच शांत बहती है",
                    "हम गाँव के बाज़ार से ताज़ा फल खरीदते हैं",
                    "पुस्तकालय शनिवार को देर तक खुला रहता है",
                ],
                &[
                    (0, "उल्लू स्मृति रक्षा"),
                    (1, "कुत्ता बगीचे सोता"),
                    (2, "रोटी आटा नमक"),
                    (3, "ट्रेन स्टेशन सुबह"),
                    (0, "स्मृति"),
                ],
            ),
        ];

        fn recall_at_5(
            docs: &[&str],
            queries: &[(usize, &str)],
            tok: fn(&str) -> Vec<String>,
        ) -> f64 {
            let doc_tokens: Vec<Vec<String>> = docs.iter().map(|d| tok(d)).collect();
            let mut hits = 0usize;
            for &(target, q) in queries {
                let qt = tok(q);
                let mut scored: Vec<(usize, usize)> = doc_tokens
                    .iter()
                    .enumerate()
                    .map(|(di, dt)| {
                        let score = qt.iter().filter(|t| dt.contains(t)).count();
                        (di, score)
                    })
                    .filter(|&(_, s)| s > 0)
                    .collect();
                scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                if scored.iter().take(5).any(|&(di, _)| di == target) {
                    hits += 1;
                }
            }
            hits as f64 / queries.len() as f64
        }

        for (idioma, docs, queries) in bancos {
            let antes = recall_at_5(docs, queries, tokenize_old);
            let despues = recall_at_5(docs, queries, tokenize);
            println!("recall@5 {idioma}: antes={antes:.3} despues={despues:.3}");
            assert!(
                despues >= 0.8,
                "{idioma}: recall@5 despues={despues:.3} < 0.8 (antes={antes:.3})"
            );
            assert!(
                despues >= antes - 0.01,
                "{idioma}: baja de {antes:.3} a {despues:.3}"
            );
        }
    }

    #[test]
    fn bm25_es_pliega_tildes_conserva_enye() {
        assert_eq!(normalize_es_token("revisión").as_deref(), Some("revision"));
        assert_eq!(normalize_es_token("año").as_deref(), Some("año"));
        assert_eq!(normalize_es_token("ano").as_deref(), Some("ano"));
        assert_ne!(normalize_es_token("año"), normalize_es_token("ano"));
        assert_eq!(normalize_es_token("niños"), normalize_es_token("niña"));
        assert_eq!(normalize_es_token("medicinas"), normalize_es_token("medicina"));
        assert_eq!(normalize_es_token("comiendo"), normalize_es_token("comer"));
        assert_eq!(normalize_es_token("vacunación"), normalize_es_token("vacunas"));
        // Stopwords fuera; negación y modales se quedan.
        assert_eq!(normalize_es_token("de"), None);
        assert_eq!(normalize_es_token("la"), None);
        assert!(normalize_es_token("sin").is_some());
        assert!(normalize_es_token("no").is_some());
        assert!(normalize_es_token("puede").is_some());
        // No latino intacto.
        assert_eq!(normalize_es_token("猫头").as_deref(), Some("猫头"));
        // Índice y consulta simétricos.
        assert_eq!(fts_index_text("La revisión del niño"), "revision niño niñ");
        assert_eq!(fts_match_query("revision nino"), "\"revision\" OR \"nin\"");
        assert_ne!(fts_match_query("año"), fts_match_query("ano"));
    }
}
