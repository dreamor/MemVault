#!/bin/sh
# Self-tests for the MemVault hook scripts (plugins/memvault/hooks/*.sh).
#
# A stub CLI records invocations and replays canned output, so the hook's
# control flow is exercised without a database. python3 (preinstalled on CI
# runners) validates JSON shapes. Exits non-zero when any check fails.
#
# Usage: sh plugins/memvault/tests/run-tests.sh
set -u

HERE=$(cd "$(dirname "$0")" && pwd)
HOOKS="$HERE/../hooks"
FIXTURES="$HERE/fixtures"
PLUGIN_VERSION=$(awk -F'"' '/"version"[[:space:]]*:/ { print $4; exit }' \
    "$HERE/../.claude-plugin/plugin.json")

TMP=$(mktemp -d "${TMPDIR:-/tmp}/memvault-hook-tests-XXXXXX") || exit 1
trap 'rm -rf "$TMP"' EXIT
export TMPDIR="$TMP"

PASS=0
FAIL=0
SKIP=0
ok() { PASS=$((PASS + 1)); printf 'ok - %s\n' "$1"; }
fail() { FAIL=$((FAIL + 1)); printf 'not ok - %s\n' "$1"; }
skip() { SKIP=$((SKIP + 1)); printf 'ok - %s # SKIP: %s\n' "$1" "$2"; }

check_valid_json() { # $1 file, $2 description
    python3 - "$1" "$2" <<'PYEOF'
import json, sys
path, what = sys.argv[1], sys.argv[2]
with open(path, encoding="utf-8") as fh:
    data = json.load(fh)
assert data["hookSpecificOutput"]["hookEventName"] == "SessionStart", what
print("ok - %s" % what)
PYEOF
}

# Stub MemVault CLI: logs argv, copies the forwarded payload, and either
# emits a canned envelope (STUB_MODE=ok) or fails (STUB_MODE=fail).
export STUB_CALLS="$TMP/stub-calls.log"
export STUB_LAST_PAYLOAD="$TMP/stub-last-payload.json"
: >"$STUB_CALLS"
cat >"$TMP/stub-cli" <<'EOF'
#!/bin/sh
case "${1:-}" in
    --version)
        printf 'memvault %s\n' "${STUB_VERSION:-0.0.0}"
        exit 0
        ;;
esac
printf '%s\n' "$*" >>"$STUB_CALLS"
prev=""
for arg in "$@"; do
    [ "$prev" = "--hook-input" ] && cat "$arg" >"$STUB_LAST_PAYLOAD" 2>/dev/null
    prev="$arg"
done
[ "${STUB_MODE:-ok}" = "ok" ] || exit 3
printf '%s\n' '{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"MUST: stub memory"}}'
EOF
chmod +x "$TMP/stub-cli"

export STUB_VERSION="$PLUGIN_VERSION"
export MEMVAULT_BIN="$TMP/stub-cli"

# Host product env must not leak into the suite: QwenWork exports
# QODER_WORK_INTEGRATION_PRODUCT / QWENWORK_* into every process it spawns, so
# running these tests from inside QwenWork would otherwise label every host
# `qwenwork` and make the payload-detection cases below meaningless. The
# qwenwork cases set the signal explicitly.
unset QODER_WORK_INTEGRATION_PRODUCT QODER_WORK_INTEGRATION_MODE \
    QWENWORK_BASE_URL QWENWORK_RESOURCES_BIN QWENWORK_TOKEN \
    QWENWORK_DISABLE_PERSONAL_BYOK QWENWORK_TLS_EXTRA_CA_REQUIRED

# Isolated environment for "nothing available" scenarios: a minimal PATH with
# the shell utilities the hooks need and a curl stub that always fails, so the
# REST backend counts as unreachable no matter what runs on the test machine.
mkdir -p "$TMP/bin"
for tool in sh cat env mktemp rm date dirname awk; do
    tool_path=$(command -v "$tool" 2>/dev/null)
    if [ -n "$tool_path" ]; then
        ln -s "$tool_path" "$TMP/bin/$tool"
    fi
done
printf '#!/bin/sh\nexit 1\n' >"$TMP/bin/curl"
chmod +x "$TMP/bin/curl"

# 1. SessionStart success path: exactly one valid envelope on stdout, exit 0.
if sh "$HOOKS/session-start.sh" <"$FIXTURES/session-start.json" >"$TMP/out" 2>/dev/null &&
    [ "$(grep -c . "$TMP/out")" -eq 1 ]; then
    if check_valid_json "$TMP/out" "session-start emits one valid envelope"; then :; else
        fail "session-start envelope invalid"
    fi
else
    fail "session-start success path"
fi

# 2. SessionStart CLI failure: falls back to REST (stubbed dead), exits 0 with
#    clean stdout, and leaves exactly one diagnosable warning on stderr — an
#    outage must be visible without MEMVAULT_HOOK_DEBUG=1. Env vars are passed
#    explicitly so inherited test state cannot leak into the scenario.
if env PATH="$TMP/bin" MEMVAULT_BIN="$TMP/stub-cli" STUB_MODE=fail \
    sh "$HOOKS/session-start.sh" <"$FIXTURES/session-start.json" \
    >"$TMP/out" 2>"$TMP/err" && [ ! -s "$TMP/out" ] && [ -s "$TMP/err" ] \
    && grep -q 'rc=3' "$TMP/err"; then
    ok "session-start CLI failure warns with its exit code, stdout stays clean"
else
    fail "session-start CLI failure warns with its exit code, stdout stays clean"
fi

# 2b. REST fallback forwards the keyed agent's API key. The curl stub answers
#     /health and records the actual session request, so this exercises the
#     hook's method, path, and header without a live server.
mkdir -p "$TMP/rest-bin"
for tool in sh cat mktemp rm date dirname awk grep sed head; do
    tool_path=$(command -v "$tool" 2>/dev/null)
    [ -n "$tool_path" ] && ln -s "$tool_path" "$TMP/rest-bin/$tool"
done
export CURL_CALLS="$TMP/curl-calls.log"
: >"$CURL_CALLS"
cat >"$TMP/rest-bin/curl" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$CURL_CALLS"
case " $* " in
    */health*) exit 0 ;;
    */api/session*) printf '%s\n' 'keyed REST context'; exit 0 ;;
