"""Shared bearer-token resolution for operator scripts.

Resolution order (DEVMODE: env-only, never a file):

1. ``TYLLUAN_TOKEN`` environment variable.
2. None -> no ``Authorization`` header (a ``dev_mode = true`` kernel
   ignores auth; ``dev_mode = false`` returns 401 until the variable is set).

The legacy ``.tylluan-token`` file at the repository root is no longer
read. The token is never logged or persisted by this module.
"""

from __future__ import annotations

import os
from pathlib import Path
from typing import Optional

ENV_VAR = "TYLLUAN_TOKEN"
REPO_ROOT = Path(__file__).resolve().parent.parent
# Legacy location; resolve_token no longer reads it (env-only). Kept so tests
# and any external caller can still reference it.
TOKEN_FILE = REPO_ROOT / ".tylluan-token"


def resolve_token(
    env: Optional[dict] = None,
    token_file: Optional[Path] = None,
) -> Optional[str]:
    """Return the kernel bearer token, or ``None`` when there is none.

    Env-only: reads ``TYLLUAN_TOKEN`` from ``env`` (or the process
    environment). ``token_file`` is accepted for backwards compatibility
    with existing callers and tests, but the file is no longer read.
    """
    source_env = os.environ if env is None else env
    token = (source_env.get(ENV_VAR) or "").strip()
    return token or None


def kernel_headers(
    extra: Optional[dict] = None,
    env: Optional[dict] = None,
    token_file: Optional[Path] = None,
) -> dict:
    """HTTP headers for kernel calls: ``extra`` plus ``Authorization`` if a
    token is resolvable. Without a token the result is exactly ``extra`` (no
    auth header), preserving the current ``dev_mode = true`` behaviour."""
    headers = dict(extra or {})
    token = resolve_token(env=env, token_file=token_file)
    if token:
        headers["Authorization"] = "Bearer " + token
    return headers
