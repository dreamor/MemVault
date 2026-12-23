# MemVault Runbook

This document targets server-side deployments of MemVault. Day-to-day CLI usage
is covered in the [README](../README.md#cli-reference); install steps in
[INSTALL.md](INSTALL.md).

<!-- AUTO-GENERATED: binaries / start modes / ports / state files / health
checks / REST endpoints derive from the binaries' main.rs, rest_api.rs,
sse_server.rs, local_server.rs and cli/src/lib.rs; do not hand-edit. Regenerate
with the update-docs skill after code changes. -->
## Architecture and binaries

MemVault ships 3 binaries:

| Binary | Purpose |
|--------|---------|
| `memvault-cli` | command-line management tool (48 subcommands — run `memvault-cli --help` for the authoritative list: save / outcome / search / list / as-of / init / agents / server / dashboard / review / delete / learned-action / action-hook / action-evidence / action-feedback / session-start / compliance-enqueue / compliance-finalize / resource / extract / dedup / promote / decay / forget / forget-log / backup / export / import / import-skills / export-skill / import-agent / ingest / confirm-read / backfill-embeddings / sync / reindex / migrate-to-markdown / checkpoints / restore / supersede / revert-approval / propose-edit / withdraw-edit / update / status / bench / eval-history / doctor) |
| `memvault-mcp` | MCP Server (stdio / SSE / REST transports) |
| `memvault-proxy` | MCP transparent proxy (upstream merge + memory injection + compliance tracking) |

## Start modes and ports

### memvault-mcp

| Mode | Command | Port / endpoint |
|------|---------|-----------------|
| stdio (default) | `memvault-mcp --db ~/.memvault/data.db` | stdin/stdout |
| SSE (MCP only) | `memvault-mcp --transport sse --port 3777` | `http://127.0.0.1:3777/mcp` |
| REST API + Web Dashboard | `memvault-mcp --transport http --port 3777` (`rest` is a synonym) | `http://127.0.0.1:3777/` — `/api/*`, `/health`, `/metrics`, and the dashboard embedded in the binary |
| REST + external dashboard build | `memvault-mcp --transport http --port 3777 --serve-web ./dashboard/dist` | same port; the directory overrides the embedded assets |
| Auto-port service | `memvault-mcp --transport http --port 3777 --auto-port` | adopts a same/newer MemVault, replaces an older one, or scans forward through 3777–3877; records `mcp.port` (and `mcp.pid` when it owns the process) |

> Default port is **3777** (override with `--port`). DB resolution is
> `--db` > `MEMVAULT_DB` > `$MEMVAULT_HOME/data.db` > `~/.memvault/data.db`;
> markdown mode uses `--markdown-dir` / `MEMVAULT_MARKDOWN_DIR` instead.
> The Web Dashboard build is embedded in `memvault-mcp` (rust-embed, synced
> from `dashboard/dist`), so plain `--transport http` already serves it at the
> REST port root with SPA fallback to `index.html`, same-origin — no CORS.
> `--serve-web <dir>` (or `MEMVAULT_SERVE_WEB=<dir>`, flag wins) replaces the
> embedded build; `--transport sse` mounts only `/mcp`, with no REST API or
> dashboard. `--env-file <path>` selects the env file (process env always wins).
> All HTTP listeners bind `127.0.0.1` only; there is no `--bind` flag, so use a
> reverse proxy (or Docker `--network host` on Linux) for remote access.

### memvault-proxy

| Mode | Command | Port / endpoint |
|------|---------|-----------------|
| stdio (default) | `memvault-proxy --config ~/.memvault/proxy.yaml` | none |
| SSE | `memvault-proxy --config ~/.memvault/proxy.yaml --transport sse --port 3778` | `http://127.0.0.1:3778/mcp`; `/health` liveness probe |

The proxy's upstream topology and defaults live in `proxy.yaml` (example:
[proxy.example.yaml](../proxy.example.yaml)). `--transport`, `--port`, `--db`,
`--markdown-dir` and `--env-file` override the config at launch; the SSE
listener binds `127.0.0.1` only (default port **3778**).