esac
exit 1
EOF
chmod +x "$TMP/rest-bin/curl"
if env PATH="$TMP/rest-bin" HOME="$TMP" MEMVAULT_BIN= \
    MEMVAULT_HTTP_URL=http://127.0.0.1:9 MEMVAULT_AGENT_ID=codex \
    MEMVAULT_API_KEY=rest-secret CURL_CALLS="$CURL_CALLS" \
    sh "$HOOKS/session-start.sh" <"$FIXTURES/session-start.json" \
    >"$TMP/out" 2>"$TMP/err" &&
    grep -q 'keyed REST context' "$TMP/out" &&
    grep -q 'X-MemVault-Api-Key: rest-secret' "$CURL_CALLS" &&
    grep -q -- '/api/session?output=plain' "$CURL_CALLS"; then
    ok "session-start REST fallback forwards MEMVAULT_API_KEY"
else
    fail "session-start REST fallback forwards MEMVAULT_API_KEY"
fi

# 3. No CLI, no REST: exit 0, empty stdout, stderr warning (isolated PATH).
if env PATH="$TMP/bin" HOME="$TMP" MEMVAULT_BIN= \
    sh "$HOOKS/session-start.sh" <"$FIXTURES/session-start.json" \
    >"$TMP/out" 2>"$TMP/err" && [ ! -s "$TMP/out" ] && [ -s "$TMP/err" ]; then
    ok "missing runtime warns on stderr, stdout stays clean"
else
    fail "missing runtime warns on stderr, stdout stays clean"
fi

# 3b. ensure-server must strip MEMVAULT_BIN from the `server start` child:
#     the hooks use it to find the CLI, while the CLI resolves it as the MCP
#     binary. Leaking it spawned a CLI wrapper with --transport http.
cat >"$TMP/env-cli" <<EOF
#!/bin/sh
printf '%s' "\${MEMVAULT_BIN-unset}" >"$TMP/ensure-server-env"
exit "\${STUB_EXIT:-0}"
EOF
chmod +x "$TMP/env-cli"
rm -f "$TMP/ensure-server-env"
env PATH="$TMP/bin" HOME="$TMP" MEMVAULT_BIN="$TMP/env-cli" \
    sh "$HOOKS/ensure-server.sh" >"$TMP/out" 2>"$TMP/err"
i=0
while [ ! -s "$TMP/ensure-server-env" ] && [ "$i" -lt 50 ]; do
    sleep 0.1
    i=$((i + 1))
done
if [ "$(cat "$TMP/ensure-server-env" 2>/dev/null)" = "unset" ] && [ ! -s "$TMP/out" ]; then
    ok "ensure-server strips MEMVAULT_BIN from the server-start child"
else
    fail "ensure-server strips MEMVAULT_BIN from the server-start child"
fi

# 3c. A failed background start must leave a diagnosable warning on stderr
#     instead of disappearing into /dev/null.
rm -f "$TMP/err"
env PATH="$TMP/bin" HOME="$TMP" MEMVAULT_BIN="$TMP/env-cli" STUB_EXIT=1 \
    sh "$HOOKS/ensure-server.sh" >"$TMP/out" 2>"$TMP/err"
i=0
while ! grep -q "server start.*failed" "$TMP/err" 2>/dev/null && [ "$i" -lt 50 ]; do
    sleep 0.1
    i=$((i + 1))
done
if grep -q "server start.*failed" "$TMP/err" 2>/dev/null && [ ! -s "$TMP/out" ]; then
    ok "ensure-server reports a failed background start on stderr"
else
    fail "ensure-server reports a failed background start on stderr"
fi

# Save and clear host-level hook opt-ins so the "off by default" tests
# really test the default even when running under an enabled install.
export MEMVAULT_TEST_PREV_HOOK_EXTRACT="${MEMVAULT_HOOK_EXTRACT-}"
export MEMVAULT_TEST_PREV_HOOK_OUTCOME="${MEMVAULT_HOOK_OUTCOME-}"
unset MEMVAULT_HOOK_EXTRACT MEMVAULT_HOOK_OUTCOME

# 4. Extract disabled by default: the stub is never called.
rm -f "$STUB_LAST_PAYLOAD" "$STUB_CALLS"
if sh "$HOOKS/session-extract.sh" </dev/null >/dev/null 2>&1 && [ ! -s "$STUB_CALLS" ]; then
    ok "extract off by default"
else
    fail "extract off by default"
fi

# 5. Extract enabled: payload forwarded intact for the CLI to parse, and an
#    explicit MEMVAULT_AGENT_ID is honored verbatim (deterministic regardless
#    of the host running the tests).
rm -f "$STUB_LAST_PAYLOAD"
sed "s|@TRANSCRIPT_PATH@|$FIXTURES/transcript.jsonl|" \
    "$FIXTURES/stop-payload.json" >"$TMP/stop.json"
if MEMVAULT_AGENT_ID=claude-code MEMVAULT_HOOK_EXTRACT=1 sh "$HOOKS/session-extract.sh" \
    <"$TMP/stop.json" >/dev/null 2>&1 &&
    grep -q -- '--save --agent-id claude-code' "$STUB_CALLS" &&
    grep -q '"transcript_path"' "$STUB_LAST_PAYLOAD" 2>/dev/null; then
    ok "extract forwards Stop payload, --save and explicit --agent-id"
else
    fail "extract forwards Stop payload, --save and explicit --agent-id"
fi

# 6. Host-aware default identity: with no override and Codex's env present the
#    hook must use `codex`, not `claude-code` (project-scoped rules apply only
#    to registered ids — see agents.example.yaml).
: >"$STUB_CALLS"
if env CODEX_SESSION_ID=test-session MEMVAULT_AGENT_ID= MEMVAULT_HOOK_EXTRACT=1 \
    sh "$HOOKS/session-extract.sh" <"$TMP/stop.json" >/dev/null 2>&1 &&
    grep -q -- '--agent-id codex' "$STUB_CALLS"; then
    ok "codex host env selects the codex agent id"
else
    fail "codex host env selects the codex agent id"
fi

# 7. Extract enabled with no CLI at all: exit 0, nothing recorded, warning out.
: >"$STUB_CALLS"
if env PATH="$TMP/bin" HOME="$TMP" MEMVAULT_BIN= MEMVAULT_HOOK_EXTRACT=1 \
    sh "$HOOKS/session-extract.sh" <"$TMP/stop.json" >"$TMP/out" 2>"$TMP/err" &&
    [ ! -s "$STUB_CALLS" ] && [ ! -s "$TMP/out" ] && [ -s "$TMP/err" ]; then
    ok "extract without CLI warns on stderr and records nothing"
else
    fail "extract without CLI warns on stderr and records nothing"
