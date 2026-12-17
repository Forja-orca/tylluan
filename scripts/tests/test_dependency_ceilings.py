"""C-08 (D8): ninguna ruta de instalacion Python sin techo.

El lock con hashes es la version exacta; pyproject/optional son rangos
para quien instala por ahi, y un rango sin techo instala lo que pip
resuelva ese dia. Este test falla si una dependencia pierde su techo o
si un mensaje de error sugiere `pip install` a pelo.
"""
import pathlib
import re
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[2]


def _assert_ceiling(spec: str) -> None:
    assert "<" in spec, f"dependencia sin techo: {spec}"


def test_pyproject_dependencies_have_ceilings():
    data = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    specs = list(data["project"]["dependencies"])
    for extra in data["project"].get("optional-dependencies", {}).values():
        specs.extend(extra)
    specs.extend(data["build-system"]["requires"])
    assert specs
    for spec in specs:
        _assert_ceiling(spec)


def test_requirements_files_have_ceilings():
    for name in ("guilds/requirements.txt", "guilds/requirements-optional.txt"):
        for line in (ROOT / name).read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            _assert_ceiling(line)


def test_no_bare_pip_install_suggestions_in_guilds():
    offenders = []
    for py in (ROOT / "guilds").rglob("*.py"):
        text = py.read_text(errors="ignore")
        for m in re.finditer(r"pip install (?![-'])", text):
            offenders.append(f"{py.relative_to(ROOT)}: ...{text[max(0,m.start()-30):m.start()+40]!r}")
    assert not offenders, offenders
