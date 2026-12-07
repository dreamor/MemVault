# QwenWork (千问办公)

QwenWork is a desktop agent host. It is **not** a Claude Code / Codex plugin
host: the shared `plugins/memvault/` bundle cannot be installed as-is, because
QwenWork's plugin loader only wires `PreToolUse` / `PostToolUse` hooks on the
opencode engine and only reads a plugin-root `.mcp.json` for MCP servers.

What does work, and is verified against QwenWork 2026-12:

| Capability | Path | Status |
|---|---|---|
| SessionStart recall | host hook in `~/.qwenworkcn/settings.json` | ✅ `hookSpecificOutput.additionalContext` reaches the model |
| Stop extraction / outcome | host hook | ✅ opt-in via `MEMVAULT_HOOK_EXTRACT=1` / `MEMVAULT_HOOK_OUTCOME=1` |
| SessionEnd compliance | host hook | ✅ fires when the engine runtime session is released (app quit), 60s budget |
| MCP tools | custom connector (paste) or plugin connector (UI toggle) | ✅ |
| Plugin-level hooks | `hooks/hooks.json` | ❌ ignored on the opencode engine |

## Install

```sh
sh integrations/qwenwork/install.sh            # from a clone
# or: sh integrations/qwenwork/install.sh /path/to/plugins/memvault/hooks
```

The script copies the hook scripts to `~/.memvault/hooks/`, merges one
idempotent hook group per event into `~/.qwenworkcn/settings.json` (backing the
file up first and leaving every other hook untouched), and prints the MCP
snippet to paste.

Then register the MCP server **by hand** — QwenWork refuses to let an agent add
a stdio MCP server:

```
连接器 → 自定义 MCP
```

```json
{
  "mcpServers": {
    "memvault": {
      "command": "memvault-mcp",
      "args": ["--transport", "stdio"],
      "env": { "MEMVAULT_AGENT_ID": "qwenwork" }
    }
  }
}
```

Start a new session afterwards: MCP tools and hooks are picked up per session.

### Plugin route (optional)

QwenWork also loads plugins from `~/.qwenworkcn/plugins-custom/<folder>/`. A
plugin there needs

- a manifest in `.qwenwork-plugin/plugin.json` or `.claude-plugin/plugin.json`,
- a plugin-root **`.mcp.json`** (QwenWork reads only that filename — the
  bundle's `mcp.json` is Codex's and is ignored),
- its connector switched on in **设置 → 专家套件 → 插件详情 → 连接器** (there is
  no agent-reachable API for that toggle).

`cwd` is forced to the plugin root, so a relative `command` works, and
`.mcp.json` `env` is passed through and overrides the shell environment. A
plugin MCP process gets **no** `CLAUDE_PLUGIN_ROOT` / `QODER_PLUGIN_ROOT`, so
those placeholders cannot be used. Connector ids must be unique across plugins:
two plugins declaring the same connector id make QwenWork disable one of them.

This is why the shared bundle ships no `.mcp.json`: Claude Code reads that
filename too, and a second registration of the same server would be a
regression for the hosts that already work.

## Agent identity

QwenWork sessions are filed under the `qwenwork` agent id. Detection order in
`plugins/memvault/hooks/lib.sh`:

1. `QODER_WORK_INTEGRATION_PRODUCT=qwenworkcn` (or any `QWENWORK_*` variable) in
   the hook process environment — QwenWork passes its product env into every
   host hook it spawns.
2. A `transcript_path` under `/.qwenworkcn/logs/hooks/` in the hook payload.

Both are checked **before** the Codex signals: a QwenWork payload carries
`model` + `permission_mode`, which is exactly the Codex fingerprint, so without
that precedence every QwenWork session would be misfiled as `codex`.

Add the `qwenwork` entry from `agents.example.yaml` to `~/.memvault/agents.yaml`
— an unregistered id falls back to `default`, whose `namespace_filter` is
global-only and silently drops project memory.

MCP tool calls are a separate matter: `MEMVAULT_AGENT_ID` in the MCP server
environment only binds credentials, it does not become the default `agent_id`
of a tool call (that default is `unknown`). Pass `agent_id: "qwenwork"`
explicitly on `session_start` / `search_memory` / `save_memory`.

## Transcript shape

QwenWork writes its own hook transcript at
`~/.qwenworkcn/logs/hooks/<hash>.jsonl` in Claude-Code shape: top-level
`type: "user" | "assistant"` rows with a `message` payload, prose in a plain
string `content`. `parse_turns` reads it as-is.

QwenWork injects host envelopes into user rows, which the parser strips:

| Envelope | Why it must go |
|---|---|
| `<context_checkpoint>` | a replay of the previous session's conversation — unstripped it feeds the extractor its own prior transcript as if a human had typed it |
| `<workspace_context>` | workspace/output-folder instructions |
| `<system_reminder>` / `<system-reminder>` | host reminders |
| `<user-selected-text>` | quoted selection, not a new request |

Measured on a real session these envelopes were ~77% of user prose bytes, which
also pushes the transcript past `DEFAULT_MAX_BYTES` and costs the real
conversation its tail budget.

## Known host quirks

- `session_id` is stable across app restarts, so one chat produces several
  SessionStart/SessionEnd pairs with the same id and an append-only transcript.
- SessionEnd payloads carry `reason` (`clear` / `logout` /
  `prompt_input_exit` / `other`); it fires when the engine runtime session is
  released, which on a desktop session means app quit rather than switching
  chats.
- Host hooks accept only `type` / `command` / `timeout` / `async` / `shell`
  plus `_`-prefixed keys — no `statusMessage`.
- A hook's non-JSON stdout becomes `additionalContext` on every event except
  SessionEnd, where it is discarded. MemVault's Stop hooks print nothing, so
  nothing is injected by accident.
