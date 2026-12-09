# MemVault for OpenCode

OpenCode 2.x loads a plugin **directory** whose default export calls
`setup(ctx)`; this integration targets that V2 API (the V1
`experimental.chat.system.transform` / `event` shape is no longer loaded).

| Capability | Status |
|---|---|
| MCP (23 tools + 2 resources) | ✅ |
| Session-start recall | ✅ hook-injected every session (`ctx.session.hook("context")`) |
| End-of-session extraction | ✅ on `session.idle`, drafts land in the review inbox (opt-in: `MEMVAULT_HOOK_EXTRACT=1`) |
| Slash commands | ✅ `/memvault-review`, `/memvault-save` |

## Setup

1. Install the binary (`scripts/install.sh`), then make sure `memvault-mcp`
   is on your `PATH` (or run `memvault-mcp --transport http` for REST).
2. Merge [opencode.json](opencode.json) into your project's `opencode.json`,
   replacing the `plugins` entry with an absolute path to the
   `plugins/memvault/` **directory** from this checkout. A single `.mjs`
   path is ignored by OpenCode 2.x.
3. Copy `command/*.md` into `.opencode/command/` for the slash commands.
4. Optional, project-level: `export MEMVAULT_HOOK_EXTRACT=1` before launching
   OpenCode to enable idle-time extraction. On `session.idle` the plugin asks
   the REST endpoint to `auto_save`; drafts enter MemVault's review inbox as
   unreviewed memories, so approval remains the trust boundary.

Tunables (all optional): `MEMVAULT_HTTP_URL` (default
`http://127.0.0.1:3777`), `MEMVAULT_AGENT_ID` (default `opencode`),
`MEMVAULT_HOOK_EXTRACT`.

Verification status: authored against the OpenCode 2.x plugin API
(`Plugin.define({ id, setup })`, `ctx.session.hook("context", …)`,
`ctx.event.subscribe()` with `session.idle`, `ctx.session.context()`).
See the [plugin docs](https://opencode.ai/docs/build/plugins.md) and the
[V1 migration guide](https://opencode.ai/docs/build/plugins/migrate-v1.md).
If you previously installed the V1 `.mjs`, remove the old `"plugin"` key —
OpenCode does not migrate it automatically. The plugin fails closed (no
injection, no extraction) rather than failing your session.
