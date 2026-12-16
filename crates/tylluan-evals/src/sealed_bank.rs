//! 0.1 — Banco sellado es/en de memoria doméstica (oleada 0, equipo F).
//!
//! Qué es: 30 hogares sintéticos × 50 consultas = 1.500 consultas
//! (750 es / 750 en; 750 mismo idioma que el hecho, 750 cruzadas), generadas
//! determinísticamente desde una semilla fija. Cada hogar se evalúa en su
//! propia SilvaDB en memoria (así vive la memoria de una familia: no se
//! mezclan hogares), con hechos y nodos de ruido que comparten vocabulario.
//!
//! Sellado: el manifiesto canónico del banco se resume con SHA-256
//! (`DispatchQueue::hash_of`, el mismo hash que liga aprobación y contenido)
//! y el test `sealed_bank_hash_is_pinned` fija ese resumen. Cambiar una
//! plantilla, un valor o la semilla rompe el test: el banco no se puede
//! retocar en silencio para que un cambio de memoria "mejore". Quien
//! desarrolle contra este banco debe usar la partición `dev` (hogares
//! pares); la partición `sealed` (impares) es la que cuenta para decidir,
//! y el informe da ambas por separado.
//!
//! Estadística: IC95 de Wilson para proporciones, IC95 por hogar
//! (media ±1,96·sd/√30, honesto con el agrupamiento por hogar), diferencia
//! pareada con bootstrap determinista y potencia de McNemar para detectar
//! 5 puntos con n=1.500. Sin embeddings: FTS/híbrido textual de SilvaDB
//! (límite declarado; con bge-m3 los números serán otros y el banco sirve
//! igual para comparar antes/después).

use std::time::Instant;

use serde::Serialize;
use tylluan_kernel::memory::silva::SilvaDB;
use tylluan_kernel::security::dispatch_queue::DispatchQueue;

/// Semilla del banco. Cambiarla = banco nuevo = resumen nuevo.
pub const SEALED_SEED: u64 = 0x7411_2026_1216;
pub const HOUSEHOLDS: usize = 30;
#[allow(dead_code)] // lo usa el test de forma del banco
pub const QUERIES_PER_HOUSEHOLD: usize = 50;
/// SHA-256 del manifiesto canónico. Fijado por test; ver cabecera del módulo.
pub const SEALED_MANIFEST_SHA256: &str =
    "2a3a3d34f2a4f108e16ab5198407f01ff15971d83abf98d67e01afa982da156c";

/// PRNG determinista (xorshift64*): reproducible entre plataformas y
/// versiones de Rust, sin dependencias nuevas.
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.below(i + 1);
            v.swap(i, j);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Lang {
    Es,
    En,
}

