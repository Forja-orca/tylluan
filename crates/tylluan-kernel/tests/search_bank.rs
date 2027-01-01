//! Search bank (CAMINO 2.3): the search must not get worse without CI noticing.
//!
//! Synthetic corpus (`scripts/bench/search_bank.json`) loaded into an in-memory
//! SilvaDB and asked through the real `SilvaDB::search` (FTS5 + BM25, no
//! models, no network). Raise the floors when the search improves; lowering
//! them is a decision, not a fix.

use tylluan_kernel::memory::silva::SilvaDB;

/// Queries whose expected document must be in the first five results.
const FLOOR_TOP5: usize = 26;
/// Queries whose expected document must come first.
const FLOOR_TOP1: usize = 26;

const BANK: &str = include_str!("../../../scripts/bench/search_bank.json");

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn search_bank_does_not_drop() {
    let bank: serde_json::Value = serde_json::from_str(BANK).expect("bank is valid JSON");
    let db = SilvaDB::in_memory().await.expect("in-memory db");
    for doc in bank["documents"].as_array().expect("documents") {
        db.upsert_node(
            doc["id"].as_str().expect("id"),
            "agent_memory",
            doc["content"].as_str().expect("content"),
            "{}",
        )
        .await
        .expect("insert");
    }

    let queries = bank["queries"].as_array().expect("queries");
    let (mut top1, mut top5) = (0, 0);
    for query in queries {
        let question = query["q"].as_str().expect("q");
        let expected = query["expected"].as_str().expect("expected");
        let hits = db.search(question, 5, None).await.expect("search");
        let position = hits.iter().position(|node| node.id == expected);
        match position {
            Some(0) => {
                top1 += 1;
                top5 += 1;
            }
            Some(_) => top5 += 1,
            None => {}
        }
        if position != Some(0) {
            println!("not first: {question} -> position {position:?}");
        }
    }

    println!("search bank: top1 {top1}/{n}, top5 {top5}/{n}", n = queries.len());
    assert!(top5 >= FLOOR_TOP5, "top5 dropped: {top5} < {FLOOR_TOP5}");
    assert!(top1 >= FLOOR_TOP1, "top1 dropped: {top1} < {FLOOR_TOP1}");
}
