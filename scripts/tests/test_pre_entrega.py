#!/usr/bin/env python3
"""test_pre_entrega.py — suite de fixtures del portero de pre-entrega (U59).

Corrida:  python scripts/tests/test_pre_entrega.py     (tarda ~1-2 min: cada
caso de artefacto monta y desmonta un worktree temporal de --ref)

Cada caso = una entrega fixture (o un arbol fixture) + rc esperado + motivo
esperado. Imprime tabla caso -> resultado -> rc y sale 1 si algo FALLA.
Las tres faltas documentadas de S02 tienen caso propio:
  - REGLA 13 (5 tests con #[cfg] sobre la funcion): s02_fix_arbol_regla13
    (mismo patron que el script de correccion de REGLA 13 del TL reescribio
    el 1-dic sobre s02_config_write_atomic.rs y s02_static_gate_config_write.rs).
  - cfg(windows) que no compilaba en Windows (set_var sin unsafe, T5626):
    s02_fix_sin_evidencia / s02_fix_con_evidencia.
  - parche caducado (hermes r1840: export distinto del arbol, apply rc=1):
    s02_fix_parche_caducado.
No escribe fuera de directorios temporales ni toca el kernel de produccion.
"""
from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts" / "pre_entrega.py"

DOCS_CIFRAS = {
    "README.md": "2114 tests across Rust kernel (lib), tylluan-link and tylluan-fsrs pass.\n",
    "README.es.md": "- **Tests:** 2114 tests entre el kernel de Rust (lib), tylluan-link y tylluan-fsrs.\n",
    "README.zh.md": "2114 个测试（2026 个内核库测试 + 76 个 tylluan-link + 12 个 tylluan-fsrs）全部通过。\n",
    "AGENTS.md": "**Tests:** 2026 lib tests (kernel) + 76 + 12 = 2114 en verde.\n",
    "CLAUDE.md": "**Tests:** 2026 kernel lib + 76 link lib + 12 fsrs = 2114 en verde.\n",
    "STATUS.md": "- **Tests:** 2114 (2026 kernel + 76 link + 12 fsrs), vigilado por scripts.\n",
}

INFORME_BUENO = """# INFORME fx (fixture U59)

## Impact
Fixture de prueba del portero de pre-entrega. No toca produccion ni el repo:
todo vive en directorios temporales y se borra al terminar.

Salida literal de la corrida de referencia:

```text
rc=0
LISTA PARA EL TL
```

## No verificado
Nada que destacar: esta fixture se ejecuta entera en cada corrida del test
y su resultado queda en la tabla caso -> resultado -> rc.
"""

PATCH_NUEVO = """diff --git a/u59_fx_scratch.txt b/u59_fx_scratch.txt
new file mode 100644
--- /dev/null
+++ b/u59_fx_scratch.txt
@@ -0,0 +1 @@
+scratch fixture U59 (fichero temporal, no existe en main)
"""

PATCH_RS_CFG_WINDOWS = """diff --git a/crates/tylluan-kernel/tests/u59_fx_s02.rs b/crates/tylluan-kernel/tests/u59_fx_s02.rs
new file mode 100644
--- /dev/null
+++ b/crates/tylluan-kernel/tests/u59_fx_s02.rs
@@ -0,0 +1,5 @@
+#[cfg(windows)]
+#[test]
+fn fx_s02_set_var_sin_unsafe() {
+    std::env::set_var("U59_FX", "1");
+}
"""

PATCH_CADUCADO = """diff --git a/NOEXISTE_U59.md b/NOEXISTE_U59.md
--- a/NOEXISTE_U59.md
+++ b/NOEXISTE_U59.md
@@ -1 +1 @@
-contenido fantasma que nunca existio en main (parche exportado de otra base)
+otro contenido fantasma distinto
"""

INFORME_SIN_IMPACT = INFORME_BUENO.replace("## Impact", "## Efecto")
INFORME_CON_EVIDENCIA_WINDOWS = INFORME_BUENO + """
Compilado en Windows antes de entregar (T5626):

```text
cargo test --test u59_fx_s02
test result: ok. 1 passed; 0 failed
rc=0
```
"""


