//! Parametros fijos de recuperacion y de enrutado.

/// candidate_pool = limit * CANDIDATE_POOL_MULT (minimo 100).
pub const CANDIDATE_POOL_MULT: usize = 20;
/// Candidatos que pasan al reranker.
pub const RERANK_WINDOW: usize = 50;
/// Peso semantico de la busqueda hibrida, en centesimas (BM25 es el resto).
pub const SEMANTIC_WEIGHT: u32 = 70;
/// Bonificaciones de afinidad del enrutador, en centesimas.
pub const BUILDER_BONUS: u32 = 12;
pub const SCHOLAR_BONUS: u32 = 12;
pub const WARDEN_BONUS: u32 = 20;