#[derive(Debug, Clone, Serialize)]
pub struct BankNode {
    pub id: String,
    pub content: String,
    pub relevant: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BankQuery {
    pub household: usize,
    pub lang: Lang,
    /// true si la consulta va en el otro idioma que el hecho guardado.
    pub cross_lang: bool,
    pub text: String,
    pub relevant_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Household {
    pub index: usize,
    pub nodes: Vec<BankNode>,
    pub queries: Vec<BankQuery>,
}

struct Attr {
    es: &'static str,
    en: &'static str,
    values: &'static [&'static str],
}

/// 25 atributos domésticos inocuos; valores compartidos es/en (nombres
/// propios y sustantivos que una familia guardaría tal cual).
const ATTRS: &[Attr] = &[
    Attr { es: "color favorito", en: "favorite color", values: &["verde oliva", "azul marino", "rojo teja", "amarillo mostaza", "morado", "turquesa", "gris perla", "naranja"] },
    Attr { es: "comida favorita", en: "favorite food", values: &["paella de verduras", "lentejas con chorizo", "tortilla de patatas", "gazpacho", "fabada", "pisto manchego", "croquetas de jamón", "sopa de ajo"] },
    Attr { es: "deporte favorito", en: "favorite sport", values: &["natación", "senderismo", "ciclismo", "pádel", "escalada", "remo", "atletismo", "baloncesto"] },
    Attr { es: "instrumento musical", en: "musical instrument", values: &["guitarra española", "piano", "violín", "flauta travesera", "acordeón", "trompeta", "ukelele", "clarinete"] },
    Attr { es: "libro favorito", en: "favorite book", values: &["Don Quijote", "La sombra del viento", "Cien años de soledad", "El principito", "Los pilares de la tierra", "Marina", "El nombre del viento", "Patria"] },
    Attr { es: "ciudad de nacimiento", en: "birth city", values: &["Valencia", "Bilbao", "Granada", "Zaragoza", "A Coruña", "Murcia", "Valladolid", "Alicante"] },
    Attr { es: "barrio donde vive", en: "neighborhood", values: &["Malasaña", "Gràcia", "Ruzafa", "Triana", "Casco Viejo", "Lavapiés", "El Carmen", "San Andrés"] },
    Attr { es: "mascota", en: "pet", values: &["una gata llamada Niebla", "un perro llamado Bruno", "una tortuga llamada Lenta", "un canario llamado Sol", "una coneja llamada Brisa", "un gato llamado Tinto", "una perra llamada Luna", "un hámster llamado Rueda"] },
    Attr { es: "planta favorita", en: "favorite plant", values: &["la buganvilla", "el romero", "la albahaca", "el olivo", "la lavanda", "el geranio", "la menta", "el jazmín"] },
    Attr { es: "bebida favorita", en: "favorite drink", values: &["zumo de naranja", "té verde", "café con leche", "horchata", "limonada casera", "batido de fresa", "infusión de manzanilla", "agua con gas"] },
    Attr { es: "postre favorito", en: "favorite dessert", values: &["flan de huevo", "tarta de queso", "arroz con leche", "natillas", "torrijas", "crema catalana", "bizcocho de limón", "helado de turrón"] },
    Attr { es: "equipo favorito", en: "favorite team", values: &["el Valencia", "el Athletic", "el Betis", "la Real Sociedad", "el Celta", "el Mallorca", "el Girona", "el Osasuna"] },
    Attr { es: "idioma que estudia", en: "language being studied", values: &["italiano", "alemán", "francés", "portugués", "japonés", "neerlandés", "catalán", "euskera"] },
    Attr { es: "afición principal", en: "main hobby", values: &["la fotografía analógica", "la carpintería", "el ajedrez", "la cerámica", "el bordado", "la astronomía", "la jardinería", "el coleccionismo de sellos"] },
    Attr { es: "estación favorita", en: "favorite season", values: &["la primavera", "el otoño", "el invierno", "el verano"] },
    Attr { es: "animal favorito", en: "favorite animal", values: &["la lechuza", "el lince", "la tortuga marina", "el zorro", "la golondrina", "el caballo", "la nutria", "el erizo"] },
    Attr { es: "flor favorita", en: "favorite flower", values: &["la azucena", "el clavel", "la margarita", "el girasol", "la violeta", "el lirio", "la amapola", "la hortensia"] },
    Attr { es: "juego de mesa favorito", en: "favorite board game", values: &["el ajedrez", "el parchís", "el dominó", "las damas", "el Scrabble", "el Catán", "el mus", "la oca"] },
    Attr { es: "asignatura favorita", en: "favorite subject", values: &["las matemáticas", "la historia", "la biología", "la literatura", "la geografía", "la física", "el dibujo", "la música"] },
    Attr { es: "fruta favorita", en: "favorite fruit", values: &["la piña", "la sandía", "el melocotón", "la pera", "el higo", "la granada", "el caqui", "la chirimoya"] },
    Attr { es: "destino de viaje soñado", en: "dream travel destination", values: &["Islandia", "Japón", "Patagonia", "Noruega", "Grecia", "Marruecos", "Canadá", "Nueva Zelanda"] },
    Attr { es: "herramienta favorita", en: "favorite tool", values: &["el destornillador de carraca", "la sierra de calar", "el taladro percutor", "la llave inglesa", "el nivel láser", "la lijadora orbital", "el formón", "la cinta métrica"] },
    Attr { es: "canción favorita", en: "favorite song", values: &["Mediterráneo", "La flaca", "Entre dos aguas", "Resistiré", "Un ramito de violetas", "Pájaros de barro", "La vereda de la puerta de atrás", "Cuéntame"] },
    Attr { es: "película favorita", en: "favorite film", values: &["El laberinto del fauno", "Amanece que no es poco", "Los lunes al sol", "Celda 211", "El secreto de sus ojos", "Volver", "La lengua de las mariposas", "Tesis"] },
    Attr { es: "rincón favorito de la casa", en: "favorite corner of the house", values: &["la terraza al atardecer", "el sillón junto a la ventana", "la mesa de la cocina", "el balcón con plantas", "el rincón de lectura", "el patio interior", "la galería acristalada", "el desván"] },
];

const NAMES: &[&str] = &[
    "Marta", "Iñigo", "Lucía", "Hugo", "Carmen", "Diego", "Nuria", "Pablo", "Aitana", "Raúl",
    "Beatriz", "Óscar", "Elena", "Marcos", "Alba", "Javier", "Rocío", "Andrés", "Silvia", "Tomás",
    "Irene", "Gonzalo", "Paula", "Rubén", "Cristina", "Álvaro", "Mercedes", "Fernando", "Julia", "Sergio",
];

const NOISE_ES: &[&str] = &[
    "Lista de la compra: leche, huevos, pan de centeno, tomates y aceite de oliva.",
    "El sábado hay que regar las plantas del balcón y bajar la basura orgánica.",
    "Recordatorio: la revisión de la caldera toca en noviembre, pedir cita.",
    "La vecina del tercero deja las llaves del trastero en el buzón cuando viaja.",
    "Cumpleaños de la abuela el día doce: reservar mesa para diez personas.",
    "El autobús de la línea siete pasa cada quince minutos por la esquina.",
    "Guardamos las mantas de invierno en el altillo del armario del pasillo.",
    "La biblioteca del barrio abre los domingos por la mañana hasta las dos.",
];
const NOISE_EN: &[&str] = &[
    "Shopping list: milk, eggs, rye bread, tomatoes and olive oil.",
    "On Saturday the balcony plants need watering and the organic bin goes out.",
    "Reminder: the boiler service is due in November, book an appointment.",
    "The neighbour on the third floor leaves the storage keys in the mailbox.",
    "Grandma's birthday is on the twelfth: book a table for ten people.",
    "The number seven bus passes the corner every fifteen minutes.",
    "We keep the winter blankets in the top of the hallway wardrobe.",
    "The neighbourhood library opens on Sunday mornings until two.",
];

/// Genera el banco completo. Determinista: misma semilla ⇒ mismo banco,
/// byte a byte, en cualquier máquina.
pub fn generate(seed: u64) -> Vec<Household> {
    let mut rng = Rng::new(seed);
    let mut households = Vec::with_capacity(HOUSEHOLDS);
    for h in 0..HOUSEHOLDS {
        // 4 personas por hogar, sin repetir dentro del hogar.
        let mut name_idx: Vec<usize> = (0..NAMES.len()).collect();
        rng.shuffle(&mut name_idx);
        let persons: Vec<&str> = name_idx[..4].iter().map(|&i| NAMES[i]).collect();

        let mut nodes = Vec::new();
        let mut queries = Vec::new();
        for (ai, attr) in ATTRS.iter().enumerate() {
            let person = persons[ai % persons.len()];
            let value = attr.values[rng.below(attr.values.len())];
            let fact_lang = if rng.below(2) == 0 { Lang::Es } else { Lang::En };
            let id = format!("hogar{h:02}:hecho{ai:02}");
            let content = match fact_lang {
                Lang::Es => format!("En casa, {person} tiene como {} {value}.", attr.es),
                Lang::En => format!("At home, {person}'s {} is {value}.", attr.en),
            };
            nodes.push(BankNode { id: id.clone(), content, relevant: true });
            // Consulta en el idioma del hecho y consulta cruzada.
            for cross in [false, true] {
                let qlang = if cross {
                    match fact_lang { Lang::Es => Lang::En, Lang::En => Lang::Es }
                } else {
                    fact_lang
                };
                // Consulta estilo agente (palabras clave, como llega a
                // tylluan_recall), no pregunta natural: el FTS es AND de
                // todos los términos y una pregunta natural sin embeddings
                // da R@5=0,000 medido (cuál/es/el/de no están en el hecho).
                // Ese suelo queda registrado en la ficha; el banco mide
                // memoria, no el suelo de un modo que nadie usa así.
                let text = match qlang {
                    Lang::Es => format!("{person} {}", attr.es),
                    Lang::En => format!("{person} {}", attr.en),
                };
                queries.push(BankQuery {
                    household: h,
                    lang: qlang,
                    cross_lang: cross,
                    text,
                    relevant_id: id.clone(),
                });
            }
        }
        // Ruido con vocabulario compartido (no responde a ninguna consulta).
        for i in 0..15 {
            let content = if rng.below(2) == 0 {
                NOISE_ES[rng.below(NOISE_ES.len())]
            } else {
                NOISE_EN[rng.below(NOISE_EN.len())]
            };
            nodes.push(BankNode {
                id: format!("hogar{h:02}:ruido{i:02}"),
                content: content.to_string(),
                relevant: false,
            });
        }
        rng.shuffle(&mut nodes);
        households.push(Household { index: h, nodes, queries });
    }
    households
}

/// Manifiesto canónico: una línea por nodo y consulta, orden fijo.
pub fn manifest(bank: &[Household]) -> String {
    let mut out = String::new();
    for hh in bank {
        for n in &hh.nodes {
            out.push_str(&format!("N\t{}\t{}\n", n.id, n.content));
        }
        for q in &hh.queries {
            out.push_str(&format!(
                "Q\t{}\t{:?}\t{}\t{}\t{}\n",
                q.household, q.lang, q.cross_lang, q.text, q.relevant_id
            ));
        }
    }
    out
}

pub fn manifest_sha256(bank: &[Household]) -> String {
    DispatchQueue::hash_of(&manifest(bank))
}

// ── Estadística ─────────────────────────────────────────────────────────────

/// IC95 de Wilson para una proporción k/n. Devuelve (p, lo, hi).
pub fn wilson95(k: usize, n: usize) -> (f64, f64, f64) {
    if n == 0 {
        return (0.0, 0.0, 0.0);
    }
    let z = 1.959_964_f64;
    let p = k as f64 / n as f64;
    let denom = 1.0 + z * z / n as f64;
    let centre = (p + z * z / (2.0 * n as f64)) / denom;
    let half = z * ((p * (1.0 - p) + z * z / (4.0 * n as f64)) / n as f64).sqrt() / denom;
    (p, (centre - half).max(0.0), (centre + half).min(1.0))
}

/// IC95 de la media por hogar (agrupamiento honesto): (media, lo, hi).
pub fn household_mean_ci95(per_household: &[f64]) -> (f64, f64, f64) {
    let n = per_household.len() as f64;
    if n < 2.0 {
        return (per_household.first().copied().unwrap_or(0.0), 0.0, 1.0);
    }
    let mean = per_household.iter().sum::<f64>() / n;
    let var = per_household.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0);
    let half = 1.959_964 * (var / n).sqrt();
    (mean, (mean - half).max(0.0), (mean + half).min(1.0))
}

