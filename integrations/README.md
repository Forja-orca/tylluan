# Client integrations

Every sample in this folder connects the same way: **Streamable HTTP** at
`http://127.0.0.1:47004/mcp` with an `Authorization: Bearer …` header.
Authentication is on by default (`dev_mode = false`), so a config without the
header gets `401`. The old SSE transport is not used here any more.

## Where the token comes from

The installer starts the kernel from `~/.tylluan`, so on first start the
kernel writes its bearer token to:

- Linux / WSL: `~/.tylluan/.tylluan-token`
- Windows: `%USERPROFILE%\.tylluan\.tylluan-token`

(If you start the kernel yourself from another directory, the token file is
`.tylluan-token` in that directory instead.)

The samples use the placeholder `${TYLLUAN_TOKEN}`. Either export that
variable with the contents of the token file before launching your client, or
replace the placeholder with the token itself. Never commit a real token.
Keep the token file private: whoever holds it can run tools on your machine.

## Before connecting

```bash
tylluan-cli install --profile portable   # writes the configuration (first time)
tylluan-cli start                        # if the installer did not leave it running
curl -s http://127.0.0.1:47004/health    # expect "status":"ok"
```

Use `127.0.0.1`, not `localhost`: on Windows `localhost` can resolve to IPv6
first and miss the kernel. Each client has its own config syntax for headers
and environment-variable expansion; if a sample does not load, check that
client's documentation for how it spells a Streamable HTTP server with a
custom header — the URL and the header above are the parts that must not
change.
