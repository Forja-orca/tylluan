"""U67g: nada de lo que imprimimos a un usuario nuevo debe mandarlo a /sse (dsh, 2026-12-03).

Medido en el ciclo del TL 06:13: en una build del banco, `POST /mcp?token=...` sin cabecera
autenticaba (HTTP 200) y el codigo de main da rol admin a esa credencia por query
(`crates/tylluan-kernel/src/transport/http/auth.rs:722-737`, `:741-744`, `:2072`). El transporte
cuyas instrucciones meten la credencial en la URL es SSE, asi que ni el banner de arranque,
ni el bloque de primer arranque del instalador-CLI, ni el monitor deben recomendarlo.

Sin importar pytest: cada `test_*` se recoge igual en CI y el fichero se puede correr suelto.
Los mensajes de fallo se escalan a ASCII (ver `test_mensajes_de_fallo_son_ascii_seguros`):
en Windows la consola es cp1252 y reimprimir una linea del banner con emojis revienta con
UnicodeEncodeError antes de escribir el FAIL. Revison cruzada de dsh2 (turno 5884) lo pillo;
el bug era de este test, no del codigo probado.
"""
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent

CLI = ROOT / 'crates/tylluan-cli/src/main.rs'
KERNEL_MAIN = ROOT / 'crates/tylluan-kernel/src/main.rs'
MONITOR = ROOT / 'crates/tylluan-kernel/src/transport/http/api_v1/api_monitor.rs'


def _text(p):
    return p.read_text(encoding='utf-8')


def _safe(text):
    """ASCII seguro: un mensaje de fallo no puede depender de la codificacion de la consola."""
    return text.encode("ascii", "backslashreplace").decode("ascii")


def test_cli_ready_banner_recommends_mcp_not_sse():
    src = _text(CLI)
    # U65 renombro la variable del puerto ({port} -> {effective_port}); el
    # criterio es la ruta, no el nombre de la variable.
    banner = r'Connect your MCP client to http://127\.0\.0\.1:\{\w*port\}/'
    assert not re.search(banner + 'sse', src)
    assert re.search(banner + 'mcp', src)


def test_cli_first_run_block_uses_streamable_http_with_the_header():
    src = _text(CLI)
    start = src.index('println!("   Connect your MCP client:");')
    block = src[start : src.index('println!("     curl', start)]
    assert '/sse' not in block, _safe(block)
    assert '--transport http' in block, _safe(block)
    assert 'http://127.0.0.1:{inst_port}/mcp' in block, _safe(block)
    assert 'Authorization: Bearer' in block, _safe(block)


def test_cli_claude_desktop_line_points_at_the_connectors_ui():
    """U67g-d: la entrada de Claude Desktop no debe poder leerse como pegalo en el JSON.

    Fuente primaria citada por deep (T5915): claude_desktop_config.json esta documentado
    solo para servidores locales stdio; lo remoto va por Settings > Connectors > Custom
    Connector y {type:http,url,headers} esta documentado para Claude Code, no para Desktop.
    Se comprueba la ENTRADA completa (linea de Desktop mas sus continuaciones), no una sola
    linea, para no atar el test al formato del println.
    """
    src = _text(CLI)
    start = src.index('println!("   Connect your MCP client:");')
    lineas = src[start : src.index('println!("     curl', start)].splitlines()
    inicio = [i for i, linea in enumerate(lineas) if 'Claude Desktop' in linea]
    assert len(inicio) == 1, _safe(str(len(inicio)) + ' lineas de Claude Desktop')
    entrada = [lineas[inicio[0]]]
    for linea in lineas[inicio[0] + 1:]:
        if 'Claude Code' in linea or 'curl' in linea:
            break
        entrada.append(linea)
    texto = ' '.join(entrada)
    assert 'Connectors' in texto and 'Custom Connector' in texto, _safe(texto)
    assert 'http://127.0.0.1:{inst_port}/mcp' in texto, _safe(texto)
    assert 'type:http' in texto or 'type: http' in texto, _safe(texto)
    assert 'claude_desktop_config.json' in texto, _safe(texto)
    assert '/sse' not in texto, _safe(texto)


def test_kernel_boot_banner_lists_mcp_not_sse():
    lines = [linea for linea in _text(KERNEL_MAIN).splitlines() if 'Standard Endpoints:' in linea]
    assert len(lines) == 1, _safe('\n'.join(lines))
    assert '/mcp' in lines[0], _safe(lines[0])
    assert '/sse' not in lines[0], _safe(lines[0])


def test_monitor_mcp_transports_has_no_sse_key():
    src = _text(MONITOR)
    start = src.index('"mcp_transports": {')
    block = src[start : src.index('}', start)]
    assert '"sse"' not in block, _safe(block)
    assert '"http_streamable"' in block, _safe(block)


def test_no_printed_line_in_these_three_files_recommends_sse():
    bad = []
    for p in (CLI, KERNEL_MAIN, MONITOR):
        for i, line in enumerate(_text(p).splitlines(), 1):
            if re.search(r'(println!|info!|warn!|Write-Host)', line) and '/sse' in line:
                bad.append(f'{p.relative_to(ROOT)}:{i}: {line.strip()}')
    assert not bad, _safe('consejo impreso que sigue apuntando a /sse:\n' + '\n'.join(bad))


def test_mensajes_de_fallo_son_ascii_seguros():
    global _safe_guardado
    _safe_guardado = _safe
    original = next(
        linea for linea in _text(KERNEL_MAIN).splitlines() if 'Standard Endpoints:' in linea
    )
    escalado = _safe(original)
    assert escalado.isascii(), escalado
    assert 'Standard Endpoints:' in escalado


if __name__ == '__main__':
    fails = 0
    for nombre, fn in sorted(globals().items()):
        if nombre.startswith('test_') and callable(fn):
            try:
                fn()
                print(f'PASS  {nombre}')
            except Exception as e:
                fails += 1
                detalle = f'FAIL  {nombre}: {type(e).__name__}: {str(e)[:500]}'
                print(detalle.encode('ascii', 'backslashreplace').decode('ascii'))
    print(f'--- 7 tests, {fails} fallos')
    raise SystemExit(1 if fails else 0)
