# Installation Guide

This document covers every install path for **all MemVault components**.
Pick what you need:

| Component | Purpose | Recommended install |
|-----------|---------|---------------------|
| CLI + MCP Server | command-line tooling / MCP stdio server | One-line installer, Homebrew (Apple Silicon), `cargo install`, or Docker |
| Web Dashboard | browser management UI | `memvault-cli dashboard` (embedded UI), release archive or source build (§3) |
| Obsidian plugin | manage memories inside the notebook app | Community plugin directory (listed) or BRAT |

---

> **Installing from an AI agent?** Point it at [AGENT-INSTALL.md](AGENT-INSTALL.md)
> — the same install paths as below, condensed and ordered so an agent can
> execute them end-to-end (install → verify → register this host → confirm recall).

## 0. One-line install (recommended, no Rust toolchain needed)

Downloads the prebuilt binaries for your platform from GitHub Releases and
verifies SHA-256 automatically.

**Linux / macOS (ARM64)**:

```bash
curl -fsSL https://raw.githubusercontent.com/dreamor/memvault/master/scripts/install.sh | bash
export PATH="$HOME/.memvault/bin:$PATH"
```

**Windows (PowerShell)**:

```powershell
$installer = "$env:TEMP\memvault-install.ps1"
Invoke-WebRequest -UseBasicParsing -Uri "https://raw.githubusercontent.com/dreamor/memvault/master/scripts/install.ps1" -OutFile $installer
powershell -ExecutionPolicy Bypass -File $installer
# installs to %LOCALAPPDATA%\memvault\bin by default
```

> `install.sh` / `install.ps1` pull assets from the latest Release; each archive
> ships a `.sha256` and the Release provides a summary `SHA256SUMS`, and the
> hash is verified at install time. On macOS, if Gatekeeper blocks the unsigned
> prebuilt binary, right-click → Open once (same behavior as any unsigned
> GitHub binary).
> **There are no prebuilt binaries for Intel Macs (macOS x86_64)** — fastembed's
> bundled ONNX Runtime has no artifacts for that platform. Use the source build
> in §1 instead; `install.sh` prints the same guidance when run on an Intel Mac.
> The PowerShell installer has been reviewed statically but has not yet been
> exercised on a real Windows machine.

---

## 1. Core: CLI + MCP Server

### 1.1 Prerequisites

| Dependency | Required | Version | Notes |
|------------|----------|---------|-------|
| **Rust toolchain** | required | 1.85+ stable (edition 2024) | `rustup install stable` |
| **C compiler** | required | C11 | Xcode CLT on macOS; `build-essential` on Debian/Ubuntu; MSVC on Windows |
| **OpenSSL dev libraries** | not required | — | TLS is pure rustls (`reqwest` `rustls` feature); prebuilt binaries do not link `libssl`/`libcrypto`, so no `libssl-dev`/`openssl-devel` is needed |
| **SQLite** | not required | 3.x | `rusqlite` uses the `bundled` feature; compiles without system SQLite |

> **macOS (Apple Silicon)**: run `xcode-select --install` before the first build.
> **Linux distro quick reference**:
> - Debian / Ubuntu: `sudo apt install build-essential pkg-config`
> - Fedora / RHEL: `sudo dnf install gcc gcc-c++ pkgconfig`
> - Arch / Manjaro: `sudo pacman -S base-devel pkgconf`
> - Alpine: `sudo apk add musl-dev` (may need MUSL-compat patches)

### 1.2 Build from source

```bash
git clone https://github.com/dreamor/memvault.git
cd memvault
cargo build --release
```

> Binary locations
> - `target/release/memvault-cli`
> - `target/release/memvault-mcp`

**Speed up the build** (reuse locally compiled artifacts):

```bash
# Use the mold linker (macOS, Linux)
cargo install mold --locked
RUSTFLAGS="-C link-arg=-fuse-ld=mold" cargo build --release

# Use sccache as a compile cache
cargo install sccache --locked
export RUSTC_WRAPPER=sccache
cargo build --release
```

**Cross-compiling**: no cross-compile guide is published yet.

### 1.3 Install onto PATH (from source or crates.io)

```bash
# From a source build (macOS / Linux)
install -m 0755 target/release/memvault-{cli,mcp} ~/.local/bin/

# Or install the published crates into ~/.cargo/bin/
cargo install memvault-cli --locked
cargo install memvault-mcp --locked
```

Make sure `~/.local/bin` or `~/.cargo/bin` is on `$PATH`.

### 1.4 Docker image

Pull the published image (built by CI on every release, mirrored to two
registries):

```bash
docker pull ghcr.io/dreamor/memvault:latest
docker run --rm -it -v memvault-data:/home/memvault/.memvault ghcr.io/dreamor/memvault:latest --help
```

Or build locally:

```bash
git clone https://github.com/dreamor/memvault.git
cd memvault
docker build -t memvault:local .
```

> The data volume `/home/memvault/.memvault` holds SQLite and the Agent
> Registry. Full configuration reference: [`docs/DOCKER.md`](DOCKER.md).

### 1.5 Homebrew (Apple Silicon)

```bash
brew install dreamor/tap/memvault
brew services start memvault
```

