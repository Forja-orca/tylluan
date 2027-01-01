//! # Semantic Router
//!
//! Routes natural language queries to the correct guild using either:
//! - **Semantic matching** (with `--features semantic`): ONNX embeddings + cosine similarity
//! - **Keyword matching** (default, no ONNX): substring matching on guild descriptions
//!
//! The router maintains a static catalog of guild descriptors with pre-computed
//! description embeddings (when semantic feature is enabled).

pub mod catalog;
pub mod matcher;
/// ADR-033 R2: recuperador BM25 sobre descriptores (D202).
pub mod bm25;
pub mod tool_index;
pub mod embeddings;
pub mod system_snapshot;

pub mod inference_points_runtime;
