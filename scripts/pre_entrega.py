#!/usr/bin/env python3
"""pre_entrega.py — portero unico de pre-entrega para la flota (tarea U59).

Cualquier agente lo ejecuta, desde SU worktree, ANTES de entregar (parche +
informe) — una sola orden, sin cargo y sin tocar el kernel de produccion:

    python scripts/pre_entrega.py --dir <entregas/TAREA-agente>

Opciones:
    [--ref REF]        base contra la que se comprueba el parche (def: origin/main)
    [--tree DIR]       arbol para las reglas locales (def: el repo de este script)
    [--mutacion si|no] exige seccion «## Mutacion» en entregas de codigo (def: no)
    [--copia DIR]      copia de trabajo del agente (opcional: basura sin rastrear)
    [--fix-cifras]     reescribe las cifras divergentes al valor mayoria de los 6 docs
    [--solo LISTA]     subconjunto: arbol,cifras,artefacto,s02 (def: todas)
    [--no-fetch]       no hace fetch de origin antes de usar una ref remota

Que comprueba (reutiliza los gates que ya existen; no duplica el CI):

  arbol     reglas locales estaticas: REGLA 13 (check_cfg_test_gate.py),
            cita HEAD de STATUS.md (check_head_sync.sh), docs
            (check_docs_reality.sh, check_doc_links.py, check_bom.sh,
            check_mojibake.sh, check_read_routes.sh) y, solo-aviso,
            no-absolute-paths.sh y check_no_predation.sh. Quedan excluidos
            check_contracts.sh y check_live_kernel_drift.sh (sondean el kernel
            vivo — misma exclusion que scripts/pre_push.sh).
  cifras    consistencia de la cifra ACTUAL de tests en los 6 documentos
            (README.md, README.es.md, README.zh.md, AGENTS.md, CLAUDE.md y
            STATUS.md). La cifra-contra-la-realidad (cargo) sigue siendo
            trabajo de check_test_count.sh en pre-push/CI; esto es estatico y
            tarda segundos. Cubre lo que hasta ahora actualizaba el TL a mano.
  artefacto el directorio de entrega (entregas/<TAREA>-<agente>): INFORME/
            REVISION en UTF-8, >=400 caracteres, «## Impact» y «No verificado»,
            salidas literales, fallos pegados fuera de la mutacion, ficheros no
            declarados y cada .patch/.diff: UTF-16/CRLF/vacio + `git apply
            --check` sobre una copia limpia de --ref (worktree temporal, se
            limpia al terminar).
  s02       si el parche anyade codigo `#[cfg(windows)]`/`#[cfg(unix)]` en .rs,
            el informe debe traer evidencia de compilacion en esa plataforma
            (T5626: «lo cfg(windows) hay que compilarlo en Windows antes de
            entregarlo»). S02 entrego pruebas cfg(windows) que no compilaban en
            Windows y solo las cazó el TL (T5626/T5632); el «parche caducado»
            de S02 (hermes r1840: export distinto del arbol, apply rc=1) lo
            cubre la seccion artefacto.

Salida: 0 = «LISTA PARA EL TL»; 1 = «RECHAZADA» con motivos literales; 2 = uso.
Nunca escribe fuera de directorios temporales (salvo --fix-cifras, que es
explicito) y nunca toca el puerto 47004 ni el kernel de produccion.

Historia: U59 (T6407) amplía el diseño aprobado en T6111/T6114 (portero de
entregas reutilizando comprobar_entrega.py, que vivia fuera del repo) y el
gate pre-push de T6225 (scripts/pre_push.sh, ya en main). Este guion es la
pieza que faltaba: la que un agente ejecuta ANTES de entregar.
"""
from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

if hasattr(sys.stdout, "reconfigure"):  # consolas Windows: no morir con emojis/tildes
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")