fi

# 8. Extract CLI failure: exit 0, warning on stderr.
: >"$STUB_CALLS"
if env STUB_MODE=fail MEMVAULT_HOOK_EXTRACT=1 \
    sh "$HOOKS/session-extract.sh" <"$TMP/stop.json" >"$TMP/out" 2>"$TMP/err" &&
    [ ! -s "$TMP/out" ] && [ -s "$TMP/err" ] && grep -q 'rc=3' "$TMP/err"; then
    ok "extract failure warns with its exit code"
else
    fail "extract failure warns with its exit code"
fi

# Keep both host-level opt-ins unset until the two default-path tests
# below finish. Then restore the current session's opt-ins.

# 9. Outcome inference disabled by default: the stub is never called.
: >"$STUB_CALLS"
if sh "$HOOKS/session-outcome.sh" </dev/null >/dev/null 2>&1 && [ ! -s "$STUB_CALLS" ]; then
    ok "outcome inference off by default"
else
    fail "outcome inference off by default"
fi

# Restore the host-level opt-ins before the enabled variants.
if [ -n "$MEMVAULT_TEST_PREV_HOOK_EXTRACT" ]; then
    export MEMVAULT_HOOK_EXTRACT="$MEMVAULT_TEST_PREV_HOOK_EXTRACT"
fi
if [ -n "$MEMVAULT_TEST_PREV_HOOK_OUTCOME" ]; then
    export MEMVAULT_HOOK_OUTCOME="$MEMVAULT_TEST_PREV_HOOK_OUTCOME"
fi
unset MEMVAULT_TEST_PREV_HOOK_EXTRACT MEMVAULT_TEST_PREV_HOOK_OUTCOME

# 10. Outcome inference enabled: payload forwarded intact, --infer and an
#     explicit --agent-id are both present (no --save flag — unlike extract,
#     outcome has nothing to gate on review-approval at the hook layer).
rm -f "$STUB_LAST_PAYLOAD"
if MEMVAULT_AGENT_ID=claude-code MEMVAULT_HOOK_OUTCOME=1 sh "$HOOKS/session-outcome.sh" \
    <"$TMP/stop.json" >/dev/null 2>&1 &&
    grep -q -- '--infer --hook-input .* --agent-id claude-code' "$STUB_CALLS" &&
    grep -q '"transcript_path"' "$STUB_LAST_PAYLOAD" 2>/dev/null; then
    ok "outcome inference forwards Stop payload, --infer and explicit --agent-id"
else
    fail "outcome inference forwards Stop payload, --infer and explicit --agent-id"
fi

# 11. Outcome inference enabled with no CLI at all: exit 0, nothing recorded,
#     warning out.
: >"$STUB_CALLS"
if env PATH="$TMP/bin" HOME="$TMP" MEMVAULT_BIN= MEMVAULT_HOOK_OUTCOME=1 \
    sh "$HOOKS/session-outcome.sh" <"$TMP/stop.json" >"$TMP/out" 2>"$TMP/err" &&
    [ ! -s "$STUB_CALLS" ] && [ ! -s "$TMP/out" ] && [ -s "$TMP/err" ]; then
    ok "outcome inference without CLI warns on stderr and records nothing"
else
    fail "outcome inference without CLI warns on stderr and records nothing"
fi

# 12. Outcome inference CLI failure: exit 0, warning on stderr with the rc.
: >"$STUB_CALLS"
if env STUB_MODE=fail MEMVAULT_HOOK_OUTCOME=1 \
    sh "$HOOKS/session-outcome.sh" <"$TMP/stop.json" >"$TMP/out" 2>"$TMP/err" &&
    [ ! -s "$TMP/out" ] && [ -s "$TMP/err" ] && grep -q 'rc=3' "$TMP/err"; then
    ok "outcome inference failure warns with its exit code"
else
    fail "outcome inference failure warns with its exit code"
fi

# 13. Payload-only host detection. Codex Desktop runs plugin hooks without
#     CODEX_* in the subprocess environment, so the payload is the only host
#     signal there — and it is what decides whose memory a session is filed
#     under. Exercised through the real hook call site (session-extract.sh),
#     with CODEX_* stripped so this test cannot pass by inheriting them from a
#     Codex-run test harness.
detect_fixture_agent() { # $1 = payload fixture -> prints the --agent-id used
    : >"$STUB_CALLS"
    env -u CODEX_HOME -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
        MEMVAULT_AGENT_ID= MEMVAULT_HOOK_EXTRACT=1 \
        sh "$HOOKS/session-extract.sh" <"$1" >/dev/null 2>&1 || true
    sed -n 's/.*--agent-id \([^ ][^ ]*\).*/\1/p' "$STUB_CALLS" | head -1
}
while read -r fixture expected; do
    [ -n "$fixture" ] || continue
    got=$(detect_fixture_agent "$FIXTURES/$fixture")
    if [ "$got" = "$expected" ]; then
        ok "payload-only host detection: $fixture -> $expected"
    else
        fail "payload-only host detection: $fixture -> $expected (got ${got:-none})"
    fi
done <<'CASES'
codex-stop.json codex
codex-session-start.json codex
claude-code-stop.json claude-code
claude-code-prompt.json claude-code
qwenwork-stop.json qwenwork
qwenwork-session-start.json qwenwork
qoder-stop.json qoder
qoder-session-start.json qoder
CASES

# 13b. QwenWork's envelope carries `model` + `permission_mode`, which is the
#      Codex signal — so a QwenWork payload must still resolve to `qwenwork`
#      and never to `codex`.
: >"$STUB_CALLS"
if env -u CODEX_HOME -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= MEMVAULT_HOOK_EXTRACT=1 \
    sh "$HOOKS/session-extract.sh" <"$FIXTURES/qwenwork-stop.json" >/dev/null 2>&1 &&
    grep -q -- '--agent-id qwenwork' "$STUB_CALLS" &&
    ! grep -q -- '--agent-id codex' "$STUB_CALLS"; then
    ok "qwenwork payload is never mistaken for codex"
else
    fail "qwenwork payload is never mistaken for codex"
fi

# 13c. QwenWork exports its product env into host hooks, which outranks the
#      payload — the same precedence Codex's CODEX_* has.
: >"$STUB_CALLS"
if env QODER_WORK_INTEGRATION_PRODUCT=qwenworkcn \
    MEMVAULT_AGENT_ID= MEMVAULT_HOOK_EXTRACT=1 \
    sh "$HOOKS/session-extract.sh" <"$FIXTURES/claude-code-stop.json" >/dev/null 2>&1 &&
    grep -q -- '--agent-id qwenwork' "$STUB_CALLS"; then
    ok "qwenwork host env selects the qwenwork agent id"
