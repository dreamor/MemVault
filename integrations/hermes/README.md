# MemVault for Hermes Agent

Native Hermes Python plugin: pre-LLM recall injection + opt-in turn-end
extraction, over the local MemVault REST backend. Standard library only — no
`memvault` CLI and no MCP process required inside Hermes.

| Capability | Status |
|---|---|
| Session recall | ✅ `pre_llm_call` hook, once per Hermes session, returns `{"context": ...}` |
| Turn-end extraction | ✅ `on_session_end` hook, opt-in with `MEMVAULT_HOOK_EXTRACT=1`; reads the turn from Hermes' canonical `state.db` and posts it to MemVault |
| MCP tools | Optional/independent: point Hermes at `memvault-mcp --transport sse` if you also want the MCP tools |

## How it works

Hermes 0.20+ discovers user plugins at `$HERMES_HOME/plugins/<name>/` and
requires a `plugin.yaml` plus an `__init__.py` with `register(ctx)`. This
plugin registers the supported `pre_llm_call` and `on_session_end` hooks:

- **Recall**: on the first LLM call of a session, the plugin calls
  `POST /api/session?output=plain` and returns `{"context": "..."}`. Hermes
  injects that text into the current user message (not the system prompt), so
  the prompt cache prefix stays stable. A transient backend failure does not
  mark the session; the next turn retries.
- **Extraction**: when `MEMVAULT_HOOK_EXTRACT=1`, `on_session_end` reads only
  the new `user`/`assistant` rows for that session from
  `$HERMES_HOME/state.db` and posts them to `POST /api/extract` with
  `auto_save=true`. Cursors keep each row from being extracted twice, and
  failed extraction calls are retried on the next turn.

Everything degrades to a no-op if the backend is down; Hermes keeps working.

## Install

Hermes 0.20 supports a subdirectory in its plugin identifier, so install this
in-repo plugin directly from GitHub:

```bash
hermes plugins install dreamor/memvault/integrations/hermes --force --enable
hermes plugins list | grep memvault
hermes gateway restart   # only needed when Hermes runs as a gateway
```

The trailing `integrations/hermes` is Hermes' supported
`owner/repo/<subdirectory>` shorthand; Hermes clones the repository, keeps only
that plugin directory, and registers it as `memvault`. If you are offline, copy
`plugin.yaml`, `__init__.py`, and `README.md` into
`$HERMES_HOME/plugins/memvault/` and run `hermes plugins enable memvault`.

Because a subdirectory install is a snapshot rather than a Git checkout,
upgrade it by rerunning the same command with `--force --enable`; `hermes
plugins update memvault` has no `.git` directory to pull from.

Start the MemVault REST backend if it is not already running:

```bash
memvault-cli dashboard        # or: memvault-mcp --transport http --port 3777
```

The dashboard/REST backend is the only process this plugin needs. Do **not**
point it at `http://127.0.0.1:3777/mcp`: `--transport http` serves REST
(`/api/*`) and the dashboard, while `/mcp` exists only on
`memvault-mcp --transport sse`.

## Environment

Set these in the Hermes process environment or in `~/.hermes/.env`:

| Variable | Default | Purpose |
|---|---|---|
| `MEMVAULT_HTTP_URL` | `http://127.0.0.1:3777` | REST backend. If the auto-port moved it, read `memvault-cli server status` / `~/.memvault/mcp.port`. |
| `MEMVAULT_AGENT_ID` | `hermes` | Per-host identity for recall and extraction provenance. |
| `MEMVAULT_API_KEY` | unset | Optional `x-memvault-api-key` for agents with a registered key. |
| `MEMVAULT_HOOK_EXTRACT` | `0` | Set `1` to enable turn-end extraction. |
| `MEMVAULT_HOOK_EXTRACT_MAX_MESSAGES` | `80` | Max state.db rows per extraction call. |
| `MEMVAULT_TIMEOUT` | `5` | HTTP timeout in seconds. |
| `MEMVAULT_HERMES_HOME` | active Hermes home | Advanced/test override for locating `state.db`. |

## Verify

```bash
# Plugin is discovered and enabled
hermes plugins list | grep memvault

# Recall smoke test
memvault-cli save --content "Hermes smoke test" --type fact
# then start a new Hermes session; /api/session should return the memory

# Extraction smoke test (after a turn, with MEMVAULT_HOOK_EXTRACT=1)
memvault-cli review
```

For hook-level debugging, run Hermes with `HERMES_PLUGINS_DEBUG=1` and inspect
`~/.hermes/logs/agent.log`.

## Tests

```bash
python3 -B -m unittest discover -s integrations/hermes -p 'test_*.py' -v
```