if os.name == "nt":  # orden de José (4-dic, de comprobar_entrega.py): sin ventanas de consola visibles
    _CREATE_NO_WINDOW, _DETACHED = 0x08000000, 0x00000008
    _popen_init = subprocess.Popen.__init__

    def _popen_sin_ventana(self, *args, **kw):
        fl = kw.get("creationflags", 0) & ~_DETACHED
        kw["creationflags"] = fl | _CREATE_NO_WINDOW
        _popen_init(self, *args, **kw)

    subprocess.Popen.__init__ = _popen_sin_ventana

REPO_ROOT = Path(__file__).resolve().parent.parent

FALLOS = [r"\b([1-9]\d*) failed", r"test result: FAILED", r"\bFAILED\b", r"error\[E\d+\]",
          r"Tests\s+[1-9]\d* failed", r"\b[1-9]\d* fallos?\b", r"Traceback \(most recent call last\)"]
SUFIJOS_OK = (".md", ".patch", ".diff", ".log", ".txt", ".json", ".csv")
PERMITIDOS_SUELTOS = {"INFORME.md", "REVISION.md"}

# (documento, regex de la cifra ACTUAL). Gana el primer match por documento.
# Los patrones apuntan a la cifra vigente, no a las historicas (STATUS.md :113/:218).
CIFRAS = [
    ("README.md", r"(\d{4}) tests across"),
    ("README.es.md", r"\*\*Tests:\*\* (\d{4}) tests"),
    ("README.zh.md", r"(\d{4}) 个测试"),
    ("AGENTS.md", r"= (\d{4}) en verde"),
    ("CLAUDE.md", r"= (\d{4}) en verde"),
    ("STATUS.md", r"\*\*Tests:\*\* (\d{4}) \("),
]

# Plataforma exigida cuando el parche anyade codigo gateado por SO (seccion s02).
EVIDENCIA_SO = {
    "windows": re.compile(r"windows", re.I),
    "unix": re.compile(r"linux|wsl", re.I),
}
MARCADOR_SALIDA = re.compile(r"rc\s*=|passed|test result|cargo (test|build|check)|exit", re.I)

# Gates estaticos reutilizados tal cual (mismo listado que pre_push.sh --fast).
GATES_BASH = [
    ("read routes (REVIEW.md third)", "scripts/check_read_routes.sh"),
    ("STATUS.md HEAD citation", "scripts/check_head_sync.sh"),
    ("doc path/port/version reality", "scripts/check_docs_reality.sh"),
    ("build inputs (include_str!/Dockerfile)", "scripts/check_build_inputs.sh"),
    ("UTF-8 BOM", "scripts/check_bom.sh"),
    ("mojibake", "scripts/check_mojibake.sh"),
]
GATES_PY = [
    ("markdown relative links", "scripts/check_doc_links.py"),
    ("no OS-gated #[test] (REGLA 13)", "scripts/check_cfg_test_gate.py"),
    ("cross-platform dead_code heuristic", "scripts/check_cfg_deadcode.py"),
    ("installer order (venv before kernel)", "scripts/check_installer_order.py"),
    ("model catalog (no chat/HF URLs in Rust)", "scripts/check_model_catalog.py"),
]
GATES_AVISO = [  # report-only, como en verify.sh/pre_push.sh: informan, no bloquean
    ("absolute paths (report-only)", "scripts/no-absolute-paths.sh"),
    ("non-predation ADR-013 (report-only)", "scripts/check_no_predation.sh"),
]


def git(*a, cwd=None):
    return subprocess.run(["git", *a], cwd=cwd, capture_output=True, text=True,
                          encoding="utf-8", errors="replace", timeout=600)


