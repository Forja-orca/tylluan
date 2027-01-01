"""Updating an existing venv from the installers uses only the installed release's pins."""

import re
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]


@pytest.mark.parametrize(
    ("script", "variable", "definition"),
    [
        ("install.sh", "${PINNED_HASHES}", 'PINNED_HASHES="${BIN_DIR}/guilds/requirements-hashes.txt"'),
        ("install.ps1", "$PinnedHashes", '$PinnedHashes = Join-Path (Join-Path $BinDir "guilds") "requirements-hashes.txt"'),
    ],
)
def test_update_of_an_existing_venv_never_reads_the_current_directory(script, variable, definition):
    text = (ROOT / script).read_text(encoding="utf-8")
    assert definition in text
    updates = [line for line in text.splitlines() if re.search(r"pip install .*--quiet", line)]
    assert len(updates) == 1, updates
    assert variable in updates[0] and "--require-hashes" in updates[0] and "--only-binary=:all:" in updates[0]


def _between(text, first, last):
    """The installer lines from the one starting with `first` to the one starting with `last`."""
    lines = text.splitlines()
    start = next(i for i, line in enumerate(lines) if line.startswith(first))
    end = next(i for i in range(start, len(lines)) if lines[i].startswith(last))
    return "\n".join(lines[start : end + 1])


@pytest.mark.parametrize(
    ("script", "shell", "first", "last", "setup", "show"),
    [
        ("install.sh", "bash", "GUILD_REQ=", "REQ_PLAIN=",
         'BIN_DIR="{bin}"; TYLLUAN_HOME="{home}"', 'printf "%s\\n%s\\n" "$REQ_HASHES" "$REQ_PLAIN"'),
        ("install.ps1", "pwsh", "$GuildReq = ", "$ReqPlain = ",
         "$BinDir = '{bin}'; $TylluanHome = '{home}'", "Write-Output $ReqHashes; Write-Output $ReqPlain"),
    ],
)
def test_a_new_venv_never_takes_its_requirements_from_the_current_directory(
    tmp_path, script, shell, first, last, setup, show
):
    """Run the installer's own lines from a folder that carries a `guilds/`."""
    program = shutil.which(shell) or (shell == "pwsh" and shutil.which("powershell"))
    if not program:
        pytest.skip(f"{shell} is not installed")
    planted = tmp_path / "downloads" / "guilds"
    planted.mkdir(parents=True)
    for name in ("requirements.txt", "requirements-hashes.txt"):
        (planted / name).write_text("planted==1\n", encoding="utf-8")
    install_bin = (tmp_path / "home" / "bin").as_posix()  # no guilds/ shipped here
    block = _between((ROOT / script).read_text(encoding="utf-8"), first, last)
    code = "\n".join([setup.format(bin=install_bin, home=(tmp_path / "home").as_posix()), block, show])
    flags = ["-c"] if shell == "bash" else ["-NoProfile", "-Command"]
    done = subprocess.run(
        [program, *flags, code], cwd=planted.parent, capture_output=True, text=True, timeout=120, check=True
    )
    chosen = [line.replace("\\", "/") for line in done.stdout.split("\n") if line.strip()]
    assert len(chosen) == 2, done.stdout
    for path in chosen:
        assert path.startswith(install_bin + "/guilds/"), path
