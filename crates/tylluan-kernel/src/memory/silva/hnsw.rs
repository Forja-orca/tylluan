use anyhow::Result;
use instant_distance::{Builder, HnswMap, Point, Search};
use serde::{Deserialize, Serialize};

pub const HNSW_THRESHOLD: usize = 12_000;

#[derive(Clone, Serialize, Deserialize)]
pub struct EmbPoint(pub Vec<f32>);

impl Point for EmbPoint {
    fn distance(&self, other: &Self) -> f32 {
        let dot: f32 = self.0.iter().zip(other.0.iter()).map(|(a, b)| a * b).sum();
        let na: f32 = self.0.iter().map(|x| x * x).sum::<f32>().sqrt();
        let nb: f32 = other.0.iter().map(|x| x * x).sum::<f32>().sqrt();
        if na == 0.0 || nb == 0.0 {
            return 1.0;
        }
        1.0 - (dot / (na * nb))
    }
}

/// Serializable raw data for HNSW (points + node_ids, without built HnswMap).
#[derive(Serialize, Deserialize)]
pub struct HnswData {
    pub points: Vec<EmbPoint>,
    pub node_ids: Vec<String>,
}

/// Runtime HNSW index wrapping the built HnswMap + original data for serialization.
pub struct HnswIndex {
    pub map: HnswMap<EmbPoint, String>,
    pub node_ids: Vec<String>,
    pub(crate) points: Vec<EmbPoint>,
}

/// Hilos del pool de rayon de la reconstruccion del HNSW en segundo plano: la mitad de los
/// nucleos, entre 1 y 4. `instant_distance` reparte la construccion por el pool GLOBAL de
/// rayon (un hilo por nucleo): con 18.945 nodos y todos los nucleos al 100 % el servidor HTTP
/// dejaba de contestar 20-40 s (medido en el banco, 15-dic). Con 2 hilos fijos en una maquina
/// de 8 nucleos tardaba mas de 10 min y el guardian la abortaba; la mitad deja CPU libre sin
/// eternizarla.
pub fn hnsw_build_threads() -> usize {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    (cpus / 2).clamp(1, 4)
}

/// Igual que `build_hnsw`, pero con un pool de rayon propio de `hnsw_build_threads()` hilos.
/// Es bloqueante y de CPU: llamarla SIEMPRE desde `spawn_blocking`. Si no se puede crear el
/// pool cae a `build_hnsw` (pool global).
pub fn build_hnsw_limited(entries: Vec<(String, Vec<u8>)>) -> Option<HnswIndex> {
    match rayon::ThreadPoolBuilder::new()
        .num_threads(hnsw_build_threads())
        .thread_name(|i| format!("hnsw-build-{i}"))
        .build()
    {
        Ok(pool) => pool.install(|| build_hnsw(entries)),
        Err(e) => {
            tracing::warn!("HNSW: no se pudo crear el pool limitado ({e}); uso el pool global");
            build_hnsw(entries)
        }
    }
}

pub fn build_hnsw(entries: Vec<(String, Vec<u8>)>) -> Option<HnswIndex> {
    if entries.len() < HNSW_THRESHOLD {
        return None;
    }
    let node_ids: Vec<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    let points: Vec<EmbPoint> = entries
        .iter()
        .map(|(_, bytes)| EmbPoint(bytes_to_f32(bytes)))
        .collect();
    let values: Vec<String> = node_ids.clone();
    let map = Builder::default().build(points.clone(), values);
    Some(HnswIndex { map, node_ids, points })
}

pub fn search_hnsw(index: &HnswIndex, query_bytes: &[f32], k: usize) -> Vec<(String, f32)> {
    let query_point = EmbPoint(query_bytes.to_vec());
    let mut search = Search::default();
    index
        .map
        .search(&query_point, &mut search)
        .take(k)
        .map(|item| (item.value.clone(), item.distance))
        .collect()
}

/// Serialize raw points + node_ids for storage.
pub fn serialize_hnsw_data(index: &HnswIndex) -> Result<Vec<u8>> {
    let data = HnswData {
        points: index.points.clone(),
        node_ids: index.node_ids.clone(),
    };
    Ok(bincode::serialize(&data)?)
}

/// Deserialize raw data and rebuild the HnswMap.
pub fn deserialize_hnsw_rebuild(bytes: &[u8]) -> Result<HnswIndex> {
    let data: HnswData = bincode::deserialize(bytes)?;
    let values: Vec<String> = data.node_ids.clone();
    let map = Builder::default().build(data.points.clone(), values);
    Ok(HnswIndex {
        map,
        node_ids: data.node_ids,
        points: data.points,
    })
}

fn bytes_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

#[cfg(test)]
mod build_threads_tests {
    use super::hnsw_build_threads;

    // La reconstruccion del HNSW no puede acaparar todos los nucleos (el servidor dejaba de
    // contestar) ni quedarse en 1 hilo fijo. MUTACION: devolver los nucleos enteros (sin
    // dividir ni acotar) deja este test en rojo en cualquier maquina de 6 o mas nucleos.
    #[test]
    fn la_reconstruccion_del_hnsw_usa_entre_1_y_4_hilos_y_nunca_todos_los_nucleos() {
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        let n = hnsw_build_threads();
        assert!((1..=4).contains(&n), "hilos fuera de 1..=4: {n}");
        if cpus >= 2 {
            assert!(n < cpus, "no debe usar todos los nucleos ({n} de {cpus})");
        }
    }
}