> Served from the `dreamor/homebrew-tap` tap; `scripts/update-homebrew-formula.sh`
> generates the formula from the `@dreamor/memvault-bin` npm tarball, which the
> formula downloads from the npm China mirror (`registry.npmmirror.com`) rather
> than from the GitHub Release archive — the GitHub CDN is shaped to a few KB/s
> on some corporate networks, which made `brew install` take tens of minutes.
> The formula is Apple-Silicon-only (`depends_on arch: :arm64`) — there are no
> prebuilt Intel macOS binaries.

### 1.6 Verify the install

```bash
memvault-cli --version    # prints memvault 0.10.0
memvault-mcp --version    # prints memvault-mcp 0.10.0
memvault-cli list         # lists saved memories (proves the DB works)
```

### 1.6.1 Optional: start from a scenario profile

MemVault works with no configuration at all. If you would rather not read
`.env.example` (it documents every switch, which is ~12KB of them), apply a named
bundle instead:

```bash
memvault-cli init --list                              # what each profile sets, and why
memvault-cli init --profile coding-agent --dry-run    # preview, writes nothing
memvault-cli init --profile coding-agent              # write it
memvault-cli status                                   # confirm, with per-key provenance
```

| Profile | For |
|---|---|
| `coding-agent` | Claude Code / Cursor / Codex. Markdown vault (git-able, readable by other tools), in-process embeddings, cheap writes, nothing purged silently |
| `assistant` | A personal assistant across projects. SQLite, relation triples on, automatic forgetting with a 180-day retention window, dashboard served |
| `team` | Several agents or people on one store. Turns on identity verification and the multi-agent corroboration gate, and exempts shared memories from auto-purge |
| `edge-lite` | Low-resource, offline, privacy-first. **No embedding provider at all** — MUST memories still inject, because they resolve deterministically with zero embedding calls |

A profile is the *lowest*-precedence layer: it fills only keys your shell
environment and `.env` leave unset, and `init` refuses to touch a key that is
already set (printing why, per key). Leaving one configured permanently therefore
cannot silently undo your own tuning, and it writes no secrets — only provider
names. Settings take effect on the **next** start; `init` writes a file, it does
not reconfigure a running server.