/// Diferencia pareada (b − a) con IC95 bootstrap determinista.
/// `a`/`b`: acierto por consulta del sistema base y del comparado.
pub fn paired_diff_ci95(a: &[bool], b: &[bool], seed: u64) -> (f64, f64, f64) {
    assert_eq!(a.len(), b.len());
    let n = a.len();
    if n == 0 {
        return (0.0, 0.0, 0.0);
    }
    let diff = |idx: &[usize]| -> f64 {
        idx.iter()
            .map(|&i| (b[i] as i32 - a[i] as i32) as f64)
            .sum::<f64>()
            / n as f64
    };
    let point = diff(&(0..n).collect::<Vec<_>>());
    let mut rng = Rng::new(seed);
    let reps = 2000;
    let mut samples: Vec<f64> = Vec::with_capacity(reps);
    let mut idx = vec![0usize; n];
    for _ in 0..reps {
        for slot in idx.iter_mut() {
            *slot = rng.below(n);
        }
        samples.push(diff(&idx));
    }
    samples.sort_by(|x, y| x.partial_cmp(y).unwrap());
    (point, samples[(reps as f64 * 0.025) as usize], samples[(reps as f64 * 0.975) as usize - 1])
}

/// Potencia (simulada, semilla fija) de McNemar para detectar una mejora
/// de 5 puntos con n consultas pareadas: base 0,80 → 0,85 con discordancia
/// total 0,12 (p01=0,085 gana, p10=0,035 pierde). Alfa 0,05 bilateral.
pub fn power_detect_5pp(n: usize, seed: u64) -> f64 {
    let mut rng = Rng::new(seed);
    let sims = 2000;
    let mut detected = 0usize;
    for _ in 0..sims {
        let (mut b, mut c) = (0usize, 0usize); // b: solo nuevo acierta; c: solo base
        for _ in 0..n {
            let u = rng.next_u64() as f64 / u64::MAX as f64;
            if u < 0.085 {
                b += 1;
            } else if u < 0.12 {
                c += 1;
            }
        }
        if b + c > 0 {
            let z = (b as f64 - c as f64).abs() / ((b + c) as f64).sqrt();
            if z > 1.959_964 {
                detected += 1;
            }
        }
    }
    detected as f64 / sims as f64
}

