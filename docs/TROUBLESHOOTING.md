# Troubleshooting

This guide follows a **symptom → cause → fix** pattern, noting error codes,
versions and severity. If the steps below don't resolve the issue, attach the
output of `memvault-cli status` and `memvault-cli list --limit 10` to a GitHub
issue.

Related documents:

- Install & build: [INSTALL.md](INSTALL.md)
- Product & architecture: [DESIGN.md](DESIGN.md)

---

## 0. Quick index

| Symptom | Jump to |
|---------|---------|
| `failed to bind` / `Address already in use` | §1.1 port conflict |
| `OPENAI_API_KEY invalid` / embedding failure | §2 embedding config |
| First save after restart returns `embedded: false` | §2.6 warm-up race |
| MCP server unreachable, but the CLI works | §3 stdio protocol |
| `permission denied` on `data.db` | §4 file permissions |
| Schema errors after upgrading | §5 upgrades / migration |
| Hooks/MCP use the wrong or an older binary | §5.3 multiple installs |
| Hook ran, but no (project) memories were injected | §7.3 injection identity |
| Hook's REST fallback returns an empty body | §7.6 session endpoint method/auth |
| Dashboard connection failure / empty lists | §6 Web Dashboard |
| `agent_memory too large` console warning | §7 token budget |
| `memvault-cli sync` produced AGENTS.md but agents ignore it | §8 zero-intrusion sync |
| A rule vanished from AGENTS.md after upgrading | §8.3 sync exclusions |
| `status` reports missing embedding / link errors | §9 build/link dependencies |
| `cargo build` hangs at `Compiling ort-sys` | §9.4 ONNX Runtime download stall |
| `cannot approve or edit its own draft` | §12.1 producer ≠ approver |
| `MEMVAULT_REVIEW_HUMAN_ONLY=1` refusal on review | §12.2 human-only review mode |
| `this content was permanently forgotten` on save | §12.3 erasure receipts |
| stdio search misses other projects' memories | §12.4 default project scope |

---

## 1. Startup and binding

### 1.1 `failed to bind` (port in use)

**Symptom**

```
memvault-mcp[ERROR] failed to bind 127.0.0.1:3777
thread 'main' panicked at ... Os { code: 98, kind: AddrInUse }
```

**Cause**: the default port 3777 is occupied, or the previous process is in
`TIME_WAIT`.

**Locate**

```bash
# macOS / Linux
lsof -iTCP:3777 -sTCP:LISTEN
sudo lsof -nP -i:3777

# Windows
netstat -ano | findstr :3777
```

**Fix**

```bash
# A. Change the port (SSE / REST only support --port; there is no --bind flag)
memvault-mcp --transport sse --port 9876 --db ~/.memvault/data.db

# B. Kill the stale process
kill $(lsof -t -i:3777)        # macOS / Linux
taskkill /PID <pid> /F          # Windows (admin)

# C. Wait ~60s for TIME_WAIT to expire, then restart

# D. Reverse proxy (SSE / REST always listen on 127.0.0.1 and cannot rebind)
# For container/remote access, expose 127.0.0.1:3777 through a reverse proxy
# instead of trying to change the bind address
```

### 1.2 Windows: `link.exe not found`

**Symptom**: first `cargo build` fails with

```
error: linker `link.exe` not found
note: the msvc targets require a linker
```

**Fix**