Equivalent at runtime without touching a file: `MEMVAULT_PROFILE=coding-agent`.
An unrecognised name applies nothing and warns, rather than falling back to a
default — a typo must not silently apply a different profile's settings.
See [`docs/DESIGN.md` §7.5](DESIGN.md#75-configuration-layers-and-scenario-profiles).

### 1.6.2 Interactive agent installer

`memvault-cli` can register MemVault into the agent hosts it knows about. The
installer lists them, lets you choose with the keyboard, then prints an exact
plan before touching anything:

```bash
memvault-cli agents list          # what is supported, detected and installed
memvault-cli agents install       # ↑/↓ move, Space select, Enter confirm
memvault-cli agents install --dry-run
memvault-cli agents verify codex
```

The command requires an interactive terminal. It reports GUI-only steps as
**manual** instead of pretending they succeeded — for example Codex's
`/hooks` trust prompt, QwenWork's connector toggle, or Claude Code's
`/plugin` slash commands. Files are backed up before being merged, and JSON
configs keep every other MCP server intact.

The picker covers every host with a maintained integration: Claude Code,
Codex CLI, Gemini CLI, Antigravity, OpenCode, Claude Desktop, Cursor, VS Code (Copilot
Chat), Cline/Roo Code, Continue, Zed, JetBrains AI/Junie, QwenWork,
Qoder, DeepSeek Harness (dsh), Obsidian, Grok Build, pi, Hermes Agent,
OpenClaw, Swival and Devin. Hosts with a native file layout or CLI are
automated where the host exposes a stable non-interactive install path; GUI
toggles, trust prompts and IDE-only settings remain explicit **manual** steps.

The OpenCode 2.x plugin directory and commands, QwenWork plugin tree and
shared lifecycle hooks are embedded in the binary, so those adapters work
after `cargo install`, Homebrew or `scripts/install.sh` without a checkout.
Continue gets a project `.continue/mcpServers/memvault.json` drop-in,
OpenClaw gets its four skills copied into `<workspace>/skills/`, and Devin
Local gets `.devin/mcp_config.json` plus `.devin/rules/memvault.md`. OpenClaw
MCP registration and Devin Cloud's remote MCP URL still require host-side
confirmation.
`MEMVAULT_DSH_PROFILE=<name>` selects a non-default dsh profile when more than
one exists; the dsh adapter installs the published
`@dreamor/dsh-memvault` package. The Obsidian adapter prints the
community-plugin/BRAT steps because its release build lives in the separate
`dreamor/memvault-obsidian` repository, and the plugin talks to the REST
backend (`memvault-cli dashboard`).

### 1.7 MCP Proxy (optional, advanced)

The third binary, `memvault-proxy`, sits between an agent and one or more
upstream MCP servers: it merges the upstream tool surface, transparently
injects memories, and tracks compliance.

```bash
memvault-proxy --config ~/.memvault/proxy.yaml          # stdio (default)
memvault-proxy --transport sse --port 3778              # client connects to http://127.0.0.1:3778/mcp
```

Upstream topology (which MCP server it forwards to) lives in
`~/.memvault/proxy.yaml` (`--config` to override). When both MCP and proxy
injection are active, set `inject_channel` (`mcp` / `proxy` / `sync`) in
`agents.yaml` so the same memory is never injected twice — see §2.6. Full flag
list: `memvault-proxy --help`.

---

## 2. MCP client integration

Once the CLI and MCP Server are installed, configure **one** of your MCP
clients from the sections below.

### 2.1 Claude Desktop

Edit `~/Library/Application Support/Claude/claude_desktop_config.json` (macOS),
`%APPDATA%\Claude\claude_desktop_config.json` (Windows), or
`~/.config/Claude/claude_desktop_config.json` (Linux):

```json
{
  "mcpServers": {
    "memvault": {
      "command": "/absolute/path/to/memvault-mcp",
      "args": ["--db", "~/.memvault/data.db"]
    }
  }
}
```

> The path **must** be absolute — Claude Desktop does not expand `~`.

Restart Claude Desktop; under *Settings → Developer* the `memvault` server
should list 27 tools / 2 resources.

### 2.2 Claude Code

```bash
claude mcp add memvault -- /absolute/path/to/memvault-mcp --db ~/.memvault/data.db
```

Verify with `claude mcp list` — `memvault` should appear.

### 2.3 Cline / Continue / Cursor

Cline / Cursor accept the standard `mcpServers` JSON — same shape as §2.1 —
in their respective config files. Continue is different: `~/.continue/config.yaml`
uses a **list** under `mcpServers:` (merge
`integrations/mcp-clients/continue.yaml`), while the JSON form
(`continue.json`) is only valid inside `.continue/mcpServers/` (plural).
`memvault-cli agents install` writes that JSON drop-in automatically.
Cline CLI currently stores its config at
`~/.cline/data/settings/cline_mcp_settings.json` (confirm for your version);
the VS Code extension keeps it in extension global storage.

### 2.3.1 QwenWork (千问办公)

QwenWork has its own native plugin layout plus host hooks. `memvault-cli agents
install` performs both file steps automatically:

```bash
memvault-cli agents install
```

From a checkout, the equivalent manual steps install the self-contained plugin
tree and merge SessionStart / Stop / SessionEnd hooks into
`~/.qwenworkcn/settings.json` (idempotent, backs the file up, leaves other
hooks alone):

```bash
cp -R integrations/qwenwork/plugin ~/.qwenworkcn/plugins-custom/memvault
sh integrations/qwenwork/install.sh
```

The plugin's host-owned `.mcp.json` provides the MCP server, while its two
manifests expose the four skills and four commands to QwenWork's plugin manager
and runtime scanner. After installation, open **设置 → 专家套件 → MemVault →
连接器** and switch on `memvault`; there is no agent-reachable API for that
toggle.

If you deliberately skip the plugin, register the same stdio server under
连接器 → 自定义 MCP instead:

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

Host quirks and troubleshooting:
[integrations/qwenwork/README.md](../integrations/qwenwork/README.md).

### 2.4 SSE / HTTP remote MCP

Start the server with `--transport sse --port 3777` and point the client at:

```json
{
  "mcpServers": {
    "memvault": {
      "url": "http://127.0.0.1:3777/mcp"
    }
  }
}
```

### 2.5 DeepSeek Harness (dsh)

[DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness) (`dsh`) is
an open-source agent harness built on the **Cordis** plugin meta-framework
("everything is a plugin"). Both integration paths below were validated against
the real dsh source and a real runtime — pick one. The published bundle's
`package.json` (`dsh.bundle.patch`) and `cordis.patch.yml` (`insert:` form)
were additionally checked against
[`awesome-dsh-plugin`](https://github.com/awesome-dsh-plugin/awesome-dsh-plugin)'s
contribution contract.

**Option A: zero code, as long as tools are callable**

dsh ships the MCP client plugin `@deepseek-ai/dsh-mcp-client`. **Each upstream
MCP server maps to one plugin instance** (not a `mcpServers` list like Claude
Desktop), and tools get registered as `mcp__<serverName>__<toolName>` (e.g.
`mcp__memvault__save_memory`). Add an entry to the dsh profile directory
(`$DSH_HOME/profiles/<name>/cordis.patch.yml`):

```yaml
- insert:
    - id: memvault-mcp
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        transport: stdio
        serverName: memvault
        command: /absolute/path/to/memvault-proxy   # or memvault-mcp
        args: []
```

Or connect to an already-running HTTP instance:

```yaml
- insert:
    - id: memvault-mcp
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        transport: streamable-http
        serverName: memvault
        url: http://127.0.0.1:3778/mcp
```

> The `insert:` wrapper is mandatory — a bare `- id: memvault-mcp ...` entry
> means "overwrite an existing entry" and errors out with
> `patch: entry "memvault-mcp" not found` for a not-yet-existing `id`.
> `transport` accepts only `stdio` / `streamable-http`; there is no `sse`
> value (easily confused with MemVault's own `--transport sse` — different
> naming layers).

**Option B: deep integration, want auto-injection + auto-extraction**

Option A only makes the tools visible — whether MUST memories get read and
whether `notify_response` fires each turn is still up to the agent. For MUST
memories to **automatically** appear in the system prompt and extraction to
fire **automatically** at turn end, use [`dsh-plugin/`](../dsh-plugin/README.md)
(`@dreamor/dsh-memvault`) — a real Cordis plugin that hooks
`ctx.systemPrompt.section()` and `session/event` listeners directly. The four
pitfalls discovered while building it (patch semantics, embedding-provider env
leaks, a startup race, a memoization bug after failed connections) and their
fixes are documented in [`dsh-plugin/README.md`](../dsh-plugin/README.md).

**Install into a dsh profile**: run `npm install && npm run build` inside
`dsh-plugin/`, then `npx @deepseek-ai/dsh plugin --profile <name> add "$PWD"` —
`dsh plugin add` writes the package into that profile's `dsh.profile.bundles`
with its default config (including `cordis.patch.yml`: `mode: spawn` +
`embeddingProvider: native`). To override fields locally (e.g. point
`binaryPath` at your own build), add a bare-id override patch (without
`insert`) in the profile's `cordis.patch.yml` and rewrite the whole `config`
object — overrides replace it wholesale, they are not merged field-by-field.
Full steps in [`dsh-plugin/README.md`](../dsh-plugin/README.md).

> **One pitfall both options hit**: when you spawn `memvault-proxy` /
> `memvault-mcp` via `command`/`binaryPath`, the child inherits dsh's
> `OPENAI_API_KEY` (likely set if dsh uses an OpenAI-compatible model; the old
> `OPENAI_API_BASE` fallback is no longer honored). MemVault would use that key
> as its fallback embedding credential and get 401s. Setting `env` (Option A)
> or `embeddingProvider` (Option B) to `native` avoids the inherited key and
> works offline. **This no longer needs a manual workaround**: when
> `MEMVAULT_EMBEDDING_PROVIDER` is unset, MemVault validates an inherited key
> with a test embedding call at startup and falls back to `native`
> automatically if the call fails. Setting `embeddingProvider` explicitly still
> skips one network round-trip and remains the clearer option.

### 2.6 REST API (required by the Obsidian plugin)

**The Obsidian plugin does not speak MCP** — it talks to the backend over the
HTTP REST API (`/api/*`). That imposes a transport requirement that is easy to
miss:

| Transport | Endpoints exposed | Usable by the Obsidian plugin? |
|-----------|-------------------|--------------------------------|
| `stdio` (default) | none (no HTTP) | ❌ |
| `sse` | `/mcp` only (MCP-over-HTTP) | ❌ |
| `http` / `rest` | full REST routes (`/api/*`) | ✅ |

Start it with:

```bash
memvault-cli dashboard                  # preferred: starts the managed backend
# or run the server directly:
memvault-mcp --db ~/.memvault/data.db --transport http --port 3777
```

The Server URL in Obsidian settings defaults to `http://127.0.0.1:3777`,
matching the managed backend started by the installers and
`memvault-cli dashboard`. If you deliberately run the server on the legacy
manual-install port `8080`, use **Settings → MemVault → Detect server** or set
the URL manually; detection probes `3777` first, then `8080`, and only accepts
a response whose `/api/health` identifies `memvault-mcp`.

**Auto-start (recommended)**: the installers (`scripts/install.sh`,
`scripts/install.ps1`) start this backend automatically. For Homebrew, run
`brew services start memvault` after installation to start the backend and
register it at login. The backend also hosts the embedded Web Dashboard
(`http://127.0.0.1:3777`). You can also manage it from the CLI:

```bash
memvault-cli dashboard                  # ensure running, then open the UI
memvault-cli server start --quiet       # print only the active URL (hooks/scripts)
memvault-cli server status              # running? which port?
memvault-cli server stop                # stop the auto-managed instance
```

Semantics worth knowing:

- `server start` is **idempotent**: it probes `GET /api/health` first and only
  spawns `memvault-mcp --transport http --port 3777 --auto-port` detached when
  nothing answers. The daemon writes `mcp.pid` / `mcp.port` (and logs) under
  the MemVault home (`~/.memvault` by default).
- **Restart the Homebrew service after upgrading.** `brew upgrade` replaces
  files on disk, but a running service can keep serving with the old binary
  until you run `brew services restart memvault`. When `server start` finds
  a *strictly older* server than the calling CLI, it replaces it instead of
  reusing it. A same-or-newer server is adopted as-is, and an unparsable
  version is never a reason to kill a healthy process. The `--auto-port`
  path used by the Homebrew service applies the same
  rule: an older instance is stopped through its verified pid file and the
  service retries the bind, so a launchd upgrade cannot leave an old detached
  server serving while the managed job has already exited.
- **Port auto-relocation**: when 3777 is owned by a foreign process, the
  server moves to the next free port (up to +100) and records it in
  `mcp.port`; `server status`/`dashboard`/the Vite dev proxy all read it
  instead of assuming 3777.
- **First start is instant; the embedding model downloads silently in the
  background** into `<home>/models/` — the server binds its port and the
  dashboard open right away, keyword search works, and semantic/hybrid
  search hot-swaps on automatically once the download finishes (reconnect or
  just search again). Disable the download entirely with
  `MEMVAULT_EMBEDDING_PROVIDER=none`. `MEMVAULT_SERVER_START_TIMEOUT`
  (default 15s) tunes the health-probe wait for CI/scripting.
- **Boot persistence** per platform: Homebrew uses LaunchAgent/systemd via
  `brew services start memvault`; Windows registers a Task Scheduler logon
  task (`MemVault`) by default, opt out with `install.ps1 -SkipAutoStart`;
  the Codex plugin re-ensures the server on every session start, so a reboot
  heals itself the next time you use an agent.

**Key endpoints** (full list in the root README "MCP Server" section):

- `GET /api/memories`, `POST /api/memories` (create): generates an int8 vector
  when an embedder is available; the response contains `"embedded":bool`.
  `PUT /api/memories/{id}` (general partial update — content / priority /
  tags / namespace / layer / skill_trigger / …), `DELETE /api/memories/{id}`
- `POST /api/search`: `mode` = `keyword` (default) / `semantic` / `hybrid`;
  per-hit `search_mode` and `hit_sources` (e.g. `["kw#1","vec#1"]`, matching
  the MCP `search_memory` tool)
- `POST /api/extract`: returns `{ memories, coverage }` where `coverage`
  buckets `input_lines` / `empty_lines` / `extracted_lines` /
  `no_signal_lines` (mutually exclusive, summing to the input line count)
- `GET/POST /api/inbox/*` (review queue)
- `POST /api/dedup`, `POST /api/decay`, `POST /api/promote`
- `GET /api/compliance/session|summary`

**Admin authentication (optional)**: besides per-`agent_id` auth for
`save_memory` / `search` / `session_start`, the management endpoints
(list / delete / edit / review queue / dedup / decay / promote / compliance)
authenticate as a single "admin" agent via headers:

```
X-MemVault-Agent-Id: admin      # optional, defaults to "admin"
X-MemVault-Api-Key: <your-key>
```

If `agents.yaml` has no `api_key` for `admin`, these endpoints stay
unauthenticated (backwards compatible). To enable auth, add:

```yaml
agents:
  - id: admin
    agent_type: general-assistant
    description: "Dashboard / Obsidian management operations"
    api_key: "your-secret-key"
```

The API Key field in Obsidian settings is sent as `X-MemVault-Api-Key`.

**Injection-channel dedup (optional)**: an agent may receive memories through
several channels — the MCP `session_start` tool, transparent injection by
`memvault-proxy`, and the instruction files written by `sync` — causing
duplicates. Set `inject_channel` (`mcp` / `proxy` / `sync`) in `agents.yaml`
to designate the canonical channel for an agent; automatic injection through
the other channels is skipped:

```yaml
agents:
  - id: claude-code
    agent_type: coding-assistant
    inject_channel: proxy   # only proxy transparent-injects for this agent
    inject_rules:
      max_memories: 8
      token_budget: 1500
      priority_order: ["MUST", "REFERENCE"]
      namespace_filter: ["global", "project:*"]
```

Omitting `inject_channel` leaves all channels unrestricted (default, fully
backwards compatible).

---

## 3. Web Dashboard (optional)

With `memvault-cli` and `memvault-mcp` installed, run `memvault-cli dashboard`
to open the embedded UI. This starts the local backend if needed and requires
no Node.js installation. Use **Review** for pending drafts and **Learning** for
[reviewed project rules](../README.md#reviewed-learning).

### 3.1 Prerequisites for source builds

| Dependency | Version | Notes |
|------------|---------|-------|
| Node.js | 22.12+ on Node 22, Node 24.x or ≥26 | supported by the locked Vite and Vitest versions |

> The backend is still `memvault-mcp`, built with Rust per §1. The Web
> Dashboard is a purely static frontend — no desktop shell, no packaging /
> signing / notarization per platform.

### 3.2 Development mode

Start the REST backend first:

```bash
cargo build --release -p memvault-mcp
./target/release/memvault-mcp --db ~/.memvault/data.db --transport http --port 3777
```

Then the frontend dev server (it proxies `/api`, `/health`, `/metrics` to
`127.0.0.1:3777`):

```bash
cd dashboard
npm install
npm run dev             # open http://localhost:1420
```

### 3.3 Production: let the backend host the frontend

Build the static bundle and serve it from the REST port via `--serve-web`
(same origin, no CORS):

```bash
(cd dashboard && npm ci && npm run build)     # output: dashboard/dist/
./target/release/memvault-mcp --db ~/.memvault/data.db \
  --transport http --port 3777 --serve-web ./dashboard/dist
```

Open `http://127.0.0.1:3777`. The GitHub Release asset
`memvault-dashboard-<version>.tar.gz` is exactly the packaged `dist/` — unpack
it and pass the directory to `--serve-web`.

---

## 4. Obsidian plugin

> **Prerequisite**: the plugin talks REST, so start
> `memvault-mcp --transport http` first (see §2.6).

### 4.1 Install from the community directory

The plugin is listed: in Obsidian's community-plugin browser, search for
`MemVault` and install it.

### 4.2 Install via BRAT (fastest tracking of new releases)

1. Install `BRAT` from the community plugins
2. BRAT Settings → Add Beta Plugin → enter the repo URL and version
3. Enable the `MemVault` plugin

### 4.3 Install from source

```bash
cd obsidian-plugin
npm install
npm run build
mkdir -p <your-vault>/.obsidian/plugins/memvault
cp main.js manifest.json styles.css <your-vault>/.obsidian/plugins/memvault/
```

### 4.4 Verify

Obsidian Settings → Community plugins → enable `MemVault` → a sidebar icon
appears.

### 4.5 Common commands

- **Command palette** (⌘/Ctrl+P, type `MemVault:`): Open memory panel, Search
  memories, Search and insert memory, Save selection as memory, Save selection
  as MUST rule, Extract memories from selection, Mark memory as read, Sync
  memories to vault
- **Sidebar panel** (Memories): browse the memory list, supports delete
- **Management operations** (review inbox / approve / reject / supersede /
  edit / stats / export / import / backup / checkpoints / dedup / decay /
  promote) live in the Web Dashboard and CLI — the Obsidian plugin does not
  duplicate them

---

## 5. Upgrade & uninstall

### 5.1 Upgrade

```bash
# From source
cd memvault && git pull && cargo build --release
# From crates.io
cargo install memvault-cli --locked --force
cargo install memvault-mcp --locked --force
# Docker
docker pull ghcr.io/dreamor/memvault:latest
# Homebrew
brew upgrade dreamor/tap/memvault
# If you run MemVault as a Homebrew service, load the new binary:
brew services restart memvault
```

Run `memvault-cli backup` before upgrading; afterwards `memvault-cli list`
should read your data normally.

> **Pick one install channel.** Homebrew, `cargo install`, `scripts/install.sh`
> and manual copies each put a `memvault-cli` on `PATH`; whichever resolves
> first wins, so a stale copy can silently shadow the upgrade (and two versions
> sharing one `data.db` is worse). Audit and clean up with
> [`TROUBLESHOOTING.md` §5.3](TROUBLESHOOTING.md#53-multiple-installs-shadow-each-other).
>
> The hooks now say so when the resolved binary fails (one stderr line naming
> the binary and its exit code), instead of skipping injection silently.

### 5.2 Uninstall

```bash
# Binary installs
cargo uninstall memvault-cli memvault-mcp
rm -rf ~/.memvault        # data
rm ~/.local/bin/memvault-{cli,mcp}

# Docker
docker rm -f memvault
docker volume rm memvault-data
```

Uninstall the Obsidian plugin from Obsidian's plugin panel.

---

## 6. Layered memories: L0–L3, promote, skills, proxy extraction

### 6.1 Layered memories (MemoryLayer)

Memories carry four layers:

| Layer | Meaning | Auto-assigned to |
|-------|---------|------------------|
| L3 | core persona | MUST-priority memories |
| L2 | scenario summaries | REFERENCE memories |
| L1 | atomic facts | BACKGROUND memories / extraction output |
| L0 | raw archive | source memories after promote |

```bash
# Save with an explicit layer
memvault-cli save --content "User prefers Python" --priority MUST --layer L3

# list shows the layer
memvault-cli list
# [Must|L3] mem_xxx — User prefers Python
```

### 6.2 Promote pipeline

Condenses low-layer memories upward:

```bash
# Run promote (L1→L2, L2→L3)
memvault-cli promote

# Custom thresholds (default: 3 L1 memories merge into L2, 2 L2 promote to L3)
memvault-cli promote --min-l1 5 --min-l2 3
```

### 6.3 Structured skills

Skill-type memories carry trigger/steps/verification:

```bash
memvault-cli save --content "Deployment procedure" --type skill \
  --skill-trigger "deploy,release,ship" \
  --skill-steps "build,test,push,verify" \
  --skill-verification "health check passes"
```

MCP tool call:

```json
{
  "tool": "save_memory",
  "arguments": {
    "content": "Deployment procedure",
    "type": "skill",
    "skill_trigger": "deploy",
    "skill_steps": ["build", "test", "push"],
    "skill_verification": "health check passes"
  }
}
```

### 6.4 Proxy extraction loop

The MCP Proxy exposes `notify_response`; call it after each agent turn to
auto-extract memories into the review inbox:

```json
{
  "tool": "notify_response",
  "arguments": {
    "response_text": "Noted, you prefer the FastAPI framework",
    "agent_id": "claude-code"
  }
}
```

Extraction policy:

- whitelist: only `preference` / `fact` / `skill` types are extracted
- confidence threshold: ≥ 0.6
- per-call cap: 5 memories
- saved with `human_reviewed=false` (awaiting inbox review)

### 6.5 Tiered injection

`session_start` uses a tiered injection strategy:

- MUST memories: injected verbatim (unchanged)
- REFERENCE memories: full text within the token budget; beyond it, summaries
- closing hint: "N more related memories are available via search_memory"

---

## 7. Storage backends (sqlite vs markdown)

Default: `sqlite` — one `data.db` is the single source of truth, and
`memvault-cli sync` *projects* it to instruction files (unchanged).

Alternative: `markdown` — a directory of human/git/Obsidian-editable `{id}.md`
files **is** the source of truth, with an internal `.memvault-cache.db` kept
consistent by `memvault-cli reindex`. Full design:
[`docs/DESIGN.md` §8.3](DESIGN.md#83-storage-backends-and-consistency).

```bash
# One-time migration sqlite -> markdown (carries embeddings over)
memvault-cli migrate-to-markdown --dir ~/.memvault/markdown

# Select it (env file or process env); the directory is required
export MEMVAULT_STORAGE_BACKEND=markdown
export MEMVAULT_MARKDOWN_DIR=~/.memvault/markdown

# Default for a local single-user vault: hand-edited trust frontmatter is
# authoritative (including human_reviewed / ai_generated / priority).
# For a shared/synced vault or low-trust writer, use quarantine instead:
# export MEMVAULT_MARKDOWN_TRUST_MODE=quarantine

# Reconcile hand-edits / git checkouts / Obsidian changes (--watch polls)
memvault-cli reindex
memvault-cli reindex --watch
```

- Every binary also accepts `--markdown-dir <dir>` (`memvault-cli` /
  `memvault-mcp` / `memvault-proxy`).
- **Trust boundary.** The default `MEMVAULT_MARKDOWN_TRUST_MODE=owned` treats a
  file you can edit as your own action: its `human_reviewed`, `ai_generated`,
  `identity_verified`, priority and visibility all win. Anyone who can write the
  directory can therefore influence future session injection. Use
  `quarantine` for a shared/synced vault: new files start unreviewed, priority
  is capped at REFERENCE, `layer` is pinned to L1, authority tags and forged
  ranking/freshness metadata are stripped, `shared` visibility is downgraded to
  `scoped`, and existing rows cannot be escalated. Symlinked `.md` entries are
  skipped rather than followed. Unknown mode values fail closed to `quarantine`.
- **Cold-start imports are second-hand bytes.** `import-agent` and the REST
  import endpoint keep unapproved candidates unreviewed and untrusted even when
  the source file says `ai_generated: false`; only the CLI's explicit
  `--approve` vouches for them. JSON import and `migrate-to-markdown` remain
  operator-trusted paths.
- **Keep `.memvault-forgotten.json`.** The durable tombstone in the vault
  prevents a stale file/git-checkout/sync copy from resurrecting a permanently
  forgotten id. It is not a disposable cache: include it in backups. Forgotten
  ids cannot be reused.
- `backup` / `checkpoints` / `restore` are **sqlite-only** and fail with a clear
  error on the markdown backend.
- A crash may leave `{dir}/.memvault.lock` behind — remove it manually before the
  next run.

---

## 8. Troubleshooting

See [`docs/TROUBLESHOOTING.md`](TROUBLESHOOTING.md). Quick coverage:

| Symptom | Section |
|---------|---------|
| `failed to bind` | §1.1 port / permissions |
| `OPENAI_API_KEY invalid` | §2 embedding |
| MCP server unreachable, but the binary runs | §2.1 stdio config path |

---

## 9. Agent plugin integrations

`memvault-cli agents install` now covers all maintained hosts listed in
§1.6.2, including the native plugin/hook installers below and the Tier 2/3
hosts in [integrations/README.md](../integrations/README.md). The notes here
remain the source of truth for each host's capabilities and manual steps.

Beyond the generic MCP configs above, one-command native plugins exist for:

- **Claude Code** (recommended, full-featured): run
  `/plugin marketplace add dreamor/memvault`, then
  `/plugin install memvault@memvault` (two separate commands). A SessionStart
  hook auto-injects memories; `MEMVAULT_HOOK_EXTRACT=1` turns on
  end-of-session auto-extraction (drafts go to the Review Inbox) — this does
  **not** extract on every Stop: extraction runs only when the session
  accumulated friction signals (repeated tool errors/retries, rejected tool
  calls, correction/interruption wording) up to
  `MEMVAULT_HOOK_EXTRACT_MIN_FRICTION` (default `1`); long friction-free
  sessions are quietly skipped. Set it to `0` to disable the gate and extract
  every time. The plugin also ships skills (recall / save / review / sync) and
  the `/memvault-review`, `/memvault-save`, `/memvault-sync`, `/memvault-doctor` commands.
  Environment variables: `MEMVAULT_AGENT_ID` (host-aware default — `codex`
  under Codex, else `claude-code`; the id needs a profile in
  `~/.memvault/agents.yaml`, or it falls back to `default` and project-scoped
  memories are not injected), `MEMVAULT_HTTP_URL`
  (default `http://127.0.0.1:3777`), `MEMVAULT_API_KEY` (required by the REST
  fallback when that agent has a key registered in `agents.yaml`),
  `MEMVAULT_BIN` (explicit path to `~/.memvault/bin/memvault-cli` when it is
  not on PATH; the auto-started REST backend accepts it only when the file name
  is exactly `memvault-mcp`). On failure the hooks print one diagnostic line to stderr
  instead of failing silently.
- **OpenCode**: merge the `integrations/opencode/opencode.json` template into
  your project `opencode.json`. OpenCode 2.x requires `plugins` (plural) and a
  plugin **directory**; point it at the absolute path of
  `integrations/opencode/plugins/memvault/`. A single `.mjs` path is ignored
  by OpenCode 2.x. `memvault-cli agents install` writes the V2 directory and
  `mcp.servers` shape for you; if an older install left a legacy singular
  `plugin` key, it is inert under V2 and should be deleted manually.
- **Codex**: `codex plugin marketplace add dreamor/memvault`, then install
  `memvault@memvault` from the plugin browser (or enable it in the project
  `.codex/config.toml`). This installs the same plugin Claude Code uses. The
  portable root `plugin.json` declares `extensions.com.openai.hooks =
  "./hooks/hooks.json"` explicitly, because Codex suppresses default hook-file
  discovery whenever a plugin-root manifest exists. The `.codex-plugin` and
  `.claude-plugin` manifests remain compatibility layers for older Codex and
  Claude Code releases. Hook commands prefer Codex's `${PLUGIN_ROOT}` and fall
  back to `${CLAUDE_PLUGIN_ROOT}`. The hooks detect Codex and default to the
  `codex` agent id (add the matching `codex` profile from
  `agents.example.yaml` to `~/.memvault/agents.yaml`).
  Codex also requires a one-time hook approval: the `SessionStart`/`Stop`/
  `SessionEnd` entries appear in `/hooks` and do nothing until trusted (trust
  is pinned to the script hashes, so a hook edit asks again). `SessionEnd`
  runs `memvault-cli compliance-enqueue`, which only writes a durable job;
  the REST server's background worker then judges the rows the session
  opened (followed/violated when an LLM extractor is configured, otherwise
  `unknown` rather than left pending). This keeps the hook inside Codex's
  three-second `SessionEnd` cap (`MEMVAULT_HOOK_COMPLIANCE=0` disables it).
  After the CLI is upgraded, `SessionStart` also self-heals a stale Codex plugin
  cache by queuing an idempotent marketplace refresh in the background; the
  current session keeps its loaded bundle and the next session gets the new one
  (`MEMVAULT_HOOK_PLUGIN_UPGRADE=0` opts out).
  The `Stop` hooks score the
  rollout's own rows (`function_call` / `function_call_output`), so a Codex
  session still has to show friction — a failed command reported as
  `Process exited with code N` (N≠0), a declined spawn
  (`exec_command failed: … Rejected(…)`), or a correction in a later human
  turn — before anything is extracted; a friction-free session is skipped by
  design, exactly as on Claude Code. Details plus a manual
  pre-plugin fallback: `integrations/codex/README.md`.
- **Gemini CLI**: `gemini extensions install https://github.com/dreamor/memvault`.
  The extension manifest now launches its bundled `memvault-mcp-launcher`
  through `${extensionPath}`, so the extension does not depend on the host's
  login-shell `PATH`.
- **Antigravity**: `agy plugin install https://github.com/dreamor/memvault`,
  then `agy plugin enable memvault`. This is a native Antigravity plugin
  (`.antigravity-plugin/plugin.json`, root `mcp_config.json`, and
  `rules/AGENTS.md`), not a Gemini extension; `agy plugin import gemini` can
  migrate an older Gemini extension. Antigravity ignores a repository-root
  `AGENTS.md` — only the plugin's `rules/` directory is loaded. Because
  `${PLUGIN_ROOT}` is not expanded in `command`, `mcp_config.json` launches the
  bundled launcher through `sh`; Windows needs a POSIX shell (for example Git
  Bash) or a `MEMVAULT_MCP_BIN`-based wrapper.
- **QwenWork (千问办公)**: `memvault-cli agents install` copies the native plugin
  tree to `~/.qwenworkcn/plugins-custom/memvault` and merges the host lifecycle
  hooks. Only the connector toggle is manual; the plugin's `.mcp.json` supplies
  the MCP server. See §2.3.1 and
  [`integrations/qwenwork/README.md`](../integrations/qwenwork/README.md).
- **Hermes Agent**: `hermes plugins install
  dreamor/memvault/integrations/hermes --force --enable`. This is a native
  Python plugin, not an MCP process: `pre_llm_call` recalls once per session
  and `on_session_end` extraction is opt-in with `MEMVAULT_HOOK_EXTRACT=1`.
  It calls the local REST backend (`http://127.0.0.1:3777` by default). See
  [AGENT-INSTALL.md §3](AGENT-INSTALL.md#3-register-this-host-as-an-mcp-client)
  and [`integrations/hermes/README.md`](../integrations/hermes/README.md).
- **DeepSeek Harness (dsh)**: `dsh plugin --profile <name> add
  @dreamor/dsh-memvault`. The package declares `dsh.bundle.patch` and ships a
  `cordis.patch.yml` with the required `insert:` form. See §2.5 above for the
  zero-code MCP route and the deep-integration plugin.
- **Cursor / Cline / Continue / Zed / JetBrains / VS Code / Claude Desktop**:
  paste the matching snippet from `integrations/mcp-clients/`. Each engine
  distinguishes identity via `MEMVAULT_AGENT_ID` while sharing the same memory
  store. VS Code Copilot uses workspace-root `.mcp.json`, not the deprecated
  `.vscode/mcp.json`.
- **Devin**: `memvault-cli agents install` writes `.devin/mcp_config.json` and
  `.devin/rules/memvault.md` for Devin CLI / Devin Local. Devin Cloud needs a
  reachable tunnel/LAN/public URL. Windsurf is now part of Devin Desktop, so it
  uses the Devin configuration rather than a separate snippet.

The remaining maintained hosts — Qoder, Obsidian, Grok Build, pi, OpenClaw and
Swival — are covered by `memvault-cli agents install`; their host-specific
capabilities and manual steps are listed in
[`integrations/README.md`](../integrations/README.md). Obsidian also has the
dedicated install section in §4.
