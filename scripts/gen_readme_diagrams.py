#!/usr/bin/env python3
"""Draws the two README diagrams (English and Spanish) as SVG.

A box with done=True is drawn in colour: it exists on `main`.
A box with done=False is drawn faded and dashed: it is the goal, not built yet.
When a piece is finished and verified, flip its flag and run this script again.

    python scripts/gen_readme_diagrams.py
"""
from pathlib import Path
from xml.sax.saxutils import escape

OUT = Path(__file__).resolve().parent.parent / "docs" / "assets"
W = 1000
COLOURS = {"client": "#4f6bed", "tool": "#0f8a7e", "memory": "#8250c4", "guard": "#c2571a", "net": "#2b7bb9"}

# (x, y, width, colour, done, (title_en, sub_en), (title_es, sub_es))
MAP = [
    (20, 70, 200, "client", True, ("Your AI clients", "MCP and REST"), ("Tus clientes de IA", "MCP y REST")),
    (20, 180, 200, "client", True, ("Web dashboard", "served by the kernel"), ("Panel web", "servido por el kernel")),
    (20, 400, 200, "net", False, ("A guest from another Tylluan", "talks in one channel only"), ("Un invitado de otro Tylluan", "solo habla en un canal")),
    (270, 70, 220, "guard", True, ("Access", "bearer token, roles, audit"), ("Acceso", "token, roles, auditoría")),
    (270, 180, 220, "guard", True, ("Agent enrollment", "tylluan-cli join, you approve"), ("Alta de agentes", "tylluan-cli join, tú apruebas")),
    (270, 290, 220, "guard", True, ("Defense shell", "watches calls, warns"), ("Shell de defensa", "vigila las llamadas y avisa")),
    (270, 400, 220, "net", False, ("Encrypted link (iroh)", "no server or open port"), ("Enlace cifrado (iroh)", "sin servidor ni puertos abiertos")),
    (540, 70, 210, "tool", True, ("tylluan_do", "plain language, routed to a guild"), ("tylluan_do", "lenguaje normal, elige gremio")),
    (540, 180, 210, "tool", False, ("Code mode", "one program over every tool"), ("Modo programa", "un programa sobre todas las herramientas")),
    (540, 290, 210, "tool", False, ("Disposable computer", "microVM: try without breaking"), ("Ordenador desechable", "microVM: probar sin romper")),
    (540, 400, 210, "net", False, ("Guest channel", "never stored in memory"), ("Canal de invitado", "nunca entra en la memoria")),
    (780, 70, 200, "tool", True, ("46 guilds", "Python tool programs"), ("46 gremios", "programas en Python")),
    (780, 290, 200, "memory", True, ("Memory", "SQLite on your disk"), ("Memoria", "SQLite en tu disco")),
    (780, 400, 200, "memory", True, ("Coloquio", "shared channels"), ("Coloquio", "canales compartidos")),
]
MEMORY = [
    (20, 70, 200, "tool", True, ("tylluan_remember", "store"), ("tylluan_remember", "guardar")),
    (270, 70, 220, "guard", True, ("Injection filter", "known patterns rejected"), ("Filtro de inyección", "rechaza patrones conocidos")),
    (540, 70, 210, "memory", True, ("SilvaDB", "text, graph, vectors"), ("SilvaDB", "texto, grafo, vectores")),
    (780, 70, 200, "memory", False, ("Nothing deletes itself", "archive; only you delete"), ("Nada se borra solo", "se archiva; borras tú")),
    (20, 230, 200, "tool", True, ("tylluan_recall", "ask"), ("tylluan_recall", "preguntar")),
    (270, 230, 220, "memory", True, ("Keyword search", "today: every word must match"), ("Búsqueda por palabras", "hoy: deben estar todas")),
    (270, 340, 220, "memory", False, ("Ranked any-word search", "BM25, no model needed"), ("Cualquier palabra, ordenado", "BM25, sin modelos")),
    (540, 230, 210, "memory", True, ("Vectors and graph", "optional, with a model"), ("Vectores y grafo", "opcional, con modelo")),
    (780, 230, 200, "guard", True, ("Coherence gate", "filters what comes back"), ("Puerta de coherencia", "filtra lo que vuelve")),
]
# (x1, y1, x2, y2, done)
MAP_ARROWS = [(220, 109, 268, 109, True), (220, 219, 268, 130, True), (490, 109, 538, 109, True), (750, 109, 778, 109, True),
              (645, 150, 645, 178, False), (490, 109, 538, 329, False), (750, 109, 778, 329, True), (750, 119, 778, 439, True),
              (220, 439, 268, 439, False), (490, 439, 538, 439, False), (750, 439, 778, 439, False)]