def bash_exe():
    """El bash de Git for Windows, no el WSL.

    En Windows, `bash` pelado puede resolver a System32\\bash.exe (WSL), y el
    git de WSL no resuelve worktrees cuyo gitdir vive en una letra de unidad
    (E:/...), de modo que los gates fallaban con falsos «not a git repository»
    y «NOT TRACKED by git». El bash que viene con el git de Windows (../../bin/
    bash.exe desde --exec-path) si los resuelve. En Linux/macOS, exec-path
    apunta al mismo bash del sistema y el resultado es el de siempre.
    """
    r = subprocess.run(["git", "--exec-path"], capture_output=True, text=True)
    if r.returncode == 0 and r.stdout.strip():
        # Git for Windows: <root>/mingw64/libexec/git-core -> <root>/bin/bash.exe
        # (3 niveles). En Linux, /usr/lib/git-core -> /usr/bin/bash (tambien 3).
        for up in (("..", "..", ".."), ("..", "..")):
            cand = Path(os.path.normpath(os.path.join(r.stdout.strip(), *up, "bin", "bash.exe")))
            if cand.exists() and "system32" not in str(cand).lower():
                return str(cand)
    for c in ("C:/Program Files/Git/bin/bash.exe", "C:/Program Files (x86)/Git/bin/bash.exe"):
        if Path(c).exists():
            return c
    return shutil.which("bash") or "bash"


BASH = bash_exe()


class Gate:
    """Acumulador de ✅/❌: imprime y va guardando motivos para el resumen."""

    def __init__(self):
        self.motivos: list[str] = []

    def ok(self, msg):
        print(f"✅ {msg}")

    def fail(self, msg, detalle=""):
        print(f"❌ {msg}")
        if detalle:
            for ln in detalle.splitlines()[:4]:
                print(f"   | {ln}")
        self.motivos.append(msg)

    def aviso(self, msg):
        print(f"⚠️  {msg} (report-only, no bloquea)")


def run_gate(g: Gate, nombre: str, cmd: list[str], cwd: Path, extra: list[str] | None = None):
    """Corre un gate existente y reporta su primera linea si falla."""
    full = cmd + (extra or [])
    r = subprocess.run(full, cwd=cwd, capture_output=True, text=True,
                       encoding="utf-8", errors="replace", timeout=900)
    if r.returncode == 0:
        g.ok(nombre)
    else:
        g.fail(f"{nombre} — run: {' '.join(full)}", (r.stdout or "") + (r.stderr or ""))


# ───────────────────────────── Seccion: arbol ─────────────────────────────

def seccion_arbol(g: Gate, tree: Path):
    print("── reglas locales estaticas (arbol) ──")
    if tree != REPO_ROOT:
        # Los gates resuelven su repo desde su propia ubicacion; el unico que
        # acepta --root es check_cfg_test_gate.py. Con --tree ajeno solo se
        # corre ese, para no dar resultados enganosos sobre el resto.
        print(f"(--tree {tree} != repo del script: solo REGLA 13, unico gate con --root)")
        run_gate(g, "no OS-gated #[test] (REGLA 13)",
                 [sys.executable, "scripts/check_cfg_test_gate.py"], REPO_ROOT,
                 extra=["--root", str(tree)])
        return
    for nombre, script in GATES_BASH:
        run_gate(g, nombre, [BASH, script], REPO_ROOT)
    for nombre, script in GATES_PY:
        run_gate(g, nombre, [sys.executable, script], REPO_ROOT)
    for nombre, script in GATES_AVISO:
        r = subprocess.run(([BASH, script] if script.endswith(".sh") else [sys.executable, script]),
                           cwd=REPO_ROOT, capture_output=True, text=True,
                           encoding="utf-8", errors="replace", timeout=900)
        if r.returncode != 0:
            g.aviso(nombre)


# ───────────────────────────── Seccion: cifras ─────────────────────────────

def cifra_actual(texto: str, patron: str):
    """Devuelve (valor, n_linea) del primer match del patron de cifra actual."""
    m = re.search(patron, texto)
    if not m:
        return None, None
    return m.group(1), texto.count("\n", 0, m.start()) + 1