// ── Ejecución contra SilvaDB real ───────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct SliceReport {
    pub name: String,
    pub n: usize,
    pub recall_at_1: f64,
    pub recall_at_5: f64,
    pub recall5_ci95: [f64; 2],
}

#[derive(Debug, Clone, Serialize)]
pub struct SealedReport {
    pub seed: u64,
    pub manifest_sha256: String,
    pub households: usize,
    pub queries: usize,
    pub nodes: usize,
    pub embedding: String,
    pub slices: Vec<SliceReport>,
    pub household_recall5_mean: f64,
    pub household_recall5_ci95: [f64; 2],
    /// Sonda de sensibilidad: misma banca con la consulta degradada
    /// (sin nombre de persona). Diferencia pareada degradado − base.
    pub sensitivity_diff: f64,
    pub sensitivity_diff_ci95: [f64; 2],
    pub power_detect_5pp_n1500: f64,
    pub elapsed_ms: u64,
}

struct Outcome {
    lang: Lang,
    cross: bool,
    household: usize,
    hit1: bool,
    hit5: bool,
    degraded_hit5: bool,
}

async fn run_household(hh: &Household) -> Vec<Outcome> {
    let db = SilvaDB::in_memory().await.expect("SilvaDB en memoria");
    for node in &hh.nodes {
        db.upsert_node(&node.id, "fact", &node.content, "{}")
            .await
            .expect("insertar nodo del banco");
    }
    let mut out = Vec::with_capacity(hh.queries.len());
    for q in &hh.queries {
        let results = db
            .search_hybrid(&q.text, None, 5, None, false)
            .await
            .unwrap_or_default();
        let hit1 = results.first().is_some_and(|(n, _)| n.id == q.relevant_id);
        let hit5 = results.iter().any(|(n, _)| n.id == q.relevant_id);
        // Degradación simulada de regresión: el router confunde el
        // atributo (consulta por otro atributo de la misma persona).
        let person = q.text.split_whitespace().next().unwrap_or("");
        let degraded_q = match q.lang {
            Lang::Es => format!("{person} deporte favorito"),
            Lang::En => format!("{person} favorite sport"),
        };
        let degraded = db
            .search_hybrid(&degraded_q, None, 5, None, false)
            .await
            .unwrap_or_default();
        let degraded_hit5 = degraded.iter().any(|(n, _)| n.id == q.relevant_id);
        out.push(Outcome {
            lang: q.lang,
            cross: q.cross_lang,
            household: q.household,
            hit1,
            hit5,
            degraded_hit5,
        });
    }
    out
}

