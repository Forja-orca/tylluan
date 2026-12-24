"""U39: los tests de integracion cableados en ci.yml no se descablean en silencio."""
import pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
WIRED = ("route_uniqueness", "exec_tools_declarations_cover_fn_table",
         "tool_description_corpus_v1")


def test_u39_static_integration_tests_wired_in_ci():
    ci = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    for name in WIRED:
        assert f"--test {name}" in ci, f"{name} sin cablear en ci.yml (U39)"
        assert (ROOT / f"crates/tylluan-kernel/tests/{name}.rs").exists(), name