def seccion_cifras(g: Gate, tree: Path, fix: bool):
    print("── cifras de tests de los 6 documentos ──")
    encontrados: dict[str, tuple[str, int]] = {}
    for doc, patron in CIFRAS:
        p = tree / doc
        if not p.exists():
            g.fail(f"cifras: no existe {doc} en {tree}")
            continue
        texto = p.read_text(encoding="utf-8", errors="replace")
        val, linea = cifra_actual(texto, patron)
        if val is None:
            g.fail(f"cifras: no encuentro la cifra actual de tests en {doc} "
                   f"(patron {patron!r}) — ¿reformataron la línea?")
            continue
        encontrados[doc] = (val, linea)
        print(f"   {doc}:{linea} = {val}")
    if len(encontrados) != len(CIFRAS):
        return
    valores = {v for v, _ in encontrados.values()}
    if len(valores) == 1:
        g.ok(f"los 6 documentos coinciden: {valores.pop()}")
        return
    # Divergencia: la mayoria manda; --fix-cifras alinea los que faltan.
    desde: dict[str, int] = {}
    for doc, (v, _) in encontrados.items():
        desde[v] = desde.get(v, 0) + 1
    mayoria = max(desde.items(), key=lambda kv: kv[1])[0]
    divergentes = [f"{doc}:{ln}={v} (debería ser {mayoria})"
                   for doc, (v, ln) in encontrados.items() if v != mayoria]
    if not divergentes:
        return
    if fix and desde[mayoria] >= 2:
        for doc, patron in CIFRAS:
            if doc not in encontrados or encontrados[doc][0] == mayoria:
                continue
            p = tree / doc
            texto = p.read_text(encoding="utf-8", errors="replace")
            m = re.search(patron, texto)
            if m:
                nuevo = texto[:m.start(1)] + mayoria + texto[m.end(1):]
                p.write_bytes(nuevo.encode("utf-8"))
                print(f"   --fix-cifras: {doc} reescrito a {mayoria}")
        g.ok(f"cifras divergentes ({'; '.join(divergentes)}) alineadas a {mayoria} con --fix-cifras")
    else:
        g.fail("cifras: los 6 documentos NO coinciden — " + "; ".join(divergentes)
               + (" — sin mayoria clara, no se autoarregla" if desde[mayoria] < 2 else
                  " — usa --fix-cifras para alinearlos"))


# ─────────────────────────── Seccion: artefacto ───────────────────────────

def copia_limpia(ref: str, no_fetch: bool):
    """Worktree temporal en --ref, solo para `git apply --check`. Se limpia luego."""
    tmp = Path(tempfile.mkdtemp(prefix="tylluan-preentrega-"))
    r = git("worktree", "add", "--detach", str(tmp), ref)
    if r.returncode != 0:
        shutil.rmtree(tmp, ignore_errors=True)
        raise RuntimeError(f"worktree add {ref}: {r.stderr.strip()[:200]}")
    if not no_fetch and ref.startswith("origin/"):
        git("fetch", "-q", "origin", cwd=tmp)
    return tmp


def libera_copia(tmp: Path):
    git("worktree", "remove", "--force", str(tmp))
    if tmp.exists():
        shutil.rmtree(tmp, ignore_errors=True)
    git("worktree", "prune")


def parches_de(salida: Path):
    return [p for p in sorted(salida.iterdir())
            if p.suffix.lower() in (".patch", ".diff") and not p.name.upper().startswith("REVISION")]


