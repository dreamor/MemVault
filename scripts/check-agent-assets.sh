#!/bin/sh
# Fail when the embedded agent assets drift from their canonical sources.

set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
dest="$root/crates/memvault-cli/assets/agents"

check() {
    if ! cmp -s "$1" "$2"; then
        printf 'agent asset drift: %s != %s\n' "$1" "$2" >&2
        return 1
    fi
}

check_tree() {
    if ! diff -r "$1" "$2" >/dev/null; then
        printf 'agent asset tree drift: %s != %s\n' "$1" "$2" >&2
        diff -r "$1" "$2" >&2 || true
        return 1
    fi
}

check "$root/integrations/opencode/plugins/memvault/index.js" \
    "$dest/opencode/plugins/memvault/index.js"
check "$root/integrations/opencode/plugins/memvault/package.json" \
    "$dest/opencode/plugins/memvault/package.json"
check "$root/integrations/opencode/command/memvault-review.md" \
    "$dest/opencode/command/memvault-review.md"
check "$root/integrations/opencode/command/memvault-save.md" \
    "$dest/opencode/command/memvault-save.md"

for script in lib.sh session-start.sh ensure-server.sh session-extract.sh \
    session-outcome.sh session-compliance-end.sh action-hook.sh; do
    check "$root/plugins/memvault/hooks/$script" "$dest/shared/hooks/$script"
done

check "$root/integrations/rules/agents-snippet.md" \
    "$dest/shared/agents-snippet.md"
check_tree "$root/plugins/memvault/skills" "$dest/shared/skills"

check_tree "$root/integrations/qwenwork/plugin" "$dest/qwenwork/plugin"

printf 'agent assets are in sync\n'