else
    fail "qwenwork host env selects the qwenwork agent id"
fi

# 13d. Qoder's envelope carries `permission_mode`, and any event that also
#      carries `model` would satisfy the Codex fingerprint — so a Qoder payload
#      must resolve to `qoder` and never to `codex`. Built inline because no
#      captured Qoder payload has carried `model` yet; this guards the day one
#      does.
printf '%s\n' '{"session_id":"s","transcript_path":"/Users/x/.qoder/projects/p/s.jsonl","cwd":"/x","hook_event_name":"Stop","workspace_dirs":["/x"],"permission_mode":"default","model":"qoder-model"}' \
    >"$TMP/qoder-with-model.json"
: >"$STUB_CALLS"
if env -u CODEX_HOME -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= MEMVAULT_HOOK_EXTRACT=1 \
    sh "$HOOKS/session-extract.sh" <"$TMP/qoder-with-model.json" >/dev/null 2>&1 &&
    grep -q -- '--agent-id qoder' "$STUB_CALLS" &&
    ! grep -q -- '--agent-id codex' "$STUB_CALLS"; then
    ok "qoder payload with model is never mistaken for codex"
else
    fail "qoder payload with model is never mistaken for codex"
fi

# 13e. Qoder detection is payload-only: QwenWork exports QODER_* variables into
#      its own host hooks, so a QODER_-prefixed env signal would risk filing a
#      QwenWork session as `qoder`. Qoder env alone must not select `qoder`.
: >"$STUB_CALLS"
if env QODER_PROJECT_DIR=/x QODER_HOME=/x QODER_PLUGIN_ROOT=/x \
    MEMVAULT_AGENT_ID= MEMVAULT_HOOK_EXTRACT=1 \
    sh "$HOOKS/session-extract.sh" <"$FIXTURES/claude-code-stop.json" >/dev/null 2>&1 &&
    ! grep -q -- '--agent-id qoder' "$STUB_CALLS"; then
    ok "QODER_* env alone never selects the qoder agent id"
else
    fail "QODER_* env alone never selects the qoder agent id"
fi

# 14. SessionStart takes the same signal, so recall is scoped with the host's
#     own agent id instead of always Claude Code's.
: >"$STUB_CALLS"
if env -u CODEX_HOME -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= sh "$HOOKS/session-start.sh" <"$FIXTURES/codex-session-start.json" \
    >"$TMP/out" 2>/dev/null &&
    grep -q -- 'session-start --agent-id codex' "$STUB_CALLS"; then
    ok "codex SessionStart payload scopes recall with the codex agent id"
else
    fail "codex SessionStart payload scopes recall with the codex agent id"
fi

# 14a. Same for QwenWork: recall must be scoped with `qwenwork`, otherwise the
#      session falls back to `default` and project memory is dropped.
: >"$STUB_CALLS"
if env -u CODEX_HOME -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= sh "$HOOKS/session-start.sh" <"$FIXTURES/qwenwork-session-start.json" \
    >"$TMP/out" 2>/dev/null &&
    grep -q -- 'session-start --agent-id qwenwork' "$STUB_CALLS"; then
    ok "qwenwork SessionStart payload scopes recall with the qwenwork agent id"
else
    fail "qwenwork SessionStart payload scopes recall with the qwenwork agent id"
fi

# 14a-2. Same for Qoder.
: >"$STUB_CALLS"
if env -u CODEX_HOME -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= sh "$HOOKS/session-start.sh" <"$FIXTURES/qoder-session-start.json" \
    >"$TMP/out" 2>/dev/null &&
    grep -q -- 'session-start --agent-id qoder' "$STUB_CALLS"; then
    ok "qoder SessionStart payload scopes recall with the qoder agent id"
else
    fail "qoder SessionStart payload scopes recall with the qoder agent id"
fi

# 14b. A Codex session with a CLI newer than the cached plugin queues one
#      background marketplace refresh. The hook must return immediately (the
#      refresh is detached), so the test waits for the stub Codex call instead
#      of treating the background job as part of the hook's latency.
cat >"$TMP/stub-codex" <<'EOF'
#!/bin/sh
case "$*" in
    "plugin marketplace upgrade memvault")
        mkdir -p "$CODEX_CACHE"
        printf '%s\n' "$*" >>"$CODEX_CALLS"
        exit 0
        ;;
esac
printf '%s\n' "$*" >>"$CODEX_CALLS"
exit 3
EOF
chmod +x "$TMP/stub-codex"
export CODEX_CALLS="$TMP/codex-calls.log"
: >"$CODEX_CALLS"
export CODEX_CACHE="$TMP/codex-home/plugins/cache/memvault/memvault/9.9.9"
if env -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= STUB_VERSION=9.9.9 \
    MEMVAULT_CODEX_BIN="$TMP/stub-codex" \
    MEMVAULT_PLUGIN_REFRESH_DIR="$TMP/refresh-state" \
    CODEX_CALLS="$CODEX_CALLS" CODEX_CACHE="$CODEX_CACHE" \
    sh "$HOOKS/session-start.sh" <"$FIXTURES/codex-session-start.json" \
    >"$TMP/out" 2>/dev/null; then
    i=0
    while [ "$i" -lt 50 ] && [ ! -s "$CODEX_CALLS" ]; do
        sleep 0.1
        i=$((i + 1))
    done
    if grep -qx 'plugin marketplace upgrade memvault' "$CODEX_CALLS" && [ -d "$CODEX_CACHE" ]; then
        ok "codex SessionStart background-refreshes a stale plugin cache"
    else
        fail "codex SessionStart background-refreshes a stale plugin cache"
    fi
else
    fail "codex SessionStart background-refreshes a stale plugin cache"
fi

# 14c. A second session inside the throttle window must not queue another
#      refresh (and must not break a live updater's lock).
: >"$CODEX_CALLS"
env -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= STUB_VERSION=9.9.9 \
    MEMVAULT_CODEX_BIN="$TMP/stub-codex" \
    MEMVAULT_PLUGIN_REFRESH_DIR="$TMP/refresh-state" \
    CODEX_CALLS="$CODEX_CALLS" CODEX_CACHE="$CODEX_CACHE" \
    sh "$HOOKS/session-start.sh" <"$FIXTURES/codex-session-start.json" \
    >/dev/null 2>&1 || true
