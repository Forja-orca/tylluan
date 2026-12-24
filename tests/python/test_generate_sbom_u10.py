"""U10: SBOM CycloneDX desde Cargo.lock + adjunto en la release."""
import importlib.util
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location(
    "generate_sbom", ROOT / "scripts" / "generate_sbom.py"
)
sbom_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(sbom_mod)

LOCK = """
version = 4

[[package]]
name = "beta"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bbbb"
dependencies = [
 "alpha 1.0.0",
]

[[package]]
name = "alpha"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaa"

[[package]]
name = "tylluan-kernel"
version = "0.1.0"
dependencies = [
 "alpha 1.0.0",
 "beta 2.0.0",
]
"""


def test_u10_sbom_componentes_hashes_y_dependencias():
    packages = sbom_mod.parse_cargo_lock(LOCK)
    assert [p["name"] for p in packages] == ["alpha", "beta", "tylluan-kernel"]
    sbom = sbom_mod.build_sbom(packages)
    assert sbom["bomFormat"] == "CycloneDX"
    assert sbom["specVersion"] == "1.5"
    by_name = {c["name"]: c for c in sbom["components"]}
    assert by_name["alpha"]["purl"] == "pkg:cargo/alpha@1.0.0"
    assert by_name["alpha"]["hashes"] == [{"alg": "SHA-256", "content": "aaaa"}]
    deps = {d["ref"]: d["dependsOn"] for d in sbom["dependencies"]}
    assert deps["pkg:cargo/beta@2.0.0"] == ["pkg:cargo/alpha@1.0.0"]
    assert deps["pkg:cargo/tylluan-kernel@0.1.0"] == [
        "pkg:cargo/alpha@1.0.0",
        "pkg:cargo/beta@2.0.0",
    ]
    # Determinista: mismo lock, mismo JSON byte a byte.
    again = sbom_mod.build_sbom(sbom_mod.parse_cargo_lock(LOCK))
    assert json.dumps(sbom) == json.dumps(again)


def test_u10_release_adjunta_sbom():
    release = (ROOT / ".github" / "workflows" / "release.yml").read_text(
        encoding="utf-8"
    )
    assert "generate_sbom.py" in release
    assert "sbom.cdx.json" in release
    # Adjunto al draft, no solo generado en el runner.
    files_block = release.split("files: |", 1)[1]
    assert "sbom.cdx.json" in files_block