MEMORY_ARROWS = [(220, 109, 268, 109, True), (490, 109, 538, 109, True), (750, 109, 778, 109, False), (220, 269, 268, 269, True),
                 (490, 269, 538, 269, True), (750, 269, 778, 269, True), (645, 150, 645, 228, True)]
TEXT = {
    "en": {"map": "Tylluan: what exists on main (colour) and the goal (faded)", "mem": "Memory: what exists on main (colour) and the goal (faded)",
           "done": "exists today", "todo": "goal, not built yet", "heads": ["Who connects", "Way in", "Tools", "Underneath"]},
    "es": {"map": "Tylluan: lo que hay en main (color) y el objetivo (atenuado)", "mem": "Memoria: lo que hay en main (color) y el objetivo (atenuado)",
           "done": "existe hoy", "todo": "objetivo, sin construir", "heads": ["Quién conecta", "Entrada", "Herramientas", "Debajo"]},
}


def text(x, y, s, size, fill="#1f2328", weight="400", anchor="middle"):
    return f'<text x="{x}" y="{y}" font-size="{size}" fill="{fill}" font-weight="{weight}" text-anchor="{anchor}">{escape(s)}</text>'


def draw(boxes, arrows, title, lang, height, heads):
    t = TEXT[lang]
    out = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {height}" font-family="Segoe UI, Helvetica, Arial, sans-serif" role="img" aria-label="{escape(title)}">',
           f'<rect width="{W}" height="{height}" rx="12" fill="#ffffff"/>', text(20, 30, title, 17, weight="600", anchor="start")]
    if heads:
        out += [text(x, 56, h, 12, "#59636e", "600") for x, h in zip((120, 380, 645, 880), t["heads"])]
    out.append('<defs><marker id="a" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0 0L10 5L0 10z" fill="#6e7781"/></marker></defs>')
    for x1, y1, x2, y2, done in arrows:
        look = 'opacity="0.9"' if done else 'opacity="0.35" stroke-dasharray="5 4"'
        out.append(f'<line x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" stroke="#6e7781" stroke-width="1.8" marker-end="url(#a)" {look}/>')
    for x, y, w, colour, done, en, es in boxes:
        name, sub = en if lang == "en" else es
        c = COLOURS[colour]
        dash = "" if done else ' stroke-dasharray="6 4"'
        fade = "1" if done else "0.42"
        out.append(f'<g opacity="{fade}"><rect x="{x}" y="{y}" width="{w}" height="78" rx="10" fill="{c}" fill-opacity="{0.16 if done else 0.06}" stroke="{c}" stroke-width="2"{dash}/>'
                   + text(x + w / 2, y + 32, name, 14, weight="600") + text(x + w / 2, y + 55, sub, 11, "#424a53") + "</g>")
    ly = height - 22
    out.append(f'<rect x="20" y="{ly - 11}" width="22" height="13" rx="3" fill="#0f8a7e" fill-opacity="0.16" stroke="#0f8a7e" stroke-width="2"/>' + text(50, ly, t["done"], 12, anchor="start"))
    out.append(f'<g opacity="0.42"><rect x="220" y="{ly - 11}" width="22" height="13" rx="3" fill="#0f8a7e" fill-opacity="0.06" stroke="#0f8a7e" stroke-width="2" stroke-dasharray="6 4"/></g>' + text(250, ly, t["todo"], 12, anchor="start"))
    out.append("</svg>")
    return "\n".join(out) + "\n"


def main():
    for lang, suffix in (("en", ""), ("es", ".es")):
        (OUT / f"how-it-fits{suffix}.svg").write_text(draw(MAP, MAP_ARROWS, TEXT[lang]["map"], lang, 530, True), encoding="utf-8", newline="\n")
        (OUT / f"memory-flow{suffix}.svg").write_text(draw(MEMORY, MEMORY_ARROWS, TEXT[lang]["mem"], lang, 470, False), encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