sleep 0.2
if [ ! -s "$CODEX_CALLS" ]; then
    ok "plugin refresh is throttled across sessions"
else
    fail "plugin refresh is throttled across sessions"
fi

# 14d. The refresh is opt-out, and never runs for Claude Code sessions.
: >"$CODEX_CALLS"
env -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= STUB_VERSION=9.9.9 MEMVAULT_HOOK_PLUGIN_UPGRADE=0 \
    MEMVAULT_CODEX_BIN="$TMP/stub-codex" \
    MEMVAULT_PLUGIN_REFRESH_DIR="$TMP/refresh-state-optout" \
    CODEX_CALLS="$CODEX_CALLS" CODEX_CACHE="$CODEX_CACHE" \
    sh "$HOOKS/session-start.sh" <"$FIXTURES/codex-session-start.json" \
    >/dev/null 2>&1 || true
env -u CODEX_HOME -u CODEX_THREAD_ID -u CODEX_SESSION_ID -u CODEX_VERSION \
    MEMVAULT_AGENT_ID= STUB_VERSION=9.9.9 \
    MEMVAULT_CODEX_BIN="$TMP/stub-codex" \
    MEMVAULT_PLUGIN_REFRESH_DIR="$TMP/refresh-state-claude" \
    CODEX_CALLS="$CODEX_CALLS" CODEX_CACHE="$CODEX_CACHE" \
    sh "$HOOKS/session-start.sh" <"$FIXTURES/session-start.json" \
    >/dev/null 2>&1 || true
sleep 0.2
if [ ! -s "$CODEX_CALLS" ]; then
    ok "plugin refresh honors the opt-out and never runs for Claude Code"
else
    fail "plugin refresh honors the opt-out and never runs for Claude Code"
fi

# 15. An explicit MEMVAULT_AGENT_ID still wins over what the payload says.
: >"$STUB_CALLS"
if env MEMVAULT_AGENT_ID=team-bot MEMVAULT_HOOK_EXTRACT=1 \
    sh "$HOOKS/session-extract.sh" <"$FIXTURES/codex-stop.json" >/dev/null 2>&1 &&
    grep -q -- '--agent-id team-bot' "$STUB_CALLS"; then
    ok "MEMVAULT_AGENT_ID overrides payload host detection"
else
    fail "MEMVAULT_AGENT_ID overrides payload host detection"
fi

# 16. The bundled MCP launcher resolves an explicit override, then PATH, and
#     fails loudly when nothing is installed. Hosts launch MCP servers without a
#     login shell, so `memvault-mcp` on an interactive PATH is not enough.
cat >"$TMP/stub-mcp" <<'EOF'
#!/bin/sh
printf 'mcp-args:%s\n' "$*"
EOF
chmod +x "$TMP/stub-mcp"
if [ "$(MEMVAULT_MCP_BIN="$TMP/stub-mcp" sh "$HERE/../bin/memvault-mcp-launcher" --transport stdio)" = "mcp-args:--transport stdio" ]; then
    ok "MCP launcher honors MEMVAULT_MCP_BIN"
else
    fail "MCP launcher honors MEMVAULT_MCP_BIN"
fi

mkdir -p "$TMP/mcp-path"
cp "$TMP/stub-mcp" "$TMP/mcp-path/memvault-mcp"
if [ "$(env -u MEMVAULT_MCP_BIN PATH="$TMP/mcp-path:$PATH" HOME="$TMP" \
    sh "$HERE/../bin/memvault-mcp-launcher" --transport stdio)" = "mcp-args:--transport stdio" ]; then
    ok "MCP launcher falls back to PATH"
else
    fail "MCP launcher falls back to PATH"
fi

if MEMVAULT_MCP_BIN="$TMP/missing-mcp" \
    /bin/sh "$HERE/../bin/memvault-mcp-launcher" --transport stdio \
    >"$TMP/out" 2>"$TMP/err"; then
    fail "MCP launcher fails when its explicit binary is missing"
elif [ ! -s "$TMP/out" ] && grep -q 'is not executable' "$TMP/err"; then
    ok "MCP launcher fails loudly when its explicit binary is missing"
else
    fail "MCP launcher fails loudly when its explicit binary is missing"
fi

# 17. Manifests parse and stay internally consistent.
# The marketplace index lives at the repository root, which the installed
# plugin cache does not ship. When it is absent, only the plugin-local
# manifests can be validated, so the repo-level checks are skipped (TAP
# `# SKIP`) instead of failing the run.
python3 - "$HERE/../../.." "$HERE/.." <<'PYEOF'
import json, os, sys
root = os.path.abspath(sys.argv[1])
plugin_dir = os.path.abspath(sys.argv[2])
def load(rel, base=root):
    with open(os.path.join(base, rel), encoding="utf-8") as fh:
        return json.load(fh)

repository = os.path.isfile(os.path.join(root, ".claude-plugin", "marketplace.json"))
claude = None
if repository:
    market = load(".claude-plugin/marketplace.json")
    entry = market["plugins"][0]
    plugin_dir = os.path.join(root, entry["source"].lstrip("./"))
    claude = load(os.path.join(plugin_dir, ".claude-plugin/plugin.json"))
    assert claude["name"] == entry["name"] == "memvault", "plugin/marketplace name mismatch"
else:
    claude_manifest = os.path.join(plugin_dir, ".claude-plugin", "plugin.json")
    if os.path.isfile(claude_manifest):
        claude = load(".claude-plugin/plugin.json", base=plugin_dir)
        assert claude["name"] == "memvault", "plugin name mismatch"

# The Codex listing (app icon, brand color, website link) lives in the plugin
# manifest's own `interface` block. Codex reads interface metadata only from a
# plugin manifest -- never from the marketplace entry -- so dropping it
# silently regresses the plugin detail page to a gray placeholder with a dead
# "website" link. That is exactly how the icon+link were lost in 0.6.2, when
# the plugin-root manifest that carried them was removed to fix hook
# discovery. Keep the interface block on every manifest; the checks below
# require the portable extension and legacy manifests to stay equivalent.
assert claude is not None, ".claude-plugin/plugin.json is the required plugin manifest"
interface = claude.get("interface")
assert isinstance(interface, dict), \
    ".claude-plugin/plugin.json must declare an `interface` block for the Codex listing"
assert interface.get("displayName") == "MemVault", \
    "interface.displayName drives the Codex listing name"
assert interface.get("websiteURL", interface.get("websiteUrl")) == \
    "https://github.com/dreamor/memvault", \
    "interface.websiteURL drives the plugin detail page's website link"
