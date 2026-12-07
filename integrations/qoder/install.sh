#!/bin/sh
# Install MemVault's host hooks into Qoder.
#
# Qoder discovers plugin-level hooks from <plugin-root>/hooks/hooks.json, and
# this repo's plugin root is the repository root — which is also Grok Build's
# plugin root. Shipping a repo-root hooks/hooks.json would therefore activate
# MemVault's Stop/SessionEnd hooks for Grok as well, so the Qoder lifecycle is
# registered as *host* hooks in ~/.qoder/settings.json instead (the same shape
# third-party Qoder integrations use). This script
#
#   1. copies the hook scripts to a stable path (~/.memvault/hooks) so the
#      registration survives plugin-cache refreshes, and
#   2. merges one idempotent hook group per event into the settings file,
#      leaving every other hook untouched (a .bak copy is written first).
#
# The MCP server, skills and commands come from .qoder-plugin/plugin.json and
# need no step here. The script prints what to check afterwards.
#
# Usage:
#   sh integrations/qoder/install.sh [path-to-plugins/memvault/hooks]
#
# Environment:
#   MEMVAULT_HOME     MemVault home (default ~/.memvault)
#   QODER_SETTINGS    settings file to patch (default ~/.qoder/settings.json)
#
# Requires python3 (used for the JSON merge; preinstalled on macOS).

set -u

MEMVAULT_HOME=${MEMVAULT_HOME:-${HOME:-/root}/.memvault}
QODER_SETTINGS=${QODER_SETTINGS:-${HOME:-/root}/.qoder/settings.json}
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
    printf '[memvault] python3 is required to merge %s\n' "$QODER_SETTINGS" >&2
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

if [ -f "$QODER_SETTINGS" ]; then
    cp "$QODER_SETTINGS" "$QODER_SETTINGS.memvault.bak" || exit 1
    printf '[memvault] backed up %s -> %s.memvault.bak\n' \
        "$QODER_SETTINGS" "$QODER_SETTINGS"
fi

python3 - "$QODER_SETTINGS" "$HOOKS_DST" <<'PY' || exit 1
import json
import os
import sys

settings_path, hooks_dir = sys.argv[1], sys.argv[2]

# Matchers mirror what Qoder's own integrations register: SessionStart is
# dispatched per source (`SessionStart:startup` in Qoder's hook telemetry), so
# the source list must be named; Stop and SessionEnd accept `*`. The hook
# entry keys stay inside the set Qoder accepts — type/command/timeout plus a
# `_`-prefixed ownership marker, which is how an idempotent re-run finds and
# replaces its own group without touching anyone else's.
HOOKS = {
    "SessionStart": (
        "startup|resume|compact",
        [("session-start.sh", 10), ("ensure-server.sh", 10)],
    ),
    "Stop": (
        "*",
        [("session-extract.sh", 15), ("session-outcome.sh", 15)],
    ),
    "SessionEnd": (
        "*",
        [("session-compliance-end.sh", 10)],
    ),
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

for event, (matcher, scripts) in HOOKS.items():
    groups = hooks.get(event)
    if not isinstance(groups, list):
        groups = []
    kept = [g for g in groups if not (isinstance(g, dict) and is_ours(g))]
    kept.append({
        "matcher": matcher,
        "hooks": [hook(script, timeout) for script, timeout in scripts],
    })
    hooks[event] = kept

with open(settings_path, "w", encoding="utf-8") as fh:
    json.dump(settings, fh, indent=2, ensure_ascii=False)
    fh.write("\n")

print(f"[memvault] merged MemVault host hooks into {settings_path}")
PY

cat <<'SNIPPET'

[memvault] Done. What is NOT covered by this script:

1. MCP server, skills and commands come from .qoder-plugin/plugin.json. Install
   the repository as a Qoder plugin (or point Qoder at your clone) and enable
   the `memvault` connector in the plugin detail page; the launcher resolves
   memvault-mcp from PATH, ~/.memvault/bin or MEMVAULT_MCP_BIN.
2. Identity is `qoder`, detected from the hook payload. Set MEMVAULT_AGENT_ID
   only to override it.
3. Extraction and outcome inference stay off until you opt in with
   MEMVAULT_HOOK_EXTRACT=1 / MEMVAULT_HOOK_OUTCOME=1.

Then start a new Qoder session. If recall does not appear, run
`memvault-cli doctor` — a SessionStart hook that cannot reach the CLI or the
REST backend prints one warning on stderr instead of failing silently.
SNIPPET
