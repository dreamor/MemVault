#!/bin/sh
# Copy canonical agent integration files into the memvault-cli crate.
#
# `memvault-cli agents install` embeds these files with include_bytes!/include_str!,
# so they must live inside the crate for `cargo install memvault-cli` to work
# from crates.io. The repository copies below stay canonical.

set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
dest="$root/crates/memvault-cli/assets/agents"

rm -rf \
    "$dest/dsh" \
    "$dest/obsidian" \
    "$dest/opencode" \
    "$dest/shared" \
    "$dest/qwenwork"

mkdir -p \
    "$dest/opencode/plugins/memvault" \
    "$dest/opencode/command" \
    "$dest/shared/hooks" \
    "$dest/shared/skills" \
    "$dest/qwenwork/plugin"

cp "$root/integrations/opencode/plugins/memvault/index.js" \
    "$dest/opencode/plugins/memvault/index.js"
cp "$root/integrations/opencode/plugins/memvault/package.json" \
    "$dest/opencode/plugins/memvault/package.json"
cp "$root/integrations/opencode/command/memvault-review.md" \
    "$dest/opencode/command/memvault-review.md"
cp "$root/integrations/opencode/command/memvault-save.md" \
    "$dest/opencode/command/memvault-save.md"

for script in lib.sh session-start.sh ensure-server.sh session-extract.sh \
    session-outcome.sh session-compliance-end.sh action-hook.sh; do
    cp "$root/plugins/memvault/hooks/$script" "$dest/shared/hooks/$script"
done

cp "$root/integrations/rules/agents-snippet.md" \
    "$dest/shared/agents-snippet.md"
cp -R "$root/plugins/memvault/skills/." "$dest/shared/skills/"

cp -R "$root/integrations/qwenwork/plugin/." "$dest/qwenwork/plugin/"

printf 'synced agent assets into %s\n' "$dest"