assert interface.get("brandColor") == "#C6881D", \
    "interface.brandColor is the Codex listing accent color"
short = interface.get("shortDescription", "")
long = interface.get("longDescription", "")
assert isinstance(short, str) and short.strip(), \
    "interface.shortDescription drives the plugin-card first line"
assert isinstance(long, str) and long.strip(), \
    "interface.longDescription drives the plugin detail page"
combined = (short + " " + long).lower()
assert "local-first" in combined or "self-hosted" in combined, \
    "listing copy must state the local-first/self-hosted value proposition"
for field in ("composerIcon", "logo"):
    rel_path = interface.get(field)
    assert rel_path, "interface.%s is required for the Codex listing icon" % field
    assert rel_path.startswith("./"), \
        "interface.%s must be a plugin-relative ./ path" % field
    assert os.path.isfile(os.path.join(plugin_dir, rel_path[2:])), \
        "interface.%s points at a missing file: %s" % (field, rel_path)

# The plugin root now carries the portable Agent Plugins manifest. It is the
# authoritative identity/components manifest for current Codex builds, while
# .codex-plugin/plugin.json remains the compatibility fallback for older
# Codex releases. Keep both in sync: the fallback is still exercised by hosts
# that predate extensions.com.openai.
portable_manifest = os.path.join(plugin_dir, "plugin.json")
assert os.path.isfile(portable_manifest), \
    "plugin.json is the portable Agent Plugins manifest"
portable = load("plugin.json", base=plugin_dir)
assert portable.get("$schema") == "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json", \
    "plugin.json must declare the Agent Plugins 1.0.0 schema"
assert set(portable) <= {"$schema", "name", "version", "description", "author",
                         "homepage", "repository", "license", "keywords", "extensions"}, \
    "plugin.json has fields outside the Agent Plugins 1.0.0 schema: %s" % sorted(portable)
assert portable.get("name") == claude["name"], \
    "portable and Claude manifests must share the plugin name"
assert portable.get("version") == claude["version"], \
    "portable and Claude manifests must share the version"
assert portable.get("description") == claude.get("description"), \
    "portable and Claude manifests must share the description"
openai = portable.get("extensions", {}).get("com.openai")
assert isinstance(openai, dict), \
    "plugin.json must expose OpenAI settings under extensions.com.openai"
assert openai.get("hooks") == "./hooks/hooks.json", \
    "extensions.com.openai.hooks must explicitly point at hooks/hooks.json"
assert openai.get("interface") == interface, \
    "portable and Claude listing metadata must stay identical"
assert "skills" not in portable and "mcpServers" not in portable, \
    "portable components are fixed paths; do not add legacy top-level fields"

# .codex-plugin/plugin.json is now the compatibility fallback. It must remain a
# real file the marketplace refresh can rewrite, and it must reuse the portable
# plugin-root mcp.json instead of an absolute host path (0.7.7 shipped only a
# Claude-shaped manifest, so Codex expanded the literal ${CLAUDE_PLUGIN_ROOT}
# and MCP failed to start after every marketplace refresh).
codex_manifest = os.path.join(plugin_dir, ".codex-plugin/plugin.json")
assert os.path.isfile(codex_manifest), \
    ".codex-plugin/plugin.json is the native Codex manifest"
codex = load(".codex-plugin/plugin.json", base=plugin_dir)
assert codex.get("name") == claude["name"], \
    "Codex and Claude manifests must share the plugin name"
assert codex.get("version") == claude["version"], \
    "Codex and Claude manifests must share the version"
assert portable.get("version") == codex["version"], \
    "portable and Codex manifests must share the version"
assert codex.get("skills") == "./skills/", \
    "Codex manifest must expose the bundled skills directory"
assert codex.get("mcpServers") == "./mcp.json", \
    "Codex manifest must reuse the portable plugin-root mcp.json"
assert "hooks" not in codex, \
    "Codex manifest must leave hooks unset so hooks/hooks.json stays the single source"
assert codex.get("interface") == interface, \
    "Codex listing metadata must match .claude-plugin/plugin.json"

hooks = load(os.path.join(plugin_dir, "hooks", "hooks.json"))
for event in hooks["hooks"].values():
    for group in event:
        for hook in group["hooks"]:
            cmd = hook["command"]
            assert "${PLUGIN_ROOT:-$CLAUDE_PLUGIN_ROOT}" in cmd, \
                "hooks must prefer $PLUGIN_ROOT with a Claude-compatible fallback"
            script = cmd.split("/")[-1].rstrip('"')
            assert os.path.isfile(os.path.join(plugin_dir, "hooks", script)), script
# Codex 0.163 stopped default hooks/hooks.json enumeration whenever a
# plugin-root manifest was present, even without `hooks`. The portable manifest
# therefore declares the hooks path explicitly; a default-discovery-only root
# manifest would silently regress SessionStart recall.
assert openai.get("hooks") == "./hooks/hooks.json", \
    "root manifest must declare hooks explicitly (default discovery is suppressed)"
if claude is None:
    claude_manifest = os.path.join(plugin_dir, ".claude-plugin", "plugin.json")
    assert os.path.isfile(claude_manifest), \
        ".claude-plugin/plugin.json is the required plugin manifest"
assert os.path.isfile(os.path.join(plugin_dir, "hooks", "hooks.json")), \
    "hooks/hooks.json must exist for default hook discovery"
for rel, count in (("skills", 4), ("commands", 4)):
    actual = [n for n in os.listdir(os.path.join(plugin_dir, rel)) if not n.startswith(".")]
    assert len(actual) == count, f"expected {count} entries in {rel}, got {actual}"

# The MCP launcher is what removes the hidden dependency on the host's login
# PATH. Both manifests must point at it, and the root mcp.json's relative
# command requires an explicit plugin-root cwd for Codex.
mcp = load(os.path.join(plugin_dir, "mcp.json"), base=plugin_dir)
server = mcp["mcpServers"]["memvault"]
assert server["command"] == "./bin/memvault-mcp-launcher", \
    "mcp.json must launch the bundled plugin-relative wrapper, got %r" % server["command"]
assert server.get("cwd") == "./", \
    "mcp.json cwd must be './' to satisfy the Agent Plugins schema"
