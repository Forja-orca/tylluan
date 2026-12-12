//! U67b (T6621, P0): el arranque del kernel no debe anunciar `/sse` ni
//! «HTTP/SSE»; debe anunciar `/mcp`. Test sobre el fuente (patron read_src de
//! b20_auth_route_matrix.rs). La mutacion (volver a "HTTP/SSE") lo hace fallar.

fn read_src(rel: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

#[test]
fn u67b_arranque_no_anuncia_sse_en_logs() {
    let src = read_src("src/main.rs");
    for line in src.lines() {
        let l = line.trim_start();
        let es_log = l.starts_with("info!")
            || l.starts_with("println!")
            || l.starts_with("eprintln!")
            || l.starts_with("warn!");
        if es_log && (l.contains("/sse") || l.contains("HTTP/SSE")) {
            panic!("U67b: main.rs sigue anunciando SSE al arrancar: {l}");
        }
    }
}

#[test]
fn u67b_arranque_anuncia_mcp() {
    let src = read_src("src/main.rs");
    assert!(
        src.lines().any(|l| (l.contains("info!") || l.contains("println!")) && l.contains("/mcp")),
        "el arranque debe anunciar el endpoint /mcp"
    );
}