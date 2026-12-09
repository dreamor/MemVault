# MCP client snippets

Each `*.json` here is a minimal, strictly-JSON registration for `memvault-mcp`
(one per host — agents distinguish themselves via `MEMVAULT_AGENT_ID`, sharing
one memory store). Merge the object at the path below:

| Host | Snippet | Merge into | Rules file (optional) |
|---|---|---|---|
| Cursor | `cursor.json` | `.cursor/mcp.json` (project) or global MCP config | `.cursor/rules/memvault.mdc` ← `integrations/rules/cursor.mdc` |
| Cline / Roo Code | `cline.json` | VS Code extension global storage `cline_mcp_settings.json`; current Cline CLI builds use `~/.cline/data/settings/cline_mcp_settings.json` (confirm for your version — CLI paths have moved before) | `.clinerules/memvault.md` ← snippet |
| Continue | `continue.yaml` (config.yaml list) or `continue.json` (`.continue/mcpServers/`) | `~/.continue/config.yaml` as a **list** under `mcpServers:`, or drop `continue.json` into `.continue/mcpServers/` | — |
| Zed | `zed.json` | `settings.json` (`context_servers`) | reads `AGENTS.md` natively |
| JetBrains AI Assistant | `jetbrains.json` | Settings ▸ Tools ▸ AI Assistant ▸ MCP | Junie: `.junie/guidelines.md` ← snippet |
| VS Code (Copilot Chat) | `vscode.json` | workspace-root `.mcp.json` (or `$COPILOT_HOME/mcp-config.json`, default `~/.copilot/mcp-config.json`) | `.github/copilot-instructions.md` ← snippet |
| Claude Desktop | `claude-desktop.json` | `claude_desktop_config.json` (absolute path recommended) | — |
| QwenWork (千问办公) | `qwenwork.json` (plugin-less fallback) | 连接器 → 自定义 MCP (manual toggle) | native plugin + host hooks: [`integrations/qwenwork/`](../qwenwork/) |

Snippets are strict JSON (no comments) so CI lints them as-is; the target
paths live in this table. Each snippet registers the same stdio server with
a per-agent `MEMVAULT_AGENT_ID` so hosts share one store without
double-injecting.

**Continue note**: `~/.continue/config.yaml` uses a **list** under
`mcpServers:`, not a map — merge `continue.yaml` rather than re-keying
`continue.json`. `continue.json` is the Claude/Cursor-style JSON form and is
valid only when dropped into `.continue/mcpServers/` (plural).

**VS Code note**: `.vscode/mcp.json` is the deprecated Local-harness format.
New Copilot configurations use the portable `mcpServers` object in
workspace-root `.mcp.json` or the Copilot user `mcp-config.json`.

**Devin note**: Windsurf has been folded into Devin Desktop, so the former
Windsurf entry is intentionally gone — use the Devin configuration instead.
Devin CLI / Devin Local read `.devin/mcp_config.json` (or
`~/.config/devin/mcp_config.json`) and rules from `AGENTS.md`,
`.devin/rules/*.md`, or `.devin/global_rules.md`. Devin Cloud cannot reach
`127.0.0.1`; register a tunnel/LAN/public URL. `memvault-mcp --transport http`
serves the REST API and dashboard, not MCP — use `--transport sse` and the
`/mcp` endpoint for remote MCP.

Hosts with a stable non-interactive registration path are also available in
`memvault-cli agents install` (Cline/Roo Code and Zed merge their config,
Continue writes a project drop-in; JetBrains shows the exact manual snippet).
The picker additionally covers every native plugin/hook host documented in
[`docs/AGENT-INSTALL.md`](../../docs/AGENT-INSTALL.md).