---

## State files and data

| Path | Purpose | Notes |
|------|---------|-------|
| `$MEMVAULT_HOME/.env` | Optional config file loaded by every binary | process env wins; `MEMVAULT_HOME`/`MEMVAULT_ENV_FILE` themselves must come from process env |
| `~/.memvault/data.db` | SQLite database (memories / embedding cache / `memory_history` snapshot table) | **core data — must be persisted / backed up** |
| `~/.memvault/agents.yaml` | Agent Registry (injection rules / optional API keys) | optional; defaults apply when absent |
| `~/.memvault/proxy.yaml` | Proxy config (`memvault-proxy` only) | optional |
| `$MEMVAULT_HOME/mcp.pid` / `mcp.port` | Runtime discovery for an auto-started REST server (`--auto-port`) | `mcp.port` records the bound or adopted port; `mcp.pid` only when this process owns the server; read by `memvault-cli server status\|stop` and hook helpers |
| `$MEMVAULT_HOME/logs/mcp-<port>.log` | stdout/stderr of the supervised `server start` daemon | rotate/truncate as needed; not core data |
| `$MEMVAULT_MARKDOWN_DIR/{id}.md` | Markdown backend: authoritative memory files | **core data** in `MEMVAULT_STORAGE_BACKEND=markdown` |
| `$MEMVAULT_MARKDOWN_DIR/.memvault-forgotten.json` | Durable erase tombstone (content hashes only) | **must be backed up with the vault**; dropping it can resurrect forgotten ids |
| `$MEMVAULT_MARKDOWN_DIR/.memvault-cache.db` | Rebuildable Markdown index | disposable; reindex rebuilds it |
| `$MEMVAULT_MARKDOWN_DIR/.memvault.lock` | Advisory single-writer lock | remove only after confirming no process still owns the directory |

> API keys in the Agent Registry are SHA-256-hashed when the YAML is loaded;
> no plaintext is retained.

---

## Health checks and monitoring

### Health

```bash
# memvault-mcp (REST / SSE, default port 3777) — plain-text "ok"
curl -s http://127.0.0.1:3777/health
# ok (HTTP 200)

# Readiness + identity: distinguishes a bound port from a ready embedder
curl -s http://127.0.0.1:3777/api/health
# {"status":"ok","service":"memvault-mcp","version":"0.9.0","embedding_ready":true,"embedding_expected":true}

# memvault-proxy (SSE, port 3778) — JSON liveness probe; touches neither the DB nor MCP sessions
curl -s http://127.0.0.1:3778/health
# {"status":"ok","service":"memvault-proxy"} (HTTP 200)
```

> `/health` is the neutral load-balancer probe. `/api/health` adds `version`,
> `embedding_ready` and `embedding_expected`; a lazy native embedder can still
> be downloading after the port binds, so use `/api/health` for readiness and
> `/health` for liveness. The proxy `/health` endpoint reads no database and has
> no side effects, so it is safe to poll at high frequency.

### Metrics (Prometheus text format)

```bash
curl -s http://127.0.0.1:3777/metrics
```

`/metrics` is rendered by `metrics-exporter-prometheus` and can be scraped
directly for Grafana dashboards and alerting. MemVault itself ships **no**
alert push; recommended setup:

1. Prometheus scrapes `/metrics`
2. Use `up == 0` to detect service liveness
3. Add threshold alerts on business metrics (injection count / compliance rate
   / inbox backlog) as needed

`memvault_episode_recording_total{origin,status}` counts recording decisions
reaching the episode store. `origin` is `automatic` or `explicit`; `status` is
`recorded`, `duplicate`, or `throttled`. For example, use
`increase(memvault_episode_recording_total{origin="automatic",status="throttled"}[1h])`
to identify coverage lost to the budget. A skipped recording is **not** a
successful task or evidence that nothing went wrong. The series is process-local
unless scraped, contains no session IDs, and does not measure all sessions or
all inference skips. For CLI-only hooks, use the throttle warning in their
output/logs. Episode-only statistics describe recorded outcomes, not all work.

