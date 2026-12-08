# Qoder

Qoder gets the full MemVault lifecycle: session-start recall, opt-in
end-of-session extraction and compliance queueing, plus the MCP server, the
four skills and the four commands.

## Install

1. **Plugin** — install this repository as a Qoder plugin (or point Qoder at
   your clone). [`../../.qoder-plugin/plugin.json`](../../.qoder-plugin/plugin.json)
   declares the MCP server, `skills`, `commands` and the listing `interface`.
   Enable the `memvault` connector on the plugin detail page if Qoder leaves it
   off.
2. **Hooks** — `sh integrations/qoder/install.sh`. It copies the hook scripts
   to `~/.memvault/hooks/` and merges one idempotent hook group per event into
   `~/.qoder/settings.json`, after backing the file up and leaving every other
   hook alone. Re-running it replaces only its own groups (marked
   `_memvault: true`).

The copied scripts are a **snapshot**: after upgrading MemVault, re-run
`install.sh` so `~/.memvault/hooks/` matches the new release. Nothing refreshes
them automatically.

Then start a new Qoder session. Extraction and outcome inference stay off until
you opt in with `MEMVAULT_HOOK_EXTRACT=1` / `MEMVAULT_HOOK_OUTCOME=1`.

## Why the hooks are host-level

Qoder discovers plugin hooks from `<plugin-root>/hooks/hooks.json`, and this
repository's Qoder plugin root is the **repository root** — which is also Grok
Build's plugin root ([`.grok-plugin/marketplace.json`](../../.grok-plugin/marketplace.json)
points at `./`). A repo-root `hooks/hooks.json` would therefore activate
MemVault's Stop/SessionEnd hooks for Grok sessions as well, so the Qoder
lifecycle is registered in `~/.qoder/settings.json` instead — the same shape
Qoder's own third-party integrations use. `plugins/memvault/hooks/hooks.json`
stays the Claude Code / Codex file, untouched.

## Verified host contract

Observed on Qoder 0.6.2 and on the plugins in `~/.qoder/plugins/cache/`:

- **Plugin root** is the directory holding `.qoder-plugin/`. Manifest keys
  `skills`, `mcpServers` (path to a JSON file), `commands`
  (`{name: {source, description}}`) and `interface` are all in use by Qoder's
  own plugins.
- **Plugin hooks** are exec-style: `command` plus an `args` array, with
  `${QODER_PLUGIN_ROOT}` expanded. No Qoder plugin wraps a command in `sh`.
- **Host hooks** in `~/.qoder/settings.json` are shell strings with a
  `matcher`, `timeout` and an optional `async` flag. SessionStart is
  dispatched per source (`SessionStart:startup` in Qoder's hook telemetry), so
  the installer names `startup|resume|compact`; Stop and SessionEnd accept `*`.
- **Hook payload** (`SessionEnd`, captured): `session_id`, `transcript_path`,
  `cwd`, `hook_event_name`, `workspace_dirs`, `permission_mode`, `reason`. It
  carries no `model`, and `workspace_dirs` appears in no other supported host's
  payload — both facts drive agent-id detection in
  `plugins/memvault/hooks/lib.sh`.
- **Transcripts** live at `~/.qoder/projects/<slug>/<uuid>.jsonl` and are
  Claude-Code-shaped (`type: user|assistant` plus a `message` object), so the
  extractor reads them unchanged. Across 154 captured transcripts (159 KB of
  prose) there is no host envelope at line start, so no transcript stripping is
  needed for Qoder.

## Identity

`qoder`, detected from the hook payload only: a `/.qoder/projects/` transcript
path, or the `workspace_dirs` array. Detection deliberately ignores `QODER_*`
environment variables — QwenWork (千问办公) shares that prefix and demonstrably
exports `QODER_PROJECT_DIR` and friends into its own host hooks, so an
env-based signal would risk filing a QwenWork session as `qoder`. Override with
`MEMVAULT_AGENT_ID` if you need something else.

`agents.example.yaml` ships a `qoder` entry with the same inject rules as the
built-in fingerprint in `agent_adapt.rs`, so behaviour is unchanged but the
entry is now yours to customise.

## Not verified

- Qoder's plugin loader could not be inspected (the app bundle is not installed
  on the machine these facts were captured on), so `skills` / `commands` /
  `mcpServers` resolution is inferred from Qoder's own plugins rather than read
  from the loader.
- `MEMVAULT_AGENT_ID` in an MCP server environment binds credentials only; it
  does not change a tool call's default `agent_id`. The bundled skills pass
  `agent_id` explicitly.
- Qoder ships its own `qoder-memory` plugin. Running both means two memory
  systems inject into the same session; disable one of them.
