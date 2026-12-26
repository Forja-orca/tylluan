# Connect an agent to your local Tylluan

No token is copied by hand. The kernel keeps `dev_mode = false`.

1. The agent (or you, for it) asks to join:

   ```
   tylluan-cli join --name claude
   ```

   It prints a six-character code and waits.

2. You approve it in your own terminal, after checking the code:

   ```
   tylluan-cli agents approve <code>                # read only
   tylluan-cli agents approve <code> --role writer  # can also save memories
   ```

   You see the name and the role, and type the name to confirm.

3. `join` saves the agent token in `~/.tylluan/agents/<port>/<name>.token`
   (only your user can read it) and adds the `tylluan` server to Claude Code
   with a `headersHelper`, so the token is never written in Claude's settings.

If Claude Code already has a server called `tylluan`, remove it first with
`claude mcp remove tylluan -s user`, or use `--server-name`.

Only a kernel on this computer is accepted. `tylluan-cli agents pending` and
`tylluan-cli agents reject <code>` list and refuse requests.