launcher = os.path.join(plugin_dir, "bin", "memvault-mcp-launcher")
assert os.path.isfile(launcher), "bin/memvault-mcp-launcher is missing"
assert os.access(launcher, os.X_OK), "bin/memvault-mcp-launcher must be executable"
claude_server = (claude or {}).get("mcpServers", {}).get("memvault", {})
assert "bin/memvault-mcp-launcher" in claude_server.get("command", ""), \
    "plugin.json mcpServers must use the bundled launcher"
assert "${CLAUDE_PLUGIN_ROOT}" in claude_server.get("command", ""), \
    "Claude Code needs ${CLAUDE_PLUGIN_ROOT} for a plugin-relative command"

# Qoder reads .qoder-plugin/plugin.json from the repository root, so its plugin
# root is the repo root — every path it declares is repo-root-relative, unlike
# the Claude/Codex manifests whose plugin root is plugins/memvault. A declared
# path that does not exist is exactly how the shipped Qoder hook template ended
# up pointing at <root>/hooks/qoder-prompt.sh, a file that never existed, so
# every path below is resolved rather than trusted.
if repository:
    qoder_manifest = os.path.join(root, ".qoder-plugin", "plugin.json")
    assert os.path.isfile(qoder_manifest), \
        ".qoder-plugin/plugin.json is the Qoder manifest"
    qoder = load(".qoder-plugin/plugin.json")
    assert qoder.get("name") == claude["name"], \
        "Qoder manifest must share the plugin name"
    assert qoder.get("version") == claude["version"], \
        "Qoder manifest must share the version"
    for key in ("skills", "mcpServers"):
        rel_path = qoder.get(key)
        assert isinstance(rel_path, str) and rel_path.startswith("./"), \
            "Qoder manifest %s must be a plugin-root-relative ./ path" % key
        assert os.path.exists(os.path.join(root, rel_path[2:])), \
            "Qoder manifest %s points at a missing path: %s" % (key, rel_path)
    commands = qoder.get("commands")
    assert isinstance(commands, dict) and len(commands) == 4, \
        "Qoder manifest must declare the 4 bundled commands"
    for name, entry in commands.items():
        source = entry.get("source")
        assert isinstance(source, str) and source.startswith("./"), \
            "Qoder command %s must use a plugin-root-relative ./ source" % name
        assert os.path.isfile(os.path.join(root, source[2:])), \
            "Qoder command %s points at a missing file: %s" % (name, source)
        assert entry.get("description"), \
            "Qoder command %s needs a description" % name
    qoder_interface = qoder.get("interface")
    assert isinstance(qoder_interface, dict), \
        "Qoder manifest must declare an `interface` block for its detail page"
    for field in ("composerIcon", "logo"):
        rel_path = qoder_interface.get(field)
        assert rel_path and os.path.isfile(os.path.join(root, rel_path[2:])), \
            "Qoder interface.%s points at a missing file: %s" % (field, rel_path)
    # Qoder expands ${QODER_PLUGIN_ROOT} in an MCP server command (its own
    # plugins rely on it). A relative ./bin/... command would resolve against
    # the repository root, where bin/ does not exist.
    qoder_mcp = load(os.path.join(root, qoder["mcpServers"][2:]))
    server = qoder_mcp["mcpServers"]["memvault"]
    assert server["command"].startswith("${QODER_PLUGIN_ROOT}/"), \
        "Qoder MCP command must be anchored on ${QODER_PLUGIN_ROOT}, got %r" % server["command"]
    launcher_rel = server["command"].split("${QODER_PLUGIN_ROOT}/", 1)[1]
    assert os.path.isfile(os.path.join(root, launcher_rel)), \
        "Qoder MCP command points at a missing file: %s" % launcher_rel
    assert os.access(os.path.join(root, launcher_rel), os.X_OK), \
        "Qoder MCP launcher must be executable (Qoder execs it directly)"
    # Qoder's lifecycle hooks are host-level on purpose: Qoder discovers plugin
    # hooks from <plugin-root>/hooks/hooks.json, and the repository root is also
    # Grok Build's plugin root, so a repo-root hooks.json would activate
    # MemVault's Stop/SessionEnd hooks for Grok too.
    assert not os.path.exists(os.path.join(root, "hooks", "hooks.json")), \
        "do not add a repo-root hooks/hooks.json: Grok Build shares that plugin root"

    # QwenWork (千问办公) plugin. Its plugin root is
    # integrations/qwenwork/plugin/, which must be self-contained: QwenWork
    # resolves every declared skills/commands path inside the plugin root and
    # rejects `..` and symlinks, so the bundle ships copies rather than
    # references. Two manifests are required on purpose: plugin management and
    # ZIP install read .qwenwork-plugin/plugin.json, while the *runtime*
    # contribution scanner (skills/commands/hooks) only reads .qoder-plugin/ or
    # .claude-plugin/plugin.json. They must not drift.
    qw_root = os.path.join(root, "integrations", "qwenwork", "plugin")
    qw_native = os.path.join(qw_root, ".qwenwork-plugin", "plugin.json")
    qw_runtime = os.path.join(qw_root, ".claude-plugin", "plugin.json")
    assert os.path.isfile(qw_native), \
        "integrations/qwenwork/plugin/.qwenwork-plugin/plugin.json is the QwenWork manifest"
    assert os.path.isfile(qw_runtime), \
        "QwenWork's runtime scanner needs .claude-plugin/plugin.json (it ignores .qwenwork-plugin)"
    qw = load(os.path.join("integrations", "qwenwork", "plugin", ".qwenwork-plugin", "plugin.json"))
    assert qw == load(os.path.join("integrations", "qwenwork", "plugin", ".claude-plugin", "plugin.json")), \
        "the two QwenWork manifests must stay identical"
    assert qw.get("name") == claude["name"], \
        "QwenWork manifest must share the plugin name"
    assert qw.get("version") == claude["version"], \
        "QwenWork manifest must share the version"
    # MCP is host-owned: QwenWork reads only <plugin-root>/.mcp.json, and a
    # manifest `mcpServers` entry would make the runtime treat the server as an
    # excluded host contribution while also being stripped from the staged tree.
    assert "mcpServers" not in qw, \
        "QwenWork manifest must not declare mcpServers: the host owns plugin-root .mcp.json"
    # QwenWork validates declared content paths at install time: a skills entry
    # must be a directory that itself contains SKILL.md, a commands entry must be
    # a file. A parent directory (`./skills`) would be rejected.
    qw_skills = qw.get("skills")
    assert isinstance(qw_skills, list) and len(qw_skills) == 4, \
        "QwenWork manifest must declare the 4 bundled skill directories"
    for rel_path in qw_skills:
        assert isinstance(rel_path, str) and rel_path.startswith("./"), \
            "QwenWork skill %r must be a plugin-root-relative ./ path" % rel_path
        skill_dir = os.path.join(qw_root, rel_path[2:])
        assert os.path.isdir(skill_dir), \
            "QwenWork skill %s points at a missing directory" % rel_path
        assert os.path.isfile(os.path.join(skill_dir, "SKILL.md")), \
            "QwenWork skill %s is missing SKILL.md (install-time validation rejects it)" % rel_path
    qw_commands = qw.get("commands")
    assert isinstance(qw_commands, list) and len(qw_commands) == 4, \
        "QwenWork manifest must declare the 4 bundled command files"
    for rel_path in qw_commands:
        assert isinstance(rel_path, str) and rel_path.startswith("./") and rel_path.endswith(".md"), \
            "QwenWork command %r must be a plugin-root-relative ./.md path" % rel_path
        assert os.path.isfile(os.path.join(qw_root, rel_path[2:])), \
            "QwenWork command %s points at a missing file" % rel_path
    qw_icon = qw.get("icon")
    assert isinstance(qw_icon, str) and os.path.isfile(os.path.join(qw_root, qw_icon.lstrip("./"))), \
        "QwenWork manifest icon points at a missing file: %r" % qw_icon

    # .mcp.json is the only MCP source QwenWork reads, and the host forces cwd
    # to the plugin root, so a relative command is correct and an absolute path
    # would break on every machine but the one it was written on.
    qw_mcp = load(os.path.join("integrations", "qwenwork", "plugin", ".mcp.json"))
    servers = qw_mcp.get("mcpServers")
    assert isinstance(servers, dict) and list(servers) == ["memvault"], \
        "QwenWork .mcp.json must declare exactly the `memvault` server (connector ids are global)"
    server = servers["memvault"]
    assert server.get("command") == "./bin/memvault-mcp-launcher", \
        "QwenWork .mcp.json must launch the plugin-relative wrapper, got %r" % server.get("command")
    assert server.get("cwd") in (None, ".", "./"), \
        "QwenWork .mcp.json must not set an absolute cwd: the host forces the plugin root"
    assert server.get("env", {}).get("MEMVAULT_AGENT_ID") == "qwenwork", \
        "QwenWork .mcp.json must bind MEMVAULT_AGENT_ID=qwenwork"
    qw_launcher = os.path.join(qw_root, "bin", "memvault-mcp-launcher")
    assert os.path.isfile(qw_launcher) and os.access(qw_launcher, os.X_OK), \
        "QwenWork bin/memvault-mcp-launcher must exist and be executable"
    # Claude Code reads a plugin-root .mcp.json too: adding one to the shared
    # bundle would register the same server twice for the hosts that already work.
    assert not os.path.exists(os.path.join(plugin_dir, ".mcp.json")), \
        "do not add .mcp.json to plugins/memvault: Claude Code would double-register the server"

    # QwenWork plugin hooks: on the qwencode engine a non-tool event's matcher
    # must be empty or `.*` (anything else is rejected as an unmappable tool
    # name), and `args` / `statusMessage` are not portable across the engines'
    # hook compilers. Keep the file to the portable subset.
    qw_hooks = load(os.path.join("integrations", "qwenwork", "plugin", "hooks", "hooks.json"))
    qw_events = qw_hooks.get("hooks")
    assert isinstance(qw_events, dict) and qw_events, \
        "QwenWork hooks/hooks.json must contain a `hooks` object"
    assert set(qw_events) <= {"SessionStart", "Stop", "SessionEnd"}, \
        "QwenWork plugin hooks must stay lifecycle-only, got %s" % sorted(qw_events)
    for event, groups in qw_events.items():
        assert isinstance(groups, list) and groups, \
            "QwenWork %s must be a non-empty group list" % event
        for group in groups:
            assert set(group) <= {"matcher", "sequential", "hooks"}, \
                "QwenWork %s group has a non-portable field: %s" % (event, sorted(group))
            assert not group.get("matcher"), \
                "QwenWork %s must not set a matcher: the qwencode engine maps non-tool matchers to tool names" % event
            for hook in group.get("hooks", []):
                assert hook.get("type") == "command", \
                    "QwenWork %s hook must be type=command" % event
                for field in ("args", "statusMessage", "async"):
                    assert field not in hook, \
                        "QwenWork %s hook must not use %s (rejected by an engine hook compiler)" % (event, field)
                cmd = hook.get("command", "")
                assert "${CLAUDE_PLUGIN_ROOT:-$HOME/.memvault}" in cmd, \
                    "QwenWork hook command must fall back to the installed snapshot when the engine does not inject the plugin root: %r" % cmd
                script = cmd.split("/")[-1].rstrip('"')
                assert os.path.isfile(os.path.join(qw_root, "hooks", script)), \
                    "QwenWork hook command points at a missing script: %s" % script

    # The shared Claude Code / Codex bundle prefers Codex's documented
    # PLUGIN_ROOT and falls back to Claude Code's CLAUDE_PLUGIN_ROOT.
    shared_hooks = load(os.path.join("plugins", "memvault", "hooks", "hooks.json"))
    for event, groups in shared_hooks.get("hooks", {}).items():
        for group in groups:
            for hook in group.get("hooks", []):
                cmd = hook.get("command", "")
                assert "${PLUGIN_ROOT:-$CLAUDE_PLUGIN_ROOT}" in cmd, \
                    "shared hook command must prefer PLUGIN_ROOT with a Claude fallback: %r" % cmd

    # /memvault-doctor must not read a manifest path that still contains an
    # unexpanded ${...}: on a host that does not expose the plugin root it
    # resolves to a literal directory that does not exist.
    doctor = open(os.path.join("plugins", "memvault", "commands", "memvault-doctor.md"),
                  encoding="utf-8").read()
    assert "if neither is set" in doctor and "`unknown`" in doctor, \
        "doctor must handle an unset plugin root instead of reading a literal path"
print("ok - manifests parse and stay consistent")
PYEOF
rc=$?
if [ "$rc" -eq 0 ]; then
    if [ -f "$HERE/../../../.claude-plugin/marketplace.json" ]; then
        ok "manifest consistency checked"
    else
        skip "manifest consistency checked" "repo marketplace index absent (installed-plugin layout)"
    fi
else
    fail "manifest consistency checked"
fi

printf '\n%d passed, %d failed, %d skipped\n' "$PASS" "$FAIL" "$SKIP"
[ "$FAIL" -eq 0 ]
