# MemVault is installed

The `memvault` plugin registers two Hermes hooks:

- `pre_llm_call` recalls relevant memories once per session.
- `on_session_end` can extract new turns into the review inbox.

Make sure the local MemVault REST backend is running:

```bash
memvault-cli dashboard
# or: memvault-mcp --transport http --port 3777
```

Recall is on by default. To enable turn-end extraction, add this to
`~/.hermes/.env` and restart Hermes:

```dotenv
MEMVAULT_HOOK_EXTRACT=1
```

The backend endpoint is `http://127.0.0.1:3777` by default; override it with
`MEMVAULT_HTTP_URL` if the auto-port moved it. Do not use
`http://127.0.0.1:3777/mcp` here — that path belongs to the SSE transport, not
the REST backend.

Verify with `hermes plugins list` and `hermes gateway restart` when running the
gateway. Full details: `integrations/hermes/README.md` in the repository.