fn slice(name: &str, outcomes: &[&Outcome]) -> SliceReport {
    let n = outcomes.len();
    let h1 = outcomes.iter().filter(|o| o.hit1).count();
    let h5 = outcomes.iter().filter(|o| o.hit5).count();
    let (_, lo, hi) = wilson95(h5, n);
    SliceReport {
        name: name.to_string(),
        n,
        recall_at_1: if n > 0 { h1 as f64 / n as f64 } else { 0.0 },
        recall_at_5: if n > 0 { h5 as f64 / n as f64 } else { 0.0 },
        recall5_ci95: [lo, hi],
    }
}

/// Corre el banco completo contra SilvaDB (FTS/híbrido sin embeddings).
pub async fn run_sealed_bank() -> SealedReport {
    let start = Instant::now();
    let bank = generate(SEALED_SEED);
    let sha = manifest_sha256(&bank);
    let mut outcomes: Vec<Outcome> = Vec::new();
    for hh in &bank {
        outcomes.extend(run_household(hh).await);
    }
    let all: Vec<&Outcome> = outcomes.iter().collect();
    let pick = |f: &dyn Fn(&Outcome) -> bool| -> Vec<&Outcome> {
        outcomes.iter().filter(|o| f(o)).collect()
    };
    let slices = vec![
        slice("total", &all),
        slice("es", &pick(&|o| o.lang == Lang::Es)),
        slice("en", &pick(&|o| o.lang == Lang::En)),
        slice("mismo_idioma", &pick(&|o| !o.cross)),
        slice("cruzado_es_en", &pick(&|o| o.cross)),
        slice("dev_hogares_pares", &pick(&|o| o.household % 2 == 0)),
        slice("sellado_hogares_impares", &pick(&|o| o.household % 2 == 1)),
    ];
    let per_household: Vec<f64> = (0..HOUSEHOLDS)
        .map(|h| {
            let rows: Vec<&Outcome> = outcomes.iter().filter(|o| o.household == h).collect();
            rows.iter().filter(|o| o.hit5).count() as f64 / rows.len().max(1) as f64
        })
        .collect();
    let (hh_mean, hh_lo, hh_hi) = household_mean_ci95(&per_household);
    let base: Vec<bool> = outcomes.iter().map(|o| o.hit5).collect();
    let degraded: Vec<bool> = outcomes.iter().map(|o| o.degraded_hit5).collect();
    let (diff, dlo, dhi) = paired_diff_ci95(&base, &degraded, SEALED_SEED ^ 0xB007);
    SealedReport {
        seed: SEALED_SEED,
        manifest_sha256: sha,
        households: bank.len(),
        queries: outcomes.len(),
        nodes: bank.iter().map(|h| h.nodes.len()).sum(),
        embedding: "ninguno (FTS/híbrido textual SilvaDB)".to_string(),
        slices,
        household_recall5_mean: hh_mean,
        household_recall5_ci95: [hh_lo, hh_hi],
        sensitivity_diff: diff,
        sensitivity_diff_ci95: [dlo, dhi],
        power_detect_5pp_n1500: power_detect_5pp(1500, SEALED_SEED ^ 0x90FE),
        elapsed_ms: start.elapsed().as_millis() as u64,
    }
}