def seccion_artefacto(g: Gate, salida: Path, ref: str, mutacion: str,
                      copia: Path | None, no_fetch: bool):
    print(f"── artefacto de entrega ({salida}) ──")
    informe = next((p for p in [salida / "INFORME.md", salida / "REVISION.md", salida / "DISENO.md"]
                    + sorted(salida.glob("INFORME_*.md")) + sorted(salida.glob("REVISION_*.md"))
                    if p.exists()), salida / "INFORME.md")
    if not informe.exists():
        g.fail(f"falta {informe.name} en {salida}")
        return None
    raw = informe.read_bytes()
    if b"\x00" in raw or raw[:2] in (b"\xff\xfe", b"\xfe\xff"):
        g.fail(f"{informe.name} está en UTF-16: escríbelo en UTF-8")
        return None
    texto = raw.decode("utf-8", errors="replace")
    if len(texto) < 400:
        g.fail(f"{informe.name} demasiado corto ({len(texto)} car.): faltan las salidas literales")
    for s in ("## Impact", "No verificado"):
        if s.lower() not in texto.lower():
            g.fail(f"falta la sección «{s}» en {informe.name}")
    if texto.count("```") < 2 and sum(
            1 for ln in texto.splitlines()
            if ln.strip().startswith(("-", "o ", "rc", "exit", "LISTA", "RECHAZADA", "OK", "fail", "passed"))) < 5:
        g.fail("no hay salidas literales (ni bloque ``` con salida, ni >=5 lineas de salida)")
    tipo = "obrero" if parches_de(salida) else "informe"
    if mutacion == "si" and tipo == "obrero" and "## mutaci" not in texto.lower():
        g.fail("falta la sección «## Mutación» (con su salida: el test debe FALLAR con la mutación)")
    cuerpo = re.split(r"(?im)^## mutaci", texto)[0]
    for pat in FALLOS:
        m = re.search(pat, cuerpo)
        if m:
            g.fail(f"el informe muestra un fallo («{m.group(0)}») fuera de la mutación: no está terminado")
            break
    if salida.parent.name != "entregas" or not re.fullmatch(r"[A-Za-z0-9._-]+-[A-Za-z][A-Za-z0-9]*", salida.name):
        g.fail(f"ubicacion: {salida} no cumple entregas/<TAREA>-<agente>/")
    ajenos = [p.name for p in salida.iterdir() if p.is_file() and p.suffix.lower() not in SUFIJOS_OK]
    if ajenos:
        g.fail("ficheros no declarados en la entrega: " + ", ".join(sorted(ajenos)[:10]))

    parches = parches_de(salida)
    if tipo == "obrero":
        if not parches:
            g.fail("no hay ningún .patch/.diff en la carpeta de entrega")
        tmp = copia_limpia(ref, no_fetch)
        try:
            for p in parches:
                b = p.read_bytes()
                if b"\x00" in b or b[:2] in (b"\xff\xfe", b"\xfe\xff"):
                    g.fail(f"{p.name} está en UTF-16: genéralo desde bash (git diff --output=...)")
                    continue
                if b"\r\n" in b:
                    g.fail(f"{p.name} contiene CRLF: genera el parche desde bash")
                if len(b) < 50:
                    g.fail(f"{p.name} está vacío")
                    continue
                r = git("apply", "--check", str(p), cwd=tmp)
                if r.returncode != 0:
                    g.fail(f"{p.name} no aplica sobre {ref}: {r.stderr.strip()[:300]}")
                else:
                    g.ok(f"{p.name} aplica sobre {ref}")
        finally:
            libera_copia(tmp)
    if copia is not None and copia.exists():
        sueltos = [ln[3:] for ln in git("status", "--short", "--untracked-files=all", cwd=copia).stdout.splitlines()
                   if ln.startswith("??")]
        en_parche = " ".join(p.read_text(encoding="utf-8", errors="replace")
                             for p in parches if b"\x00" not in p.read_bytes())
        basura = [f for f in sueltos if Path(f).name not in PERMITIDOS_SUELTOS and f"b/{f}" not in en_parche]
        if basura:
            g.fail("basura sin limpiar en tu copia (no rastreada y fuera del parche): " + ", ".join(basura[:10]))
    return texto


# ─────────────────────────────── Seccion: s02 ───────────────────────────────