### Compliance bookkeeping

`compliance_events` rows are opened at `SessionStart`. At `SessionEnd` the
plugin hook (`MEMVAULT_HOOK_COMPLIANCE=1`, default on) calls
`memvault-cli compliance-enqueue`, which writes a durable
`compliance_finalize_jobs` row and exits without invoking an LLM. The
long-lived REST server (`memvault-mcp --transport http`, normally kept alive
by `memvault-cli server start`) owns the background worker that reads the
transcript and writes followed/violated/unknown verdicts.

The hook also stores the last 64 KiB of the transcript in the job row
(complete JSONL lines only). That snapshot is what the worker reads first, so
judging no longer depends on the file staying at the payload path. Codex
Desktop moves a rollout from `~/.codex/sessions/` to
`~/.codex/archived_sessions/` when a conversation is archived, while the
`SessionEnd` payload keeps the old path. Jobs queued without a snapshot also
fall back to an agent-aware resolver: Codex looks in `archived_sessions/` and
the dated `sessions/` tree, Claude Code looks under
`~/.claude/projects/**/<session-id>.jsonl`, and unknown agents use the payload
path only.

```bash
# Inspect the durable queue (done jobs remain as an audit trail)
sqlite3 ~/.memvault/data.db   "SELECT status, COUNT(*) FROM compliance_finalize_jobs GROUP BY status;"

# Close one host session synchronously by hand (hook not trusted, emergency)
memvault-cli compliance-finalize --session-id <host-session-id>

# One-off migration: close everything old releases left pending
memvault-cli compliance-finalize --stale-before 2026-10-30T00:00:00Z
```

On Homebrew installs the SessionStart hook's `memvault-cli server start` hands
the background server to `brew services restart memvault` instead of spawning a
detached process, so launchd keeps supervising it across upgrades. Set
`MEMVAULT_DISABLE_SERVICE_START=1` to keep the detached behavior (for example
when the service is managed by something else).

The worker deadline defaults to 300 seconds and can be tuned with
`MEMVAULT_COMPLIANCE_WORKER_TIMEOUT_SECS`. Missing/empty transcripts, no LLM
provider, judge failures, and deadline expiry close the remaining rows as
`unknown`, never `followed`, so `GET /api/compliance/summary` returns `null`
(`N/A` in the dashboard) rates instead of a fabricated 100%.