pub fn print_sealed_report(r: &SealedReport) {
    println!("  ══ BANCO SELLADO es/en (0.1) ══");
    println!("  hogares={} consultas={} nodos={} semilla={:#x}", r.households, r.queries, r.nodes, r.seed);
    println!("  manifiesto SHA-256: {}", r.manifest_sha256);
    println!("  embeddings: {}", r.embedding);
    for s in &r.slices {
        println!(
            "  {:26} n={:4}  R@1={:.3}  R@5={:.3}  IC95 R@5=[{:.3},{:.3}]",
            s.name, s.n, s.recall_at_1, s.recall_at_5, s.recall5_ci95[0], s.recall5_ci95[1]
        );
    }
    println!(
        "  R@5 por hogar: media={:.3} IC95=[{:.3},{:.3}]",
        r.household_recall5_mean, r.household_recall5_ci95[0], r.household_recall5_ci95[1]
    );
    println!(
        "  sonda sensibilidad (atributo confundido): diff={:+.3} IC95=[{:+.3},{:+.3}]",
        r.sensitivity_diff, r.sensitivity_diff_ci95[0], r.sensitivity_diff_ci95[1]
    );
    println!("  potencia detectar 5 puntos (n=1500, McNemar): {:.3}", r.power_detect_5pp_n1500);
    println!("  tiempo: {} ms", r.elapsed_ms);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_bank_shape_is_30_households_1500_queries_balanced() {
        let bank = generate(SEALED_SEED);
        assert_eq!(bank.len(), 30);
        let queries: Vec<&BankQuery> = bank.iter().flat_map(|h| &h.queries).collect();
        assert_eq!(queries.len(), 1500);
        assert_eq!(queries.iter().filter(|q| q.lang == Lang::Es).count(), 750);
        assert_eq!(queries.iter().filter(|q| q.lang == Lang::En).count(), 750);
        assert_eq!(queries.iter().filter(|q| q.cross_lang).count(), 750);
        for hh in &bank {
            assert_eq!(hh.queries.len(), QUERIES_PER_HOUSEHOLD);
            // Toda consulta apunta a un nodo relevante de su hogar.
            for q in &hh.queries {
                assert!(hh.nodes.iter().any(|n| n.id == q.relevant_id && n.relevant));
                // La consulta no filtra el valor: no contiene el contenido.
                assert!(!q.text.contains("tiene como") && !q.text.contains("is una"));
            }
        }
    }

    #[test]
    fn sealed_bank_is_deterministic_and_hash_is_pinned() {
        let a = manifest_sha256(&generate(SEALED_SEED));
        let b = manifest_sha256(&generate(SEALED_SEED));
        assert_eq!(a, b, "misma semilla ⇒ mismo banco");
        assert_eq!(
            a, SEALED_MANIFEST_SHA256,
            "el banco sellado cambió: si es intencionado, banco nuevo y resumen nuevo en el mismo commit"
        );
        assert_ne!(a, manifest_sha256(&generate(SEALED_SEED ^ 1)));
    }

    #[test]
    fn wilson95_matches_known_values() {
        // 80/100 → IC95 Wilson ≈ [0,711, 0,867] (tablas estándar).
        let (p, lo, hi) = wilson95(80, 100);
        assert!((p - 0.8).abs() < 1e-9);
        assert!((lo - 0.711).abs() < 0.002, "lo={lo}");
        assert!((hi - 0.867).abs() < 0.002, "hi={hi}");
        let (_, lo, hi) = wilson95(0, 1500);
        assert_eq!(lo, 0.0);
        assert!(hi < 0.003, "0/1500 hi={hi}");
    }

    #[test]
    fn power_to_detect_5pp_at_n1500_is_at_least_80_percent() {
        let power = power_detect_5pp(1500, SEALED_SEED ^ 0x90FE);
        assert!(power >= 0.80, "potencia={power}");
        // Y con n pequeño no: la métrica no es vacua.
        assert!(power_detect_5pp(100, SEALED_SEED ^ 0x90FE) < 0.5);
    }

    #[test]
    fn paired_diff_ci95_detects_planted_5pp_and_clears_zero() {
        // Sistema base 80 %, comparado 85 % plantado, n=1500 pareado.
        let mut rng = Rng::new(42);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for _ in 0..1500 {
            let u = rng.next_u64() as f64 / u64::MAX as f64;
            if u < 0.035 {
                a.push(true);
                b.push(false);
            } else if u < 0.12 {
                a.push(false);
                b.push(true);
            } else if u < 0.12 + 0.765 {
                a.push(true);
                b.push(true);
            } else {
                a.push(false);
                b.push(false);
            }
        }
        let (diff, lo, _hi) = paired_diff_ci95(&a, &b, 7);
        assert!((diff - 0.05).abs() < 0.02, "diff={diff}");
        assert!(lo > 0.0, "IC95 debe excluir 0: lo={lo}");
        // Sin diferencia plantada, el IC95 incluye 0.
        let (diff0, lo0, hi0) = paired_diff_ci95(&a, &a, 7);
        assert_eq!(diff0, 0.0);
        assert!(lo0 <= 0.0 && hi0 >= 0.0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sealed_bank_end_to_end_two_households_recall_floor() {
        // Integración contra SilvaDB real, subconjunto para CI ligera.
        // El banco completo corre por CLI: --suite sealed
        let bank = generate(SEALED_SEED);
        let mut hits = 0usize;
        let mut total = 0usize;
        for hh in &bank[..2] {
            let outcomes = run_household(hh).await;
            hits += outcomes.iter().filter(|o| o.hit5).count();
            total += outcomes.len();
        }
        assert_eq!(total, 100);
        let recall5 = hits as f64 / total as f64;
        // Sin embeddings: mismo idioma ~1, cruzado ~0 (FTS AND de todos
        // los términos). El total 0,5 es el suelo declarado del banco;
        // la mejora cruzada es lo que el banco debe detectar para B.
        assert!(recall5 >= 0.45, "R@5 subconjunto={recall5}");
    }
}