def run(args, cwd=REPO_ROOT):
    r = subprocess.run([sys.executable, str(SCRIPT), *args], cwd=cwd,
                       capture_output=True, text=True, encoding="utf-8", errors="replace",
                       timeout=1200)
    return r.returncode, (r.stdout or "") + (r.stderr or "")


def write(p: Path, texto: str, encoding="utf-8", newline="\n"):
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_bytes(texto.encode(encoding) if encoding == "utf-8" else texto.encode(encoding))
    if newline == "\r\n":
        p.write_bytes(p.read_bytes().replace(b"\n", b"\r\n"))


def base_entregas(tmp: Path, nombre: str) -> Path:
    d = tmp / "entregas" / nombre
    d.mkdir(parents=True, exist_ok=True)
    return d


def caso_cifras(tmp: Path, drift: bool, fix: bool):
    tree = tmp / f"arbol-cifras-{drift}{fix}"
    tree.mkdir(exist_ok=True)
    for doc, texto in DOCS_CIFRAS.items():
        write(tree / doc, texto.replace("2114", "2113") if (drift and doc == "STATUS.md") else texto)
    args = ["--solo", "cifras", "--tree", str(tree)]
    if fix:
        args.append("--fix-cifras")
    return run(args)


def caso_artefacto(tmp: Path, nombre: str, informe: str | None, parche: str | None,
                   ref: str, extra_dir: Path | None = None, extra_args=()):
    d = base_entregas(tmp, nombre)
    if informe is not None:
        if informe.startswith("UTF16:"):
            (d / "INFORME.md").write_bytes(informe[6:].encode("utf-16"))
        else:
            write(d / "INFORME.md", informe)
    if parche is not None:
        write(d / "entrega.patch", parche)
    if extra_dir is not None:
        (extra_dir / "basura.bin").write_bytes(b"\x00\x01")
    args = ["--solo", "artefacto,s02", "--dir", str(d), "--ref", ref, "--no-fetch", *extra_args]
    if extra_dir is not None:
        args = ["--solo", "artefacto", "--dir", str(d), "--ref", ref, "--no-fetch", *extra_args]
    return run(args)