The production judge (`literal_quote_v3`) follows the calibrated
quote-grounded contract: a `followed`/`violated` verdict is accepted only when
its `quote` appears verbatim in the parsed transcript; otherwise the row is
downgraded to `unknown`. Time-scoped or periodic rules ("定期复核", "check this
weekly") are judged `unknown` unless the session itself shows the assistant
performing or refusing that periodic action — a single session cannot prove a
weekly obligation was skipped. Raw host JSONL is first converted to
`user:`/`assistant:` turns, so a multi-line Markdown quote matches the text the
model actually saw instead of the escaped `\n` bytes in the file. If the model
stops on `finish_reason=length`, the worker makes exactly one retry at 4x the
configured token budget (minimum 4096) and records both attempts. A final
assistant turn that consists only of a verbatim injected marker or automation
heartbeat is judged `unknown` unless the rule explicitly targets that marker.
Each automated verdict stores audit metadata in
`compliance_events.judge_metadata` (prompt version, provider/model,
thinking flag, max tokens, latency, quote grounding, and per-attempt finish
reasons). Inspect it with:

```bash
sqlite3 ~/.memvault/data.db \
  "SELECT status, substr(judge_metadata,1,240) FROM compliance_events \
   WHERE judge_metadata IS NOT NULL ORDER BY reported_at DESC LIMIT 5;"
```

By default the judge reuses `MEMVAULT_LLM_EXTRACTION_*`. To pin a stronger
thinking-enabled model for shadow evaluation, set
`MEMVAULT_COMPLIANCE_JUDGE_PROVIDER`, `_API_BASE`, `_API_KEY`, `_MODEL`,
`MEMVAULT_COMPLIANCE_JUDGE_EXTRA_BODY='{"enable_thinking":true}'` (single-quote
the JSON so a shell `source` keeps the inner quotes; the CLI strips one outer
layer itself), and optionally `MEMVAULT_COMPLIANCE_JUDGE_MAX_TOKENS`.
If the initial judge attempt frequently ends with `finish_reason=length`,
increase its token budget or disable thinking using your provider's request
options to avoid spending an extra retry. A
malformed judge env value no longer degrades silently: `memvault-cli status`
reports it as `Config check: ✗`, and the worker refuses to claim queued jobs,
leaving pending rows untouched — and therefore still judgeable — until the
file is fixed. That matters because the `unknown` fallback is terminal: once
the host transcript is rotated it cannot be re-judged. `.env` is read once at
process start, so restart the REST server after editing it.
`MEMVAULT_COMPLIANCE_JUDGE_PROVIDER=off` disables the judge explicitly. If the
REST server is down, queued jobs remain durable until it starts. The
worker reaps `running` jobs stalled for more than ten minutes both at startup
and periodically while it runs, while an active job heartbeats its lease
every 30 seconds to avoid duplicate judging. A reclaimed worker is fenced by
the lease token for both job state and verdict writes, and batch watermarks use
a monotonic event sequence rather than SQLite `rowid`. Every five minutes the
HTTP worker also looks for missing finalize jobs for Codex and Claude Code.
It requires both an injection and a readable host transcript that have been
idle for at least six hours. Still-active transcripts are left pending. If no
readable transcript is found after 24 hours and no finalize job is outstanding,
the worker closes the pending rows as `unknown` with the reason recorded.
Set `MEMVAULT_HOOK_COMPLIANCE=0` in the REST service environment to disable
idle recovery, and in the hook environment to disable
new `SessionEnd` deliveries. `SessionStart` only sweeps unlinked rows beyond
24 hours; running
`memvault-cli session-start` without a hook session ID previews the injection
without adding a compliance row.

Compliance reports show `recent` and `all_time` coverage (definite verdicts
divided by injections) alongside pending and unknown counts. A high MUST
compliance rate applies only to definite MUST verdicts. Effectiveness reports
retain recent counts at the top level and add `recent_limit` and `all_time`.

---

## REST endpoint reference

`memvault-mcp --transport http` exposes the following endpoints (axum-based):

| Method & path | Purpose |
|---------------|---------|
| `GET /health` | liveness probe |
| `GET /api/health` | JSON health payload (service / version / embedding readiness) |
| `GET /metrics` | Prometheus metrics |
| `GET /api/memories` | list memories (`?namespace=`, `?limit=`, `?offset=` pagination) |
| `GET /api/memories/{id}` | read-only lookup of one memory by id |
| `GET /api/sync/memories` | read-only keyset-paged membership view for mirror clients — `records`, `next_cursor`, `has_more`, `total_count`, and `membership_digest`; page limit capped at 1,000 |
| `GET /api/stats` | aggregate stats (total / MUST-REF counts / per-layer / agents / namespaces / skills) |
| `POST /api/memories` | save a memory (supports `human_reviewed` / `ai_generated` overrides, `expires_at` valid-time bound, and `occurred_at` event-time) |
| `DELETE /api/memories/{id}` | delete a memory |
| `PUT /api/memories/{id}` | update / edit a memory. `expires_at` and `occurred_at` are clearable: a value sets, explicit `null` lifts, an omitted key leaves untouched |
| `POST /api/search` | search (keyword / semantic / hybrid). Two independent time axes: `as_of` = valid-time, "what did we believe at T" (recalls from the historical index too, so reworded memories are found by their old words — keyword path only; such hits are tagged `hist-kw#N`); `occurred_from` / `occurred_to` = event-time, "what happened in March" (never matches undated memories). An inverted window is a 400, not an empty result |
| `POST /api/outcome` | report a task outcome (episodic memory); failures are reflected into lessons |
| `GET /api/episodes` | list episodic records filtered by task_type / status / namespace / limit (with lesson backlinks) |
| `POST /api/memories/{id}/supersede` | archive an outdated fact and point at its replacement (no deletion, reversible) |
| `POST /api/memories/{id}/propose-edit` | propose a text edit **for human review** (agent-authenticated, not admin). Creates a pending memory carrying `proposes_supersede_of`; the target is untouched and keeps injecting until `POST /api/inbox/{id}/approve`, which supersedes it. `old_text` must match exactly once. Rejecting deletes only the proposal |
| `POST /api/memories/{id}/withdraw-edit` | proposer-side undo (agent-authenticated, not admin): deletes only its own still-pending proposal. `agent_id` must match the recorded proposer; approved proposals and ordinary drafts are refused. The target is unchanged |
| `POST /api/memories/{id}/revert-approval` | admin-only inverse of an approved edit: atomically restores the exact pre-approval target snapshot and soft-deletes the approved replacement (the path id, not the target id). Refuses if the replacement was edited after approval or the target changed; repeats report `already_reverted` |
| `GET /api/memories/{id}/relations` | relation triples attached to a memory |
| `GET /api/memories/{id}/evidence` | evidence chain for a memory (supports / contradicts / sourced from) |
| `GET /api/memories/{id}/checkpoints` | change history of a single memory |
| `POST /api/session` | inject context per agent identity, returns `inject_session_id` and the explicit `disclosure` mode. `disclosure=flat` (default) matches CLI full text; `disclosure=layered` matches MCP overflow summaries. Response separates `skipped` (never delivered, with a reason) from `degraded` (delivered but shortened to fit the token budget, with the level used). `GET /api/session?agent_id=<id>` is a compatibility route for old hook fallbacks |
| `POST /api/session/preview` | operational diagnostic preview of which memories a desired profile would select — computes the selection without persisting an injection session |
| `POST /api/extract` | extract structured memories from free text |
| `POST /api/dedup` | dedup scan |
| `POST /api/decay` | decay + archive; also archives memories past their `expires_at` bound regardless of score and regardless of MUST-exemption. Returns `expired_archived` separately from `archived` |
| `POST /api/forget` | GDPR-style permanent erase (admin-gated; `dry_run` defaults to `true`) |
| `GET /api/forgotten-log` | forgotten-log audit trail (content hashes only) |
| `GET /api/forget/config` | current auto-forget configuration (`MEMVAULT_FORGET_*`) |
| `POST /api/promote` | condensation pipeline (L1→L2→L3) |
| `POST /api/confirm-read` | mark as read (updates access_count) |
| `GET /api/learned-actions` | admin-gated dashboard overview of learned actions: status and pause state, execution evidence and outcome statistics, revision history and preview, plus review suggestions. Listing does not select an action |
| `POST /api/learned-actions/{id}/propose-revision` | admin-gated submission of an eligible safeguard revision for human review. The request must carry the current action text as `snapshot`; stale, ineligible, or already-proposed revisions are refused without changing the active action |
| `POST /api/learned-actions/{id}/pause` | admin-gated pause/resume for the current reviewed active, downranked, or paused action; request body is `{"paused": true}` or `{"paused": false}` |
| `GET /api/inbox` | memories pending human review. A pending **edit proposal** carries `proposes_supersede_of` plus a `proposal` block holding the target's current text, whether the target is still live, and what each action would do — without it a proposal is indistinguishable from a near-duplicate draft |
| `POST /api/inbox/{id}/approve` | approve (admin-gated). If the memory is a proposal, this also supersedes its target and the response names it in `superseded_target` |
| `POST /api/inbox/{id}/reject` | reject (admin-gated). For a proposal this deletes only the proposal — the target was never modified |
| `POST /api/inbox/{id}/edit` | edit |
| `GET /api/compliance/session` | compliance report for one injection session |
| `GET /api/compliance/summary` | aggregate compliance statistics |
| `GET /api/effectiveness` | effectiveness report (skill success rates / lesson recall) |
| `GET /api/agents` | Agent Registry listing (injection rules / API-key enforcement state) |
| `GET /api/agents/import/scan` | scan for importable agent configs |
| `POST /api/agents/import/preview` | preview import (parse only, no writes) |
| `POST /api/agents/import/run` | run agent config import |
| `GET /api/capabilities` | capability list (for client probing) |
| `GET /api/system/backend` | active storage backend (`sqlite` / `markdown`) — surfaced on the dashboard System tab |
| `GET /api/doctor` | self-diagnosis checks (health + key path probes) |
| `GET /api/export` | export memories (JSON / Markdown) |
| `POST /api/import` | import memories (JSON / Markdown) |
| `POST /api/backup` | consistent SQLite snapshot backup (equivalent to `memvault-cli backup`) |
| `GET /api/checkpoints` | global change history (paginated / filterable by memory_id) |
| `POST /api/checkpoints/{history_id}/restore` | restore a specific history snapshot |
| `POST /api/skills/import` | import skills from Markdown SOP text (the MCP `import_skills` tool) |

> If an agent has an `api_key` in `agents.yaml`, its requests must carry the
> `X-MemVault-Api-Key` header (`401` on auth failure, `404` for missing
> resources) under the default `MEMVAULT_AUTH_SCOPE=all`; `writes` keeps read
> endpoints keyless, and `producer` keeps all ordinary tools keyless while
> reserving fact management for a proven producer key. Agents without a
> configured key require no authentication (backwards compatible).

> **Review actor boundary.** Under a keyed registry, MCP review verbs refuse
> when the caller produced the memory (producer ≠ approver); decide as a
> different registered agent or via the dashboard / `memvault-cli review`.
> `MEMVAULT_REVIEW_HUMAN_ONLY=1` (read at server startup) disables
> approve/edit/reject/revert on the MCP surface entirely — including the
> proxy's review tool — while agents keep propose/withdraw/list_inbox. REST
> review endpoints remain the dashboard's human surface. See
> `docs/TROUBLESHOOTING.md` §12.

---

<!-- AUTO-GENERATED -->

## Deployment

### Option A: Docker (recommended)

```bash
# 1. Build the image (or pull from a registry: ghcr.io/dreamor/memvault)
docker build -t memvault:local .

# 2. Create a persistent data volume
docker volume create memvault-data

# 3. Run in MCP stdio mode (for Claude Desktop / claude mcp add)
docker run --rm -i \
  -v memvault-data:/home/memvault/.memvault \
  memvault:local

# 4. Or run REST / SSE as a long-lived service
docker run -d --name memvault \
  -v memvault-data:/home/memvault/.memvault \
  -v $PWD/agents.yaml:/home/memvault/.memvault/agents.yaml:ro \
  -e MEMVAULT_DB=/home/memvault/.memvault/data.db \
  memvault:local \
  memvault-mcp --transport http --port 3777
```

- The data volume `/home/memvault/.memvault` **must be mounted**, or data is
  lost on container recreation.
- The image entrypoint is `tini`, which forwards SIGTERM to the MCP child.
- It runs as the non-root user `memvault` (uid 10001).
- The Web Dashboard build is baked into `memvault-mcp`; `--transport http`
  already serves it at `/`. Use `--serve-web` / `MEMVAULT_SERVE_WEB` only to
  override that build with an external `dist/`.
- The server binds `127.0.0.1` inside the container. To reach the REST API
  from the host, use `--network host` on Linux or front the loopback listener
  with a reverse proxy; a plain `-p 3777:3777` mapping is not reachable because
  the process does not listen on the container's external interface.

### Option B: binaries / source

```bash
cargo install --path crates/memvault-cli --locked
cargo install --path crates/memvault-mcp --locked
cargo install --path crates/memvault-proxy --locked

# Long-lived service (wrap with systemd / supervisord as needed)
memvault-mcp --transport http --port 3777
```

### Backup (mandatory before upgrades)

```bash
# SQLite backend: consistent snapshot (point-in-time backup)
memvault-cli backup --output ~/backups/memvault-$(date +%F).db

# Or entity export / import (JSON / Markdown)
memvault-cli export --format json --output ~/backups/
memvault-cli import --format json --input ~/backups/xxx.json

# Markdown backend: the directory is authoritative
rsync -a "${MEMVAULT_MARKDOWN_DIR:?set MEMVAULT_MARKDOWN_DIR}/" \
  ~/backups/memvault-md-$(date +%F)/
```

`backup`, `checkpoints`, and `restore` are SQLite-only. In Markdown mode copy
the whole vault, including `.memvault-forgotten.json`; `.memvault-cache.db` is
rebuildable and does not need to be preserved.

---

## Common problems

| Symptom | Diagnosis / fix |
|---------|-----------------|
| `failed to bind` / port occupied | confirm 3777 (MCP) / 3778 (proxy) are free; `lsof -i :3777` |
| `OPENAI_API_KEY invalid` | check the env var; with no remote provider configured MemVault degrades to the built-in native model or keyword search (functional, no semantic search) |
| Data lost | data volume `-v memvault-data:/home/memvault/.memvault` not mounted, or the volume was recreated |
| `permission denied` (data volume) | host volume owned by root; `docker run --user $(id -u):$(id -g) ...` or create as root then `chown` |
| MCP client can't connect | stdio needs `-i` not `-t`; confirm the client can execute `docker` / that binary paths are absolute |
| SQLite errors at startup | `rusqlite` is `bundled`, no system SQLite needed; on file-lock errors check for stale processes holding `data.db` |
| Injection not taking effect | confirm `~/.memvault/agents.yaml` exists and the profile `id` matches the connecting agent's; check the review gate (`MEMVAULT_INJECT_REQUIRE_REVIEW`, default on) and, for Markdown, `MEMVAULT_MARKDOWN_TRUST_MODE` — unreviewed or quarantined rows are intentionally not injected |
| Markdown memory keeps disappearing after `reindex` | check whether its id is in `.memvault-forgotten.json`; the tombstone intentionally removes reappearing forgotten files and must be kept with the vault |
| Compliance jobs stuck in `running` | confirm the long-lived `memvault-mcp --transport http` worker is alive; stale jobs are requeued after about 10 minutes, then restart the server if no worker is consuming the queue |
| A memory was accidentally edited / deleted | locate with `memvault-cli checkpoints --memory-id <id>`, then restore the snapshot with `memvault-cli restore --history-id <n>` — no full-DB restore needed |

---

## Rollback procedures

Two paths, by recovery granularity:

### Single-memory rollback (lightweight, no full restore)

```bash
# History of one memory, or recent global changes
memvault-cli checkpoints --memory-id <memory_id>
memvault-cli checkpoints --limit 50

# Restore to a snapshot; recreates the row if the memory since got deleted
memvault-cli restore --history-id <history_id>
```

> Every update/delete snapshots the old row into `memory_history` inside a
> transaction, and the restore itself records a new snapshot — "undo of undo"
> remains traceable level by level.

### Whole-database rollback (snapshot / image)

1. **Stop**: halt the container / process.
2. **Restore the DB**: overwrite `~/.memvault/data.db` with a `memvault-cli backup`
   snapshot (or remount the old data volume in Docker).
3. **Roll back binary / image**: `docker run ghcr.io/dreamor/memvault:<previous-tag>`
   or `git checkout` the previous release tag and rebuild.
4. **Verify**: after startup `curl /health` returns `ok`, and `memvault-cli list`
   shows the original memories.

> Schema changes are normally backwards compatible (`serde(default)`); if a DB
> can't be read, read it with the older binary first, export, then import into
> the new DB.

### Markdown-backend rollback

1. **Stop** the server and any `reindex --watch` process.
2. **Restore the directory** from the vault snapshot (include
   `.memvault-forgotten.json`; the cache can be omitted).
3. **Rebuild and verify**: start the server or run `memvault-cli reindex`, then
   confirm the expected ids with `memvault-cli list`.

---

## Alerting and upgrade advice

- Alerting: Prometheus scrapes `/metrics` → Alertmanager → mail / IM (MemVault
  ships no alerting of its own).
- Before upgrading: `memvault-cli backup` + `export` as double insurance.
- Security updates: follow [SECURITY.md](../SECURITY.md) and rotate leaked API
  keys promptly.
