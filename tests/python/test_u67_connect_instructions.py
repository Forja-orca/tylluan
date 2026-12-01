"""The connection instructions we hand to a new user must actually work (U67).

Measured 2026-12-01 on a clean v0.17.4 install with Claude Code 2.1.311: what the installer
printed (SSE, no token) failed to connect, SSE with a token timed out, and Streamable HTTP at
`/mcp` with the bearer header connected. These tests run the REAL printed block of each
installer and then run the printed command against a fake `claude` to see what it receives.
"""
import json
import pathlib
import re
import shutil
import subprocess

import pytest

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
BASH = shutil.which("bash")
PWSH = shutil.which("pwsh") or shutil.which("powershell")
FAKE_TOKEN = "fake-token-for-test"
PORT = "47123"
EXPECTED_ARGS = [
    "mcp",
    "add",
    "--transport",
    "http",
    "tylluan",
    f"http://127.0.0.1:{PORT}/mcp",
    "--header",
    f"Authorization: Bearer {FAKE_TOKEN}",
]


def _block(script: str, start: str, end: str) -> str:
    text = (ROOT / script).read_text(encoding="utf-8-sig").replace("\r\n", "\n")
    first = text.index(start)
    return text[first : text.index(end, first)]


def _token_dir(tmp_path: pathlib.Path) -> str:
    """A data dir with a space in its name, relative so any bash or PowerShell can read it."""
    data = tmp_path / "da ta"
    data.mkdir()
    (data / ".tylluan-token").write_text(FAKE_TOKEN, encoding="ascii")
    return "da ta"


def _claude_line(output: str) -> str:
    lines = [ln.strip() for ln in output.splitlines() if ln.strip().startswith("claude mcp add")]
    assert len(lines) == 1, output
    return lines[0]


def _sh(tmp_path: pathlib.Path, body: str) -> str:
    r = subprocess.run(
        [BASH, "-s"], input=body.encode(), cwd=tmp_path, capture_output=True, timeout=60
    )
    out = (r.stdout + r.stderr).decode("utf-8", "replace")
    assert r.returncode == 0, out
    return out


def _ps(tmp_path: pathlib.Path, body: str) -> str:
    script = tmp_path / "block.ps1"
    script.write_text(body, encoding="utf-8-sig")
    r = subprocess.run(
        [PWSH, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script)],
        cwd=tmp_path,
        capture_output=True,
        timeout=120,
    )
    out = (r.stdout + r.stderr).decode("utf-8", "replace")
    assert r.returncode == 0, out
    return out


def _sh_printed(tmp_path: pathlib.Path) -> str:
    block = _block("install.sh", 'say "Connect your MCP client:"', 'say "Getting started:"')
    stubs = "say() { printf '%s\\n' \"$*\"; }\ninfo() { say \"$@\"; }\nwarn() { say \"$@\"; }\n"
    head = f"set -euo pipefail\n{stubs}DATA_DIR='{_token_dir(tmp_path)}'\nPORT={PORT}\n"
    return _sh(tmp_path, head + block)


def _ps_printed(tmp_path: pathlib.Path) -> str:
    block = _block(
        "install.ps1", 'Write-Host "Connect your MCP client:"', 'Write-Host "For better retrieval'
    )
    return _ps(tmp_path, f"$DataDir = '{_token_dir(tmp_path)}'\n$Port = {PORT}\n{block}")


@pytest.mark.skipif(BASH is None, reason="bash not available")
def test_install_sh_prints_a_command_that_sends_the_token(tmp_path):
    printed = _sh_printed(tmp_path)
    assert "/sse" not in printed and '"sse"' not in printed, printed
    assert FAKE_TOKEN not in printed, "the token itself must never be printed"
    fake = "claude() { for a in \"$@\"; do printf '[%s]\\n' \"$a\"; done; }\n"
    got = _sh(tmp_path, fake + _claude_line(printed) + "\n")
    assert re.findall(r"^\[(.*)\]\r?$", got, re.MULTILINE) == EXPECTED_ARGS


@pytest.mark.skipif(PWSH is None, reason="PowerShell not available")
def test_install_ps1_prints_a_command_that_sends_the_token(tmp_path):
    printed = _ps_printed(tmp_path)
    assert "/sse" not in printed and '"sse"' not in printed, printed
    assert FAKE_TOKEN not in printed, "the token itself must never be printed"
    fake = 'function claude { foreach ($a in $args) { Write-Output "[$a]" } }\n'
    got = _ps(tmp_path, fake + _claude_line(printed) + "\n")
    assert re.findall(r"^\[(.*)\]\r?$", got, re.MULTILINE) == EXPECTED_ARGS


def test_claude_code_sample_config_uses_http_with_the_token_from_the_environment():
    cfg = json.loads((ROOT / "integrations" / "claude_code.json").read_text(encoding="utf-8"))
    server = cfg["mcpServers"]["tylluan"]
    assert server["type"] == "http"
    assert server["url"] == "http://127.0.0.1:47004/mcp"
    assert server["headers"] == {"Authorization": "Bearer ${TYLLUAN_TOKEN}"}


@pytest.mark.parametrize("doc", ["docs/getting-started/QUICKSTART.md", "README.zh.md"])
def test_getting_started_docs_do_not_send_new_users_to_sse(doc):
    text = (ROOT / doc).read_text(encoding="utf-8")
    assert '"type": "sse"' not in text
    assert "--transport sse" not in text
    assert "claude mcp add --transport http tylluan http://127.0.0.1:47004/mcp" in text
    assert "Authorization: Bearer" in text