def sos_en_parches(parches) -> set[str]:
    """SO gateado que el parche ANYADE en ficheros .rs (lineas ^+ de hunks .rs)."""
    sos: set[str] = set()
    for p in parches:
        try:
            texto = p.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        en_rs = False
        for ln in texto.splitlines():
            if ln.startswith("diff --git "):
                en_rs = ln.rstrip().endswith(".rs")
            elif ln.startswith("+++ b/") and ln.endswith(".rs"):
                en_rs = True
            elif ln.startswith("--- "):
                en_rs = ln.endswith(".rs")
            elif ln.startswith("+") and not ln.startswith("+++"):
                m = re.search(r"#\[cfg\((windows|unix)\)\]", ln)
                if m and en_rs:
                    sos.add(m.group(1))
    return sos


def seccion_s02(g: Gate, salida: Path, texto_informe: str | None):
    print("── evidencia Windows/S02 (cfg gateado por SO) ──")
    parches = parches_de(salida)
    if not parches:
        g.ok("entrega sin parches: nada cfg(windows) que exigir")
        return
    sos = sos_en_parches(parches)
    if not sos:
        g.ok("el parche no anyade codigo #[cfg(windows)]/#[cfg(unix)]")
        return
    if texto_informe is None:
        g.fail("s02: no se pudo leer el informe para exigir evidencia de compilacion")
        return
    for so in sorted(sos):
        plat = EVIDENCIA_SO[so]
        if not plat.search(texto_informe) or not MARCADOR_SALIDA.search(texto_informe):
            g.fail(f"el parche anyade codigo #[cfg({so})] pero el informe no trae evidencia de "
                   f"compilacion en {plat.pattern} (T5626: compila el cfg({so}) en su plataforma "
                   f"antes de entregarlo; S02 entrego pruebas cfg(windows) que no compilaban)")
        else:
            g.ok(f"evidencia de compilacion presente para cfg({so})")


# ─────────────────────────────────── main ───────────────────────────────────

SECCIONES = ("arbol", "cifras", "artefacto", "s02")


def main(argv: list[str]) -> int:
    def val(flag, dflt):
        return argv[argv.index(flag) + 1] if flag in argv else dflt

    solo = tuple(s for s in val("--solo", ",".join(SECCIONES)).split(",") if s)
    desconocidas = [s for s in solo if s not in SECCIONES]
    if desconocidas:
        print(f"uso: secciones desconocidas {desconocidas} (validas: {','.join(SECCIONES)})")
        return 2
    flags = {a for a in argv if a.startswith("--")}
    conocidos = {"--dir", "--ref", "--tree", "--mutacion", "--copia", "--fix-cifras",
                 "--solo", "--no-fetch"}
    if flags - conocidos:
        print(f"uso: flags desconocidos {sorted(flags - conocidos)}")
        return 2
    tree = Path(val("--tree", str(REPO_ROOT)))
    d = val("--dir", "")
    necesita_dir = bool({"artefacto", "s02"} & set(solo))
    if necesita_dir and not d:
        print("uso: --dir <entregas/TAREA-agente> es obligatorio para artefacto/s02")
        return 2
    salida = Path(d) if d else None

    g = Gate()
    print(f"── U59 pre-entrega gate (secciones={','.join(solo)}) ──")
    if "arbol" in solo:
        seccion_arbol(g, tree)
    if "cifras" in solo:
        seccion_cifras(g, tree, "--fix-cifras" in argv)
    texto_informe = None
    if salida is not None and ("artefacto" in solo or "s02" in solo):
        texto_informe = seccion_artefacto(
            g, salida, val("--ref", "origin/main"), val("--mutacion", "no"),
            Path(val("--copia", "")) if "--copia" in argv else None,
            "--no-fetch" in argv)
        if "s02" in solo:
            seccion_s02(g, salida, texto_informe)
    print()
    if g.motivos:
        print("RECHAZADA:")
        for m in g.motivos:
            print(f"- {m}")
        return 1
    print("LISTA PARA EL TL")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
