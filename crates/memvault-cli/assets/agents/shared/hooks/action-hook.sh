#!/bin/sh
# Claude-only adapter. Never persist tool payloads or print them in diagnostics.
[ "${MEMVAULT_HOOK_ACTION_EVIDENCE:-0}" = 1 ] || exit 0
. "$(dirname "$0")/lib.sh"
bin=$(mv_find_cli 2>/dev/null) || exit 0
"$bin" action-hook --agent-id "${MEMVAULT_AGENT_ID:-claude-code}" --hook-input - >/dev/null 2>&1 || :
exit 0
