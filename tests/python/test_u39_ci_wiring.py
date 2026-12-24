"""U39: los tests de integracion cableados en ci.yml no se descablean en silencio."""
import pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
WIRED = (
    "route_uniqueness",
    "exec_tools_declarations_cover_fn_table",
    "tool_description_corpus_v1",
    "agent_session_persistence",
    "broadcast_integration",
    "cola_d35_acceptance",
    "coloquio_invisible_text",
    "coloquio_pagination_e2e",
    "concurrent_agents",
    "decide_admin_read_api",
    "decide_parity_e2e",
    "dump_catalog_test",
    "exec_like_tool_names",
    "exec_like_tool_names_all_guilds",
    "fingerprint_counters_endpoint_test",
    "health_sovereign_count",
    "http_endpoint_tests",
    "mcp_2026_07_28_tasks_test",
    "memory_write_concurrency",
    "oauth_f2_consent",
    "oauth_f2_scope_challenges",
    "oauth_operator_gate",
    "quarantine_endpoint_test",
    "repo_map_endpoint_test",
    "router_websearch_args",
    "runtime_tasks",
    "slo_target_config",
)


def test_u39_static_integration_tests_wired_in_ci():
    ci = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    for name in WIRED:
        assert f"--test {name}" in ci, f"{name} sin cablear en ci.yml (U39)"
        assert (ROOT / f"crates/tylluan-kernel/tests/{name}.rs").exists(), name