1. Install [Visual Studio Build Tools 2022](https://visualstudio.microsoft.com/visual-studio-build-tools/) with **C++ build tools** + **Windows 10/11 SDK**
2. Open the "x64 Native Tools Command Prompt for VS 2022" and run `cargo build` inside it
3. Or switch to the GNU toolchain (no Visual Studio required):

```bash
rustup default stable-x86_64-pc-windows-gnu
pacman -S mingw-w64-x86_64-gcc          # MSYS2
cargo build --release
```

### 1.3 Linux: `libssl.so.1.1 not found`

**Symptom**: at runtime, `libssl.so.1.1: cannot open shared object file`.

**Fix**: builds from 0.4.0 onwards link TLS through **rustls** and do not load
the system OpenSSL, so on current prebuilt binaries this error can only belong
to *another* program on the machine — or a pre-0.4.0 MemVault binary. For a
current binary, reinstall/refresh it:

```bash
curl -fsSL https://raw.githubusercontent.com/dreamor/memvault/master/scripts/install.sh | bash
```

If you must keep a legacy release running, install the matching
`libssl1.1`/`libssl3` package for **that** binary's build, or rebuild that
release from source on the target machine.

### 1.4 macOS: `dyld: Library not loaded: @rpath/libssl.3.dylib`

**Symptom**: dyld error when running `memvault-mcp`.

**Fix**: same root cause as §1.3 — builds from 0.4.0 onwards (pure-rustls) do
not link `libssl.3.dylib`, so a current binary never produces this error. It
usually means the installed binary predates the 0.4.0 rustls migration:

- Current builds: reinstall (`brew install dreamor/tap/memvault` or the install
  script) and re-check `memvault-cli --version`.
- A locked-in legacy binary (pre-0.4.0 release): install
  `brew install openssl@3` and export
  `DYLD_FALLBACK_LIBRARY_PATH="$(brew --prefix openssl@3)/lib:$DYLD_FALLBACK_LIBRARY_PATH"`
  (persist in `~/.zshrc`; Apple Silicon `/opt/homebrew/opt/openssl@3/lib`,
  Intel `/usr/local/opt/openssl@3/lib`).

### 1.5 Docker: `permission denied writing data.db`

See §4 — ownership of `/home/memvault/.memvault`.

---

## 2. Embedding / OpenAI integration

### 2.1 `OPENAI_API_KEY invalid`

**Symptom**

```
[embedding] request failed: 401 Unauthorized
error: OPENAI_API_KEY invalid
```

**Checklist**

1. Is `echo $OPENAI_API_KEY` empty? Does it contain stray whitespace/newlines?
2. Has the key expired? Been revoked?
3. Is it a direct OpenAI key, or Azure/self-hosted? For the latter, see §2.3
4. Is the balance exhausted (OpenAI console `Usage`)?

**Fix**

```bash
# Verify quickly (current shell only)
export OPENAI_API_KEY="sk-proj-..."
memvault-cli search --query "Python" --top-k 5

# Persist: write to ~/.memvault/.env (not your shell rc — .env is read only by MemVault and keeps the global env clean)
echo 'MEMVAULT_EMBEDDING_API_KEY="sk-proj-..."' >> ~/.memvault/.env
```

If you use a local proxy (Zed/Cline etc. don't pass env through):

```jsonc
// ~/Library/Application Support/Claude/claude_desktop_config.json
{
  "mcpServers": {
    "memvault": {
      "command": "/path/to/memvault-mcp",
      "args": ["--db", "~/.memvault/data.db"],
      "env": { "OPENAI_API_KEY": "sk-proj-..." }
    }
  }
}
```

> **Did `OPENAI_API_KEY` end up in your process env without you configuring it?**
> When `MEMVAULT_EMBEDDING_PROVIDER` is unset, MemVault treats a present
> `OPENAI_API_KEY` as a guess and validates it with a test embedding call. If
> the call fails (401/unreachable), it automatically falls back to the built-in
> `native` model at startup instead of retrying a known-bad key on every
> search. To skip the validation and pin a provider explicitly, set
> `MEMVAULT_EMBEDDING_PROVIDER` (e.g. `native`) — explicit config is never
> overridden by validation.

### 2.2 `insufficient_quota`

**Symptom**: HTTP 429 + `You exceeded your current quota`.

**Fix**: OpenAI balance exhausted.

- Top up at <https://platform.openai.com/account/billing>
- Or switch to keyword-only mode: `MEMVAULT_EMBEDDING_PROVIDER=none memvault-cli search --query "<keywords>"`

### 2.3 Using any OpenAI-compatible provider (self-hosted / Azure / vLLM / gateways)

Embedding defaults to the built-in native model (zero external services). To
point at any remote API, use the OpenAI-compatible protocol
`POST {base}/embeddings`. Write these keys into `~/.memvault/.env` to persist:

```bash
MEMVAULT_EMBEDDING_PROVIDER=openai-compatible   # any identifier also works
MEMVAULT_EMBEDDING_API_BASE=https://your-host/v1 # OpenAI / Azure / vLLM / gateway-compatible endpoint
MEMVAULT_EMBEDDING_API_KEY=<key>                 # omit for unauthenticated services
MEMVAULT_EMBEDDING_MODEL=text-embedding-3-small  # or the provider's model name
MEMVAULT_EMBEDDING_DIM=1536                      # must match the provider's real output dimension
```

> For Azure, encode the deployment in the base (e.g.
> `https://<res>.openai.azure.com/openai/deployments/<dep>`). Provider decision
> chain: an explicit `MEMVAULT_EMBEDDING_PROVIDER` wins; if unset but an API key
> is configured (including the `OPENAI_API_KEY` fallback), MemVault guesses
> `openai` (a wrong guess is validated then downgraded to native, see §2.1);
> with neither set, the built-in `native` provider is used. `ollama` / `auto`
> point at a local Ollama instance (`auto` falls back to native when Ollama
> isn't running).

### 2.4 Embedding dimension mismatch with existing vectors

**Symptom**

```
[embedding] dimension mismatch: db=1536 model=1024
```

This happens when you first used `text-embedding-3-small` (1536-d) and then
switched to `bge-m3` (1024-d) without recomputing old rows. **Two ways out**:

```bash
# A. Switch back to the original model (simple; persist in ~/.memvault/.env)
MEMVAULT_EMBEDDING_MODEL=text-embedding-3-small
MEMVAULT_EMBEDDING_DIM=1536
```

B. Or accept the new model and let the background embedding backfill
   regenerate vectors: MemVault re-embeds rows that don't match the active
   model asynchronously (`spawn_embedding_backfill`), so semantic search
   quality ramps up again automatically. There is no separate "rebuild
   vectors" CLI subcommand to run.

---

### 2.5 Native model download failure

**Symptom**: at startup `WARN native embedding init failed — ... Failed to
retrieve onnx/model.onnx`, and semantic search degrades to keyword mode.
`memvault-cli status` distinguishes three states: `none configured` (nothing
set), `explicitly disabled` (`MEMVAULT_EMBEDDING_PROVIDER=off`), and `native
configured but unavailable` (configured, init failed). An init failure is
**not** an unrecoverable fallback — `save`/`status` retry building the
provider every run, and the model downloads on the first success.

**Cause**: `provider=native` downloads the model from HuggingFace on first use
(default `bge-small-zh-v1.5`, ~95MB); download fails when `huggingface.co` is
unreachable.

**Fix**

1. Point `HF_ENDPOINT` at a mirror (the hf-hub library reads it):
   ```bash
   export HF_ENDPOINT=https://hf-mirror.com   # one-off; persist in ~/.memvault/.env
   ```
2. Retry; the model lands in `~/.memvault/models/`.
3. Or set `HTTPS_PROXY` in a proxied environment and retry.
4. Make sure `~/.memvault/models` is writable.

> Native model selection: Chinese `bge-small-zh` (~95MB) by default;
> `MEMVAULT_EMBEDDING_MODEL=multilingual` selects `multilingual-e5-base`
> (~470MB, multilingual).

### 2.6 First save after startup lands without a vector

**Symptom**: saving a memory immediately after the MCP server (re)starts returns
`"embedded": false` (with `"vector_pending": true`), so that memory is
keyword-searchable but absent from semantic/hybrid results. The CLI and REST
paths against the same database embed normally.

**Cause**: the stdio handshake completes as soon as the transport is up, but
the `native` provider builds in the background (ONNX session + tokenizer load,
or a first-launch download). In 0.6.0 a save arriving in that window sampled
the provider once and persisted the memory with a `NULL` embedding, and the
boot-time backfill likewise gave up unless the provider was ready at that exact
instant — so the vector was never filled in. Fixed after 0.6.0 (see
`CHANGELOG` `[Unreleased]`): `save_memory` and `record_outcome` wait for
readiness (bounded, ~2s) and the boot backfill waits for the provider to land.
The same fix makes `memvault-proxy`'s `save_memory` embed and delta-write like
the MCP/REST paths instead of calling `store.save` directly.

**Fix**: upgrade; no data migration is needed. Vectorless rows (old or from a
genuinely cold first launch still downloading the model) are regenerated
automatically — keyword search works immediately and the background backfill
embeds them once the provider is ready. Check the provider state with
`memvault-cli status`, pre-warm the model to avoid the wait, or set
`MEMVAULT_EMBEDDING_PROVIDER=none` for deliberate keyword-only mode.

---

## 3. MCP integration / stdio protocol

### 3.1 Claude Desktop: the memvault server doesn't appear

**Checklist**

1. Config file path correct?
   - macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`
   - Windows: `%APPDATA%\Claude\claude_desktop_config.json`
   - Linux: `~/.config/Claude/claude_desktop_config.json`

2. Is `command` an absolute path? Claude Desktop does not expand `~` — use `/Users/...`
3. Is the file valid JSON (trailing commas, comments)? Check with `jq . ~/.config/Claude/claude_desktop_config.json`
4. Does the binary work when launched directly?

   ```bash
   echo '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' | \
     /path/to/memvault-mcp --db ~/.memvault/data.db
   ```

**Restart Claude Desktop** (fully quit, not just close the window), then check logs:

- macOS: `~/Library/Logs/Claude/mcp*.log`
- Windows: `%APPDATA%\Claude\logs\mcp*.log`

### 3.2 `Cannot find module @modelcontextprotocol/sdk`

Claude Code checklist:

```bash
claude mcp list         # registry state
claude mcp add memvault /absolute/path/memvault-mcp -- --db ~/.memvault/data.db
```

### 3.3 stdio MCP exits immediately

**Symptom**: starts and immediately gets `ECONNRESET` / exits.

**Cause**: MCP uses newline-delimited JSON-RPC over stdio. Running
`memvault-mcp` directly in a terminal exits at `EOF` (normal MCP server
behavior). Launch it from an MCP client (Claude Desktop, Claude Code, Cline).

For manual debugging, use the `echo '…' | memvault-mcp` pattern from §3.1.

### 3.4 Server starts slowly (>3s)

**Symptom**: high first-call latency.

**Cause**: SQLite builds the FTS5 index on first open; embedding model loads lazily.

```bash
# See what is slow
RUST_LOG=info memvault-mcp --db ~/.memvault/data.db 2>&1 | head -20
```

Optimizations:

- WAL journal mode is always on (hardcoded `PRAGMA journal_mode=WAL`) — nothing to configure
- Warm up: call `search_memory` once right after client startup
- Put local embedding models on an SSD

---

## 4. Database and file permissions

### 4.1 `permission denied` on `data.db`

**Symptom**

```
sqlx: PoolError: PoolTimedOut ... os error 13 (permission denied)
```

**Fix**

```bash
ls -la ~/.memvault/
# owner should be the current user
sudo chown -R $(id -u):$(id -g) ~/.memvault
chmod 600 ~/.memvault/data.db     # keep other users from reading
chmod 700 ~/.memvault             # the directory itself
```

### 4.2 Docker volume permission errors

```bash
# The container runs as uid 10001 (the memvault user); a different host UID causes owner drift
docker run --rm -v memvault-data:/home/memvault/.memvault \
  --user $(id -u):$(id -g) \
  memvault:local memvault-cli status
```

If root-owned data got written earlier:

```bash
docker run --rm -v memvault-data:/data alpine chown -R 10001:10001 /data
```

### 4.3 Data disk full

```bash
df -h ~/.memvault/
du -sh ~/.memvault/*.db ~/.memvault/models/
```

Clean up:

```bash
memvault-cli decay              # decay cycle — auto-archives stale low-priority memories
```

To shrink the DB file itself, stop the server and run `sqlite3
~/.memvault/data.db "VACUUM;"` (MemVault's own `backup` uses SQLite's
`VACUUM INTO`, which produces a compacted snapshot without touching the live
file).

---

## 5. Upgrades / migration

### 5.1 Schema errors after upgrading

**Symptom**: after swapping the binary, startup reports
`Sqlite error: no such column: priority` or similar.

**Fix**: MemVault applies schema migrations automatically when the database
opens — there is no separate `migrate` command. If a problem persists:

```bash
# Back up
memvault-cli export --format json --output ~/backup-$(date +%Y%m%d).json
# Upgrade the binary
cargo install --path crates/memvault-cli --locked --force
# Smoke test
memvault-cli search --query "smoke"
```

If an error remains, run the previous binary version against the old DB, export,
then import into a fresh DB.

### 5.2 Cross-machine migration

```bash
# Source
memvault-cli export --format json --output bundle.json
memvault-cli export --format markdown --output ./memories/

# Target (JSON file, or a Markdown directory / a single .md file); importing the same backup twice is idempotent — existing ids are skipped, not overwritten or errored
memvault-cli import --format json --input bundle.json
memvault-cli import --format markdown --input ./memories/
```

Vectors are not ported across machines (semantic search needs rebuilding) —
the background embedding backfill regenerates them, while keyword search works
immediately.

---

### 5.3 Multiple installs shadow each other

**Symptom**: `memvault-cli --version` prints a different version than you
installed, or than another shell reports; hooks and the MCP server appear to
run stale code. `command -v memvault-cli` points somewhere unexpected.

**Cause**: MemVault installs through several channels, each with its own
directory — Homebrew (`/opt/homebrew/bin` or `/usr/local/bin`), `cargo install`
(`~/.cargo/bin`), `scripts/install.sh` (`~/.memvault/bin`, often *not* on
`PATH`), and manual copies in `~/.local/bin`. Nothing reconciles them: the
first `memvault-cli` on `PATH` wins, and hooks resolve through the same `PATH`
(or fall back to `~/.memvault/bin/memvault-cli`). Two versions writing one
`~/.memvault/data.db` is the worst case — schema drift, not a crash.

**Locate**

```bash
command -v memvault-cli
for d in /opt/homebrew/bin /usr/local/bin "$HOME/.cargo/bin" "$HOME/.memvault/bin" "$HOME/.local/bin"; do
  [ -x "$d/memvault-cli" ] && printf '%s -> ' "$d/memvault-cli" && "$d/memvault-cli" --version
done
```

**Fix**: keep exactly one channel and remove the rest.

```bash
cargo uninstall memvault-cli memvault-mcp memvault-proxy   # cargo installs
rm -rf "$HOME/.memvault/bin"                               # install.sh prefix (binaries only)
rm -f "$HOME/.local/bin"/memvault-{cli,mcp,proxy}          # manual copies
brew upgrade dreamor/tap/memvault                          # keep the Homebrew copy current
```

> `~/.memvault/` also holds `data.db`, `agents.yaml` and `models/` — delete only
> the `bin/` subdirectory. After cleanup, `command -v memvault-cli` should
> resolve to the surviving install and `memvault-cli --version` should match it.

**Prevent it**: install through one channel and upgrade that one. A shadowed
older binary is also the classic cause of a hook that "ran" but injected
nothing — §7.3 shows how to confirm which binary and identity a hook used.

### 5.4 REST backend does not auto-start after an upgrade

**Symptom**: SessionStart still injects through the CLI, but the Dashboard /
REST backend on 3777 stays down. `~/.memvault/logs/mcp-*.log` contains
`unexpected argument '--transport'`, and the hook debug log shows
`ensure-server: launched '… server start'` without a healthy server
afterwards.

**Cause**: `MEMVAULT_BIN` points at the CLI (or a CLI wrapper such as
`~/.claude/hooks/memvault-cli-filtered.py`) because the hooks use it to find
`memvault`/`memvault-cli`. Older `server start` builds also treated the same
variable as the MCP binary, so the wrapper received `--transport http` and
exited. It only appears when a background server must actually be spawned —
after a reboot, or during an upgrade that replaces an older server — and the
hook's background launch hides the failure.

**Fix**: upgrade to a build where `server start` accepts `MEMVAULT_BIN` only
when the file name is exactly `memvault-mcp`, and `ensure-server.sh` strips it
from the child environment (`env -u MEMVAULT_BIN`). Immediate workaround:

```bash
env -u MEMVAULT_BIN memvault-cli server start --quiet
```

Keep `MEMVAULT_BIN` pointing at the CLI for the hooks. Do not repoint it at
`memvault-mcp`: that fixes startup but breaks session-start / extract /
outcome.

---

## 6. Web Dashboard

### 6.1 Page stuck at "Unreachable"

The settings page shows backend connection state. If it shows Unreachable /
list loading fails:

1. Confirm `memvault-mcp` was started with `--transport http` (not the default `stdio`).
2. Confirm the port: REST defaults to `3777`; the frontend dev server proxies `/api` to `127.0.0.1:3777` (see [INSTALL.md §3.2](INSTALL.md#32-development-mode)).
3. If the `--serve-web` directory doesn't exist, startup logs print
   `--serve-web: ... is not a directory; web dashboard not served` — point it at
   the `dashboard/dist/` produced by `npm run build`.

### 6.2 SPA route refresh 404

`memvault-mcp --serve-web` serves the frontend with `ServeDir` and falls back
to `index.html` for unknown paths. If refreshing `/memories/...` 404s, either
`--serve-web` isn't in effect (see 6.1) or a proxy is swallowing the paths.

### 6.3 `HMR` fails repeatedly / port occupied

The frontend dev server defaults to port `1420`. If busy:

```bash
# Find the occupier
ss -ltnp | grep 1420   # Linux
lsof -iTCP:1420 -sTCP:LISTEN
# Kill it and re-run npm run dev
```

---

## 7. Token budget and injection

### 7.1 `agent_memory too large`

**Symptom**: CLI or MCP logs warn `payload exceeds token_budget`.

**Fix**: budgets are configured per agent in `agents.yaml` (`inject_rules`):

```yaml
agents:
  - id: claude-code
    agent_type: coding-assistant
    inject_rules:
      token_budget: 1500     # default 1500
      max_memories: 8        # default 8
```

Committing more memories is usually the better fix than raising the budget;
trimmed REFERENCE memories are surfaced as pointers with a hint that
`search_memory` can fetch them.

### 7.2 Poor injection quality

MemVault ships seven recall optimizations (word-level tokenization /
multi-field search / synonym expansion / relevance scoring / soft intent
filtering / cross-namespace fallback / automatic embedding backfill). If a
target memory still can't be found, relax filters and widen the result set:

```bash
memvault-cli search --query "<keywords>" --top-k 20 --namespace default
```

---

### 7.3 Hook ran but nothing was injected

**Symptom**: the plugin is installed and the SessionStart hook fires, but the
agent starts with no recalled context — project-scoped memories especially.

**Cause**: identity. The hook injects as an agent id (`codex` under Codex,
`claude-code` otherwise, or `MEMVAULT_AGENT_ID`). That id must have a profile
in `~/.memvault/agents.yaml`; an unknown id falls back to `default`, whose
`namespace_filter` is `["global"]`, so `project:*` memories are dropped. A
missing CLI/backend is the other cause.

**Locate**

```bash
# what the hook warns about (one line per failure) — no debug flag needed
printf '%s' '{"session_id":"diag","cwd":"'"$PWD"'"}' | sh <plugin>/hooks/session-start.sh >/dev/null
# is there a profile for the id the host resolves to?
grep -n 'id: codex\|id: claude-code' ~/.memvault/agents.yaml
memvault-cli --version   # hook must be able to find a working binary
```

**Fix**

- Add the matching block from [`agents.example.yaml`](../agents.example.yaml)
  (e.g. `codex`) to `~/.memvault/agents.yaml`, and give it
  `namespace_filter: ["global", "project:*"]`.
- If the host is misdetected, pin it: `export MEMVAULT_AGENT_ID=codex`.
- Re-run with `MEMVAULT_HOOK_DEBUG=1` and read
  `${TMPDIR:-/tmp}/memvault-hook.log` for per-memory skip reasons.

---

### 7.4 Codex: plugin installed, hook never runs

**Symptom**: `memvault@memvault` is installed and enabled in Codex, the skills
and MCP tools work, but sessions never start with recalled memories — and no
stderr warning appears, because the hook script is never executed.

**Cause**: Codex treats a plugin-root `plugin.json` as authoritative and stops
enumerating `hooks/hooks.json` unless the manifest declares `hooks` explicitly.
This briefly made the portable Agent Plugins layout incompatible with plugin
hooks. Current bundles must set
`extensions.com.openai.hooks = "./hooks/hooks.json"` in the root manifest; an
older bundle that omitted it can look healthy for MCP/skills while
`SessionStart` never registers. The most common real-world cause remains the
one-time trust review: Codex runs plugin hooks only after they are approved, so
a freshly installed (or hook-modified) bundle sits listed-but-skipped.

**Check**

```bash
codex plugin list        # is memvault@memvault installed + enabled?
python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("extensions",{}).get("com.openai",{}).get("hooks") or "HOOKS NOT DECLARED")' \
  ~/.codex/plugins/cache/memvault/memvault/<version>/plugin.json
```

- Inspect the installed plugin cache: it must contain
  a root `plugin.json` that declares
  `extensions.com.openai.hooks = "./hooks/hooks.json"`, plus
  `hooks/hooks.json`. Keep `.claude-plugin/plugin.json` and
  `.codex-plugin/plugin.json` as compatibility fallbacks (see §"Hook loading"
  in [`integrations/codex/README.md`](../integrations/codex/README.md)).
- Open Codex's hooks view (`/hooks`). The MemVault `SessionStart` and
  `Stop` entries must be listed; approve them if they are shown as untrusted.
  `codex exec --dangerously-bypass-hook-trust` can still complete the
  noninteractive loader check by firing the plugin `SessionStart` hook;
  a desktop session still needs the one-time `/hooks` approval.

**Fix**

- From the release that added plugin self-healing, a Codex `SessionStart` with
  a newer `memvault-cli` queues `codex plugin marketplace upgrade memvault` in
  the background; the next Codex session loads the refreshed bundle. The manual
  fallback is `codex plugin marketplace upgrade memvault`, then reinstall if
  the cache is stale. Verify the refreshed bundle's root `plugin.json`
  declares the explicit hook path above.
- Approve the hooks in `/hooks`. Trust is pinned to the plugin bundle hash, so
  any later hook edit — and every MemVault version upgrade — asks again. If a
  session suddenly stops recalling or enqueuing after an upgrade, open
  `/hooks`: a "N hooks are new or changed" prompt means the hooks are being
  skipped until re-approved.

---

### 7.5 Codex: the plugin icon is missing and the website link is dead

**Symptom**: `memvault@memvault` shows a generic gray placeholder instead of
the MemVault icon in Codex's plugin browser, and the plugin detail page's
**website** link is greyed out or does nothing.

**Cause**: Codex reads the listing (icon, brand color, website) from the
`interface` block of the active plugin manifest and never from the marketplace
index entry. The portable manifest carries it at
`extensions.com.openai.interface`; older Codex releases read the
`.claude-plugin` / `.codex-plugin` compatibility manifests. A bundle missing
both falls back to the placeholder.

**Check**

```bash
python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d.get("extensions",{}).get("com.openai",{}).get("interface") or d.get("interface") or "MISSING")' \
  ~/.codex/plugins/cache/memvault/memvault/<version>/plugin.json
```

An `interface` object with `displayName`, `brandColor`, `composerIcon`,
`logo` and `websiteURL` is healthy; `MISSING` means the installed bundle
predates the fix.

**Fix**

- Upgrade the bundle to a release that includes the fix (0.6.5+):
  `codex plugin marketplace upgrade memvault`, then reinstall
  `memvault@memvault` if the cache is stale. Keep the listing copy in
  `extensions.com.openai.interface` and mirror it in the compatibility
  manifests; do not drop the explicit hook declaration while doing so (§7.4).

---

### 7.6 Hook REST fallback returns an empty body

**Symptom**: the SessionStart hook falls back to REST, but the process prints
no context and may log a bare `REST fallback failed (...)` warning. A manual
`curl` of the same URL is also empty.

**Cause**: older versions exposed only `POST /api/session`; a GET returned
`405 Method Not Allowed` with an empty body, which `curl -fsS` reports as a
failure. The current server serves a compatibility GET, but it requires an
`agent_id` query parameter (or `X-MemVault-Agent-Id`) and returns a structured
JSON 400 when it is missing. The second cause is authentication: once an agent
key is registered, the default `MEMVAULT_AUTH_SCOPE=all` requires that same
agent id and key, including on the read path.

**Check**

```bash
# Correct method + keyed identity (only add the key header when registered)
curl -i -X POST "http://127.0.0.1:3777/api/session?output=plain" \
  -H 'content-type: application/json' \
  -H 'X-MemVault-Agent-Id: codex' \
  -H 'X-MemVault-Api-Key: <your-key>' \
  -d '{"agent_id":"codex"}'
```

**Fix**

- Prefer `POST /api/session`; older fallbacks may use
  `GET /api/session?agent_id=<id>&output=plain` (identity required).
- Set `MEMVAULT_API_KEY` in the hook environment when the agent has a
  registered key; the bundled hooks forward it as `X-MemVault-Api-Key`.
- If read-only tools must stay keyless, explicitly opt in with
  `MEMVAULT_AUTH_SCOPE=writes`; do not omit the key while leaving the default
  `all` scope in place.
- If the key exists only to authorize `fact_write=resolve`, set
  `MEMVAULT_AUTH_SCOPE=producer`. Ordinary reads and writes then stay keyless;
  a presented key is still validated, and resolve without proof returns
  `review_required` instead of granting management.
- On MCP, authentication failures now use JSON-RPC server-error code `-32001`
  with `data.code = "authentication_error"`, `data.auth_scope`, and a
  `data.remediation` hint. `-32603` now means an actual internal fault.

---

## 8. `memvault-cli sync` zero-intrusion sync

**Symptom**: after `memvault-cli sync`, Claude Code / Cursor / Cline still don't
pick up the generated AGENTS.md / CLAUDE.md.

**Checklist**

1. Confirm the files landed in the project root:

   ```bash
   ls -la ./CLAUDE.md ./AGENTS.md ./.github/copilot-instructions.md
   git status   # note: CLAUDE.md / AGENTS.md must be committed for agents to read them
   ```

2. Default read paths per agent:

   | Agent | Expected file | Must be git-tracked? |
   |-------|---------------|----------------------|
   | Claude Code | `./CLAUDE.md` or `~/.claude/CLAUDE.md` | yes (project-level) |
   | Cursor | `./.cursorrules` or `./AGENTS.md` | depends on Cursor version |
   | Copilot | `./.github/copilot-instructions.md` | yes |
   | Codex CLI | `./AGENTS.md` | yes |

3. If it still doesn't take effect, **restart the client completely** (not just
   reload window) and reopen the session.

### 8.1 Generated directory ignored by .gitignore

If the project's `.gitignore` excludes `CLAUDE.md`, add an explicit
`!CLAUDE.md` negation rule.

### 8.2 Generated files didn't update after a change

`memvault-cli sync` regenerates the instruction files (`CLAUDE.md`,
`AGENTS.md`, `.github/copilot-instructions.md`, `.cursorrules`, `.clinerules`,
`MEMORY-INDEX.md`) from the database. `--watch` polls the **database** (every
~5 s) — not the generated files — and rewrites them on change, so hand-edits
to those files are overwritten on the next pass; edit the underlying memories
instead. There is no per-run filter: which files are generated is fixed by the
sync config, and a one-shot `sync` always regenerates the full set.

```bash
# One-shot regenerate into the current directory
memvault-cli sync

# Regenerate into a specific project directory
memvault-cli sync --dir /path/to/project

# Keep regenerating whenever the database changes (polls ~5 s)
memvault-cli sync --watch --dir /path/to/project
```

### 8.3 A rule disappeared from AGENTS.md after upgrading

**Symptom.** `memvault-cli sync` still runs and still writes files, but a rule
that used to appear in `AGENTS.md` / `CLAUDE.md` is gone — sometimes the file is
much shorter than before, or nearly empty.

**Cause.** Since 2026-11 `sync` applies the *same* exclusions as session
injection, because those generated files are read by Codex, Cursor, Aider, Cline
and Copilot at session start and are therefore an injection channel. Before this,
`sync` wrote everything `store.list()` returned, which is the inspection path and
filters nothing on purpose. Four classes of memory are now held back:

| Held back | Why | How to check |
|---|---|---|
| **Unreviewed** drafts | `MEMVAULT_INJECT_REQUIRE_REVIEW` (default **on**) keeps AI-extracted memories out of every session. Writing them into `AGENTS.md` bypassed that gate entirely — and with no prompt-level wrapper, so it was weaker than the path the gate was built to protect | `memvault-cli review` |
| **Superseded** facts | archived knowledge, i.e. the *previous* truth | `memvault-cli list` and look for the replacement |
| **Expired** memories | past their `expires_at` valid-time bound | `memvault-cli list`, then inspect the memory |
| **Pending edit proposals** | a change awaiting review, not current truth | `memvault-cli review` — proposals are labelled `[proposes edit to <id>]` |

The command already tells you. `sync` prints a `Held back N memory(ies) from the
generated files:` breakdown by reason, so this is usually answerable from the
output you already have rather than needing investigation.

**Fix, by cause:**

```bash
# Unreviewed draft you want published -> review it
memvault-cli review                  # list the queue
memvault-cli review --approve <id>   # approve one

# Superseded in error -> restore the checkpoint
memvault-cli checkpoints --memory-id <id>
memvault-cli restore --history-id <n>
```

For an **expired** memory that is still true, lift the bound. There is no CLI
verb for it; use the Dashboard (open the memory, clear the *Expires at* field) or
the REST endpoint directly, where explicit `null` clears it and an omitted key
leaves it alone:

```bash
# REST defaults to port 3777; --port / MEMVAULT_* override it (§1.1)
curl -X PUT "http://127.0.0.1:3777/api/memories/<id>" \
     -H 'content-type: application/json' -d '{"expires_at": null}'
```

Or set a new bound when saving (`memvault-cli save --expires-at <RFC3339>`, or
`--ttl 7d` relative to now) so the next temporary fact retires itself instead of
needing this.

**If you want the old behaviour** — everything written regardless of review state
— set `MEMVAULT_INJECT_REQUIRE_REVIEW=false`. Note that this restores it for
*session injection too*, not just `sync`: the two channels deliberately share one
trust rule so they cannot drift. The other three exclusions are unconditional,
because writing a replaced, lapsed or still-undecided rule into an instruction
file is not a trust question.

**Not the cause?** If the file is empty and `sync` reported `Synced 0 memories`,
check that memories exist at all (`memvault-cli status`, `memvault-cli list`) and
that `sync` is pointed at the same database the memories were written to
(`--db` / `MEMVAULT_DB`) — a second install writing to a different `data.db` is
§5.3.

---

## 9. Build/link dependencies

### 9.1 `pkg-config` can't find openssl

MemVault builds with pure rustls (0.4.0+), so **no** `libssl-dev` /
`openssl-dev` is required, and no MemVault build step calls `pkg-config` for
OpenSSL. If that error comes from a MemVault build, you are building a
pre-0.4.0 tag: switch to a current tag, or install the OpenSSL dev libs those
older releases linked:

```bash
# Debian / Ubuntu
sudo apt install pkg-config libssl-dev

# Fedora
sudo dnf install pkgconf-pkg-config openssl-devel
```

For `pkg-config` errors coming from unrelated tools on your machine, the same
commands apply; they are not a MemVault prerequisite.

### 9.2 `linker not found` / missing `cc`

```bash
# Debian / Ubuntu
sudo apt install build-essential

# Fedora
sudo dnf install gcc gcc-c++

# Alpine
sudo apk add build-base

# macOS
xcode-select --install
```

### 9.3 `failed to read rusqlite`

Make sure the `bundled` feature is not disabled. `Cargo.toml` should contain
`rusqlite = { version = "0.41", features = ["bundled"] }` (the workspace's
current pin); if you use a custom feature set, re-add `bundled`.

### 9.4 `cargo build` hangs at `Compiling ort-sys`

**Symptom**: the build sits for many minutes on `Compiling ort-sys` with no
output, and `ps` shows a sleeping `ort-sys-*/build-script-main`. Fetching the
same CDN URL with `curl` succeeds.

**Cause**: `ort-sys` downloads its prebuilt static `libonnxruntime` at build
time through ureq with a 30-minute global timeout and no retry. If that
connection stalls (transient CDN/TLS/proxy issue), the build blocks silently
until the timeout.

**Fix**: pre-seed the cache it checks first, using curl with retries:

```bash
scripts/fetch-ort-cache.sh
cargo build
```

The script resolves the pinned `ort-sys` version from `Cargo.lock`, verifies the
archive's SHA-256, and writes `libonnxruntime.a` under
`~/Library/Caches/ort.pyke.io/dfbin/<target>/<hash>` (macOS) or
`${XDG_CACHE_HOME:-~/.cache}/ort.pyke.io/dfbin/...` (Linux). Override the root
with `ORT_CACHE_DIR`. If it reports missing sources, run `cargo fetch` first.

Alternatives:

- Export `HTTPS_PROXY` (and `HTTP_PROXY` if your proxy requires it); ureq reads
  them via `Proxy::try_from_env()`, then rerun the build.
- If you already have ONNX Runtime, point the build at it with
  `ORT_LIB_PATH=/path/to/lib` (or `ORT_LIB_LOCATION`) and set
  `ORT_SKIP_DOWNLOAD=1` to skip the download.

### 9.5 `cargo test` fails dozens of tests with `Mutex poisoned`

> **Scope:** this section applies only to a build switched to the
> `ort-load-dynamic` fastembed feature. The default checked-in
> `ort-download-binaries-rustls-tls` build links the runtime statically and needs
> no `ORT_DYLIB_PATH`; if a default-build `cargo test` fails, start with §9.4 and
> the first failure instead of exporting this variable.

**Symptom**: on a build switched to the `ort-load-dynamic` fastembed feature
(the legacy-distro workaround in `CONTRIBUTING.md`), `cargo test` reports 60+
failures spread across unrelated modules. Almost every failure panics with
`Mutex poisoned` pointing into `ort`'s init lock (`mutex_std.rs`), and the test
binary sometimes aborts with SIGABRT. Scrolling to the *first* failure shows a
`dlopen`/`libonnxruntime` load error rather than a poisoned mutex.

**Cause**: `ort` initializes ONNX Runtime once per process behind a global
`std::sync::Mutex`. When the shared library cannot be found, the first
initializer panics *while holding that lock*, poisoning it; every later test in
the same binary that constructs an embedder panics on the poisoned lock,
whatever it was actually testing. One missing environment variable cascades
into what looks like mass breakage. The default `ort-download-binaries`
feature links the runtime statically and is unaffected — the product's
"degrade to keyword search" runtime fallback does not apply inside the test
suite.

**Fix**: point `ort` at the shared library before testing:

```bash
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so   # .dylib on macOS
cargo test
```

No local copy? Download the prebuilt runtime matching the pinned version (the
per-target URLs are in `ort-sys`'s `build/download/dist.tsv` under
`~/.cargo/registry/src`, the same source `scripts/fetch-ort-cache.sh` uses), or
install it with your package manager. Verify the fix worked by checking that
the first native-embedding test passes — if it does, the cascade is gone.

---

## 10. Collecting diagnostics

Before filing an issue, collect diagnostics (prefer the read-only
`memvault-cli doctor --json` sweep, then `status` for capability state):

```bash
memvault-cli doctor --json
memvault-cli status
memvault-cli list --limit 10
memvault-cli --version
rustc --version
cargo --version
uname -a
```

Attach:

- The output of the commands above
- OS/browser version
- The exact repro commands and logs (wrap in ```` ``` ````, **never** paste real API keys)
- Whether `memvault-cli search --query "smoke"` passes

Reference: real `memvault-cli status` output (capability names are
hardcoded Chinese by design, not a localization bug):

```
Embedding provider: configured and reachable
  [✓] 关键词检索 (List/Search) — 始终可用,基于 FTS5 + CJK 分词(三档降级:严格→放宽→同义词兜底),不依赖 embedding
  [✓] 规则实体抽取 (Extract) — 纯规则匹配,不依赖 LLM
  [✓] 衰减/归档 (Decay) — 纯时间衰减公式,不依赖 LLM/embedding
  [✓] 去重 - 关键词基线 (Jaccard) — 始终可用
  [✓] 去重 - 向量辅助 — 已启用
  [✓] MCP 混合/语义检索 (search_memory mode=hybrid/semantic) — 已启用,仅 memvault-mcp 提供(CLI search 不支持 mode 参数)
Schema: v23 (fingerprint 4296c3d5c517)
Config file: none loaded (environment + defaults only)
All settings: built-in defaults (.env.example documents every knob)
```

---

## 11. Known non-bug behavior

| Symptom | Explanation |
|---------|-------------|
| `memvault-cli` prints ANSI colors | disable with `NO_COLOR=1` |
| Brief `not a key …` warning at startup | SQLite startup warning, harmless |
| First embedding call is slow | model lazy-loads; the second call doesn't reload |
| MCP stdio server exits immediately | normal; launch it from a client |
| A `data.db-wal` file appears | SQLite WAL mode, normal while running |

---

## 12. Review, erasure, and search boundaries

### 12.1 `cannot approve or edit its own draft`

Under a keyed deployment (any agent has an `api_key` in `agents.yaml`), the
producer of a memory cannot approve or edit it through MCP — the producer's
own key is not a second actor. Have a different registered agent review the
draft, or decide as the human via the dashboard (`http://127.0.0.1:3777`) or
`memvault-cli review`. Rejecting your own draft is still allowed. Keyless
local deployments keep the old behavior (ids are self-reported there).

### 12.2 `MEMVAULT_REVIEW_HUMAN_ONLY=1: review decisions are reserved…`

The server was started with `MEMVAULT_REVIEW_HUMAN_ONLY=1`: approve / edit /
reject / revert are disabled on the MCP surface (including the proxy's review
tool) and belong to the human surfaces — the dashboard or `memvault-cli
review`. Agents can still `list_inbox`, `propose_memory_edit` and
`withdraw_memory_edit`. Unset the variable and restart the server to restore
agent-assisted review.

### 12.3 `this content was permanently forgotten (erased)…`

The content's SHA-256 matches a `forgotten_log` receipt: it was erased with
`forget` and cannot be saved again, even with `force_insert` — extraction
mints a new id, so the block is keyed on content, not id. Inspect receipts with
`memvault-cli forget-log`. If the erasure was a mistake, the content is gone by
design (that is what `forget` means); re-author it deliberately with different
text, or restore from a backup taken before the erasure.

### 12.4 Search returns fewer results than before (stdio)

A stdio server launched in a project directory now defaults `search_memory`
without a `namespace` argument to that project's scope: the project namespace
+ `global` + shared memories. Other projects' scoped memories are excluded.
The response's `structured_content.default_scope_project` names the applied
scope. To search everything, pass `namespace: "*"` or `all_namespaces: true`;
to search one namespace exactly, pass it explicitly. REST/dashboard search is
unchanged.

---

## 13. Still stuck?

1. Full reset (keep data):

   ```bash
   mv ~/.memvault ~/.memvault.bak.$(date +%s)
   memvault-cli import --format json --input ~/.memvault.bak.*/export.json
   ```

2. Full reset (discard data):

   ```bash
   rm -rf ~/.memvault/        # no manual init needed; created on first run
   memvault-cli status        # confirm the DB is ready
   ```

3. File an issue: <https://github.com/dreamor/memvault/issues>, attaching the §10 diagnostics
4. Security-sensitive: see [SECURITY.md](../SECURITY.md); don't reproduce sensitive findings in public issues.