def main():
    if not SCRIPT.exists():
        print(f"FAIL: no existe {SCRIPT}")
        return 1
    ref = subprocess.run(["git", "rev-parse", "HEAD"], cwd=REPO_ROOT, capture_output=True,
                         text=True).stdout.strip()
    resultados = []

    def registra(nombre, esperado_rc, esperado_sub, rc, salida):
        ok = (rc == esperado_rc) and all(s.lower() in salida.lower() for s in esperado_sub)
        resultados.append((nombre, esperado_rc, rc, ok))
        print(f"{'PASS' if ok else 'FAIL'}  {nombre}: rc esperado {esperado_rc}, real {rc}"
              f"{'  motivo esperado: ' + str(esperado_sub) if not ok else ''}")
        if not ok:
            print("".join("    | " + ln + "\n" for ln in salida.splitlines()[-12:]))

    tmp = Path(tempfile.mkdtemp(prefix="tylluan-test-preentrega-"))
    try:
        # ── cifras ──
        rc, sal = caso_cifras(tmp, drift=False, fix=False)
        registra("cifras_consistentes", 0, ["coinciden: 2114"], rc, sal)
        rc, sal = caso_cifras(tmp, drift=True, fix=False)
        registra("cifras_drift", 1, ["NO coinciden", "STATUS.md", "2113"], rc, sal)
        rc, sal = caso_cifras(tmp, drift=True, fix=True)
        ok_fix = rc == 0 and "2114" in (tmp / "arbol-cifras-TrueTrue" / "STATUS.md").read_text(encoding="utf-8")
        registra("cifras_fix_reescribe", 0 if ok_fix else 2, ["LISTA"], rc, sal)
        if not ok_fix:
            print("    | el fichero STATUS.md del fixture no quedo alineado a 2114")

        # ── artefacto ──
        rc, sal = caso_artefacto(tmp, "fx-bueno", INFORME_BUENO, PATCH_NUEVO, ref)
        registra("artefacto_bueno", 0, ["LISTA PARA EL TL"], rc, sal)
        rc, sal = caso_artefacto(tmp, "fx-sin-impact", INFORME_SIN_IMPACT, PATCH_NUEVO, ref)
        registra("artefacto_sin_impact", 1, ["## Impact"], rc, sal)
        rc, sal = caso_artefacto(tmp, "fx-corto", "corto", PATCH_NUEVO, ref)
        registra("artefacto_corto", 1, ["demasiado corto"], rc, sal)
        rc, sal = caso_artefacto(tmp, "fx-utf16", "UTF16:" + INFORME_BUENO, PATCH_NUEVO, ref)
        registra("artefacto_utf16", 1, ["UTF-16"], rc, sal)
        rc, sal = caso_artefacto(tmp, "fx-crlf", INFORME_BUENO, PATCH_NUEVO.replace("\n", "\r\n"), ref)
        registra("artefacto_crlf", 1, ["CRLF"], rc, sal)
        rc, sal = caso_artefacto(tmp, "fx-sin-parche", INFORME_BUENO, None, ref)
        registra("artefacto_informe_sin_parche", 0, ["LISTA PARA EL TL"], rc, sal)

        # ── las tres faltas de S02 ──
        # (1) parche caducado: no aplica sobre la base actual (hermes r1840)
        rc, sal = caso_artefacto(tmp, "fx-caducado", INFORME_BUENO, PATCH_CADUCADO, ref)
        registra("s02_fix_parche_caducado", 1, ["no aplica sobre"], rc, sal)
        # (2) cfg(windows) sin evidencia de compilacion en Windows (T5626)
        rc, sal = caso_artefacto(tmp, "fx-s02-sin-ev", INFORME_BUENO, PATCH_RS_CFG_WINDOWS, ref)
        registra("s02_fix_sin_evidencia", 1, ["cfg(windows)", "evidencia"], rc, sal)
        # (2b) con evidencia: pasa (y el resto del artefacto tambien)
        rc, sal = caso_artefacto(tmp, "fx-s02-con-ev", INFORME_CON_EVIDENCIA_WINDOWS,
                                 PATCH_RS_CFG_WINDOWS, ref)
        registra("s02_fix_con_evidencia", 0, ["evidencia de compilacion presente"], rc, sal)
        # (3) REGLA 13: #[cfg] sobre la funcion de test (s02_regla13.py lo cazo 5 veces)
        arbol_fx = tmp / "arbol-regla13"
        write(arbol_fx / "crates" / "tylluan-kernel" / "tests" / "fx.rs",
              "#[cfg(windows)]\n#[test]\nfn fx_regla13() {\n    assert!(true);\n}\n")
        rc, sal = run(["--solo", "arbol", "--tree", str(arbol_fx)])
        registra("s02_fix_arbol_regla13", 1, ["REGLA 13"], rc, sal)

        # ── ubicacion y basura ──
        d_mala = tmp / "otras-cosas" / "fx-malubi"
        d_mala.mkdir(parents=True, exist_ok=True)
        write(d_mala / "INFORME.md", INFORME_BUENO)
        rc, sal = run(["--solo", "artefacto", "--dir", str(d_mala), "--ref", ref, "--no-fetch"])
        registra("artefacto_ubicacion", 1, ["ubicacion"], rc, sal)
        rc, sal = caso_artefacto(tmp, "fx-ajenos", INFORME_BUENO, PATCH_NUEVO, ref,
                                 extra_dir=base_entregas(tmp, "fx-ajenos"))
        registra("artefacto_ficheros_ajenos", 1, ["no declarados"], rc, sal)

        # ── humo: reglas locales sobre el arbol real (todos los gates estaticos) ──
        rc, sal = run(["--solo", "arbol"])
        registra("arbol_smoke_repo_real", 0, ["LISTA PARA EL TL"], rc, sal)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    fallos = [r for r in resultados if not r[3]]
    print()
    print(f"total: {len(resultados) - len(fallos)}/{len(resultados)} PASS")
    if fallos:
        print("FALLAN: " + ", ".join(r[0] for r in fallos))
        return 1
    print("SUITE OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
