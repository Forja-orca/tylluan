"""Shared kernel auth resolution for guilds.

Single guild-side resolution path for the Bearer sent to the kernel.

History: before 2026-10-04 the kernel did not inject any credential at spawn, so
with dev_mode=false every guild call to /api/v1/* returned 401 (silently, in
most callers). The kernel then injected the MASTER token as TYLLUAN_TOKEN.

D-34 (2026-10-23) replaced that injection: a kernel-spawned guild now receives
TYLLUAN_GUILD_TOKEN, an ephemeral per-process credential with agent-class
authority only (no admin/maintenance/config/dispatch/approvals), and the kernel
no longer puts the master token in the child environment.

Resolution order (DEVMODE-GUIONES: env-only, never a file):

1. TYLLUAN_GUILD_TOKEN -- kernel-spawned guild. Used, and NO fallback happens:
   falling back to the master token or to `.tylluan-token` would defeat the
   whole split.
2. TYLLUAN_TOKEN -- operator or agent running by hand with its own key.
3. None -> send no auth header (a dev_mode=true kernel ignores auth anyway).

The legacy `.tylluan-token` file at the workspace root is no longer read: with
per-agent keys (dev_mode=false) the key must come from the environment.

Never log or print the resolved token. The token file is gitignored and is in
guilds/core/_security.py SKIP_FILES so guild file operations never touch it.
"""

import os
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parent.parent.parent
# Legacy location; resolve_kernel_token no longer reads it (env-only). Kept so
# tests can point at it and prove the file is ignored.
_TOKEN_FILE = _REPO_ROOT / ".tylluan-token"
_GUILD_TOKEN_ENV = "TYLLUAN_GUILD_TOKEN"


def resolve_kernel_token():
    """Return the kernel bearer token or None.

    Priority: guild credential (no fallback), operator env token. Env-only:
    the legacy `.tylluan-token` file is no longer consulted.
    """
    guild_token = os.environ.get(_GUILD_TOKEN_ENV, "").strip()
    if guild_token:
        return guild_token
    token = os.environ.get("TYLLUAN_TOKEN", "").strip()
    if token:
        return token
    return None


def kernel_headers(extra=None):
    """Headers for kernel HTTP calls: Content-Type plus Authorization when a
    token is resolvable. `extra` (dict) is merged on top and wins."""
    headers = {"Content-Type": "application/json"}
    token = resolve_kernel_token()
    if token:
        headers["Authorization"] = "Bearer " + token
    if extra:
        headers.update(extra)
    return headers
