#!/bin/sh
# Install MemVault's host hooks into QwenWork (千问办公).
#
# QwenWork's plugin-level hooks only cover PreToolUse/PostToolUse on the
# opencode engine, so recall/extraction/compliance have to be registered as
# *host* hooks in ~/.qwenworkcn/settings.json. This script
#
#   1. copies the hook scripts to a stable path (~/.memvault/hooks) so the
#      registration survives plugin-cache refreshes, and
#   2. merges one idempotent hook group per event into the settings file,
#      leaving every other hook untouched (a .bak copy is written first).
#
# The MCP server is NOT installed here: it ships in the native plugin
# (integrations/qwenwork/plugin/.mcp.json) and needs a connector toggle in the
# UI, and QwenWork refuses to let an agent register a stdio MCP server. The
# script prints both the plugin install step and the manual fallback snippet.
#
# Usage:
#   sh integrations/qwenwork/install.sh [path-to-plugins/memvault/hooks]
#
# Environment:
#   MEMVAULT_HOME       MemVault home (default ~/.memvault)
#   QWENWORK_SETTINGS   settings file to patch (default ~/.qwenworkcn/settings.json)
#
# Requires python3 (used for the JSON merge; preinstalled on macOS).

set -u

MEMVAULT_HOME=${MEMVAULT_HOME:-${HOME:-/root}/.memvault}
QWENWORK_SETTINGS=${QWENWORK_SETTINGS:-${HOME:-/root}/.qwenworkcn/settings.json}
HOOKS_DST="$MEMVAULT_HOME/hooks"

here=$(cd "$(dirname "$0")" && pwd) || exit 1
src=${1:-}
if [ -z "$src" ]; then
    for candidate in "$here/../../plugins/memvault/hooks" "$MEMVAULT_HOME/hooks"; do
        if [ -f "$candidate/lib.sh" ]; then
            src=$candidate
            break
        fi
    done
fi
if [ -z "$src" ] || [ ! -f "$src/lib.sh" ]; then
    printf 'usage: sh %s <path-to-plugins/memvault/hooks>\n' "$0" >&2
    exit 1
fi

command -v python3 >/dev/null 2>&1 || {
    printf '[memvault] python3 is required to merge %s\n' "$QWENWORK_SETTINGS" >&2
    exit 1
}

mkdir -p "$HOOKS_DST" || exit 1
for script in lib.sh session-start.sh ensure-server.sh session-extract.sh \
    session-outcome.sh session-compliance-end.sh; do
    [ -f "$src/$script" ] || {
        printf '[memvault] missing hook script: %s\n' "$src/$script" >&2
        exit 1
    }
    cp "$src/$script" "$HOOKS_DST/$script" || exit 1
done
printf '[memvault] hooks installed to %s\n' "$HOOKS_DST"

if [ -f "$QWENWORK_SETTINGS" ]; then
    cp "$QWENWORK_SETTINGS" "$QWENWORK_SETTINGS.memvault.bak" || exit 1
    printf '[memvault] backed up %s -> %s.memvault.bak\n' \
        "$QWENWORK_SETTINGS" "$QWENWORK_SETTINGS"
fi

python3 - "$QWENWORK_SETTINGS" "$HOOKS_DST" <<'PY' || exit 1
import json
import os
import sys

settings_path, hooks_dir = sys.argv[1], sys.argv[2]

# QwenWork's host-hook field whitelist is type/command/timeout/async/shell plus
# `_`-prefixed keys, so `statusMessage` must not appear here. No matcher: an
# absent matcher matches every source, and QwenWork's session.started sources
# are not documented.
HOOKS = {
    "SessionStart": [
        ("session-start.sh", 10),
        ("ensure-server.sh", 10),
    ],
    "Stop": [
        ("session-extract.sh", 15),
        ("session-outcome.sh", 15),
    ],
    "SessionEnd": [
        ("session-compliance-end.sh", 10),
    ],
}


def hook(script: str, timeout: int) -> dict:
    return {
        "type": "command",
        "command": f"sh {os.path.join(hooks_dir, script)}",
        "timeout": timeout,
        "_memvault": True,
    }


def is_ours(group: dict) -> bool:
    hooks = group.get("hooks") or []
    return bool(hooks) and all(h.get("_memvault") for h in hooks)


settings = {}
if os.path.isfile(settings_path):
    with open(settings_path, encoding="utf-8") as fh:
        settings = json.load(fh)
    if not isinstance(settings, dict):
        raise SystemExit(f"{settings_path} is not a JSON object")

hooks = settings.setdefault("hooks", {})
if not isinstance(hooks, dict):
    raise SystemExit(f"{settings_path}: `hooks` is not a JSON object")

for event, scripts in HOOKS.items():
    groups = hooks.get(event)
    if not isinstance(groups, list):
        groups = []
    kept = [g for g in groups if not (isinstance(g, dict) and is_ours(g))]
    kept.append({"hooks": [hook(script, timeout) for script, timeout in scripts]})
    hooks[event] = kept

with open(settings_path, "w", encoding="utf-8") as fh:
    json.dump(settings, fh, indent=2, ensure_ascii=False)
    fh.write("\n")

print(f"[memvault] merged MemVault host hooks into {settings_path}")
PY

cat <<'SNIPPET'

[memvault] Host hooks are in place. They cover the lifecycle on the opencode
engine; the qwencode engine takes lifecycle hooks from the plugin instead.

Next: install the plugin, which carries the MCP server, the 4 skills and the
4 commands.

  cp -R integrations/qwenwork/plugin ~/.qwenworkcn/plugins-custom/memvault

Then switch the `memvault` connector on in 设置 → 专家套件 → MemVault → 连接器
(there is no agent-reachable API for that toggle) and start a new session.

Without the plugin, register the MCP server by hand under 连接器 → 自定义 MCP
(or use integrations/mcp-clients/qwenwork.json):

{
  "mcpServers": {
    "memvault": {
      "command": "memvault-mcp",
      "args": ["--transport", "stdio"],
      "env": { "MEMVAULT_AGENT_ID": "qwenwork" }
    }
  }
}

Extraction and outcome inference stay off until you opt in with
MEMVAULT_HOOK_EXTRACT=1 / MEMVAULT_HOOK_OUTCOME=1.
SNIPPET
