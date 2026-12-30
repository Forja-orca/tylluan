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
    /// IVF-DIMS3 (ALTO 1): dimension con la que se construyo el indice. Una consulta de
    /// otra dimension NO debe usarlo (EmbPoint::distance trunca al mas corto con zip y
    /// devuelve basura). Se deriva de los puntos, asi que los blobs persistidos viejos
    /// (HnswData sin este campo) siguen cargando igual.
    pub(crate) dim: usize,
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

/// IVF-DIMS2 (MEDIO): deja solo las entradas de la dimension mayoritaria (bytes/4).
/// Empate -> la dimension del primer vector (determinista, lo de antes). Las de otra
/// dimension re-entran cuando el reindexador las pase al modelo activo.
pub(crate) fn filter_majority_dim(entries: Vec<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
    if entries.is_empty() {
        return entries;
    }
    let first = entries[0].1.len() / 4;
    let mut counts: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (_, b) in entries.iter() {
        *counts.entry(b.len() / 4).or_insert(0) += 1;
    }
    let mut best = first;
    let mut best_count = counts.get(&first).copied().unwrap_or(0);
    for (&d, &c) in counts.iter() {
        if c > best_count {
            best_count = c;
            best = d;
        }
    }
    entries.into_iter().filter(|(_, b)| b.len() / 4 == best).collect()
}

pub fn build_hnsw(entries: Vec<(String, Vec<u8>)>) -> Option<HnswIndex> {
    if entries.len() < HNSW_THRESHOLD {
        return None;
    }
    // IVF-DIMS2 (MEDIO): mezclar dimensiones sesga el ranking (EmbPoint::distance hace
    // zip: trunca al mas corto y las normas salen de vectores de distinto largo). Se
    // construye solo con la dim mayoritaria.
    let entries = filter_majority_dim(entries);
    let node_ids: Vec<String> = entries.iter().map(|(id, _)| id.clone()).collect();
    let points: Vec<EmbPoint> = entries
        .iter()
        .map(|(_, bytes)| EmbPoint(bytes_to_f32(bytes)))
        .collect();
    let values: Vec<String> = node_ids.clone();
    let map = Builder::default().build(points.clone(), values);
    // IVF-DIMS3 (ALTO 1): tras el filtro de mayoria todos los puntos comparten dimension.
    let dim = points.first().map(|p| p.0.len()).unwrap_or(0);
    Some(HnswIndex { map, node_ids, points, dim })
}

pub fn search_hnsw(index: &HnswIndex, query_bytes: &[f32], k: usize) -> Vec<(String, f32)> {
    // IVF-DIMS3 (ALTO 1): si la consulta no tiene la dimension del indice, no se usa: con
    // zip la distancia trunca al mas corto y las normas salen de vectores de distinto
    // largo -> basura que ni llega a IVF ni a lineal. Vacio => quien llama cae al
    // respaldo (IVF guarda su propia dim; luego lineal).
    if index.dim != query_bytes.len() {
        tracing::debug!(
            "HNSW: consulta {}d != indice {}d; indice no usado (cae a IVF/lineal)",
            query_bytes.len(),
            index.dim
        );
        return Vec::new();
    }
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
    // IVF-DIMS3 (ALTO 1): la dimension se deriva de los puntos persistidos (HnswData no
    // la lleva, para no romper blobs viejos): el indice recargado tampoco se usa con dim
    // que no cuadra.
    let dim = data.points.first().map(|p| p.0.len()).unwrap_or(0);
    Ok(HnswIndex {
        map,
        node_ids: data.node_ids,
        points: data.points,
        dim,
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

#[cfg(test)]
mod ivf_dims2_tests {
    use super::filter_majority_dim;

    // IVF-DIMS2 (MEDIO): el HNSW se construye solo con la dimension mayoritaria; mezclar
    // dims sesga el ranking porque EmbPoint::distance trunca al mas corto (zip).
    #[test]
    fn el_hnsw_se_filtra_a_la_dim_mayoritaria() {
        let b384 = vec![0u8; 384 * 4];
        let b1024 = vec![0u8; 1024 * 4];
        let entries = vec![
            ("a".to_string(), b384.clone()),
            ("b".to_string(), b384.clone()),
            ("c".to_string(), b1024.clone()),
            ("d".to_string(), b1024.clone()),
            ("e".to_string(), b1024.clone()),
        ];
        let filtered = filter_majority_dim(entries);
        assert_eq!(filtered.len(), 3, "quedan solo las 3 de 1024d (mayoritarias)");
        assert!(filtered.iter().all(|(_, b)| b.len() == 1024 * 4), "todas 1024d");

        // Empate -> la del primero (determinista): 2x384 vs 2x1024 -> 384.
        let tie = vec![
            ("x".to_string(), b384.clone()),
            ("y".to_string(), b1024.clone()),
            ("z".to_string(), b384.clone()),
            ("w".to_string(), b1024.clone()),
        ];
        let filtered = filter_majority_dim(tie);
        assert_eq!(filtered.len(), 2, "en empate quedan las 2 del primero (384d)");
        assert!(filtered.iter().all(|(_, b)| b.len() == 384 * 4), "empate -> dim del primero");
    }
}

#[cfg(test)]
mod ivf_dims3_tests {
    use super::{deserialize_hnsw_rebuild, search_hnsw, serialize_hnsw_data, EmbPoint, HnswIndex};
    use instant_distance::Builder;

    // IVF-DIMS3 (ALTO 1): el indice HNSW guarda la dimension con la que se construyo y una
    // consulta de otra dimension NO debe usarlo: EmbPoint::distance trunca al mas corto
    // (zip) y devuelve basura sin llegar a IVF ni lineal. MUTACION (M6): quitar la guarda
    // de search_hnsw deja estos dos tests en rojo.
    fn index_4d() -> HnswIndex {
        let points = vec![
            EmbPoint(vec![1.0f32, 0.0, 0.0, 0.0]),
            EmbPoint(vec![0.9, 0.1, 0.0, 0.0]),
            EmbPoint(vec![0.0, 1.0, 0.0, 0.0]),
        ];
        let node_ids = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let values = node_ids.clone();
        let map = Builder::default().build(points.clone(), values);
        HnswIndex { map, node_ids, points, dim: 4 }
    }

    #[test]
    fn hnsw_no_se_usa_si_la_dim_de_la_consulta_no_cuadra() {
        let index = index_4d();
        assert_eq!(index.dim, 4, "el indice guarda su dimension");
        let same = search_hnsw(&index, &[1.0, 0.0, 0.0, 0.0], 3);
        assert!(!same.is_empty(), "con dim que cuadra devuelve candidatos");
        assert_eq!(same[0].0, "a", "el candidato correcto sale primero");
        let other = search_hnsw(&index, &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 3);
        assert!(other.is_empty(), "con dim que no cuadra no debe devolver basura del zip");
    }

    #[test]
    fn el_indice_persistido_recargado_respeta_la_dim() {
        let index = index_4d();
        let bytes = serialize_hnsw_data(&index).unwrap();
        let restored = deserialize_hnsw_rebuild(&bytes).unwrap();
        assert_eq!(restored.dim, 4, "la recarga deriva la dimension de los puntos");
        let other = search_hnsw(&restored, &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], 3);
        assert!(other.is_empty(), "el indice persistido recargado tampoco se usa con dim que no cuadra");
        let same = search_hnsw(&restored, &[1.0, 0.0, 0.0, 0.0], 3);
        assert!(!same.is_empty(), "con dim que cuadra la recarga sigue devolviendo candidatos");
    }
}
