#!/bin/sh
# Regenerate the instruction-tier rule copies from the canonical text.
#
# The canonical body lives in plugins/memvault/rules/memvault.md between
# memvault:canonical-begin/end markers. Every host copy reuses that exact
# body (verbatim markers included) so scripts/check-rule-parity.sh can hold
# them together. Idempotent: re-running overwrites copies deterministically.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
CANONICAL="$ROOT/plugins/memvault/rules/memvault.md"
OUT="$ROOT/integrations/rules"

[ -f "$CANONICAL" ] || { echo "missing canonical: $CANONICAL" >&2; exit 1; }

extract() { sed -n '/memvault:canonical-begin/,/memvault:canonical-end/p' "$CANONICAL"; }
BODY=$(extract)
[ -n "$BODY" ] || { echo "canonical markers not found in $CANONICAL" >&2; exit 1; }

# write_copy <file> <header-lines> <footer-lines>
write_copy() {
    {
        printf '%b' "$2"
        printf '%s\n' "$BODY"
        printf '%b' "$3"
    } >"$OUT/$1"
}

write_copy cursor.mdc \
    "---\ndescription: MemVault shared memory rules\ngroups: []\nalwaysApply: true\n---\n\n" \
    "\n"

write_copy clinerules.md "### MemVault (auto-generated block — edit memories, not this file)\n\n" ""
write_copy kiro-steering.md "" "\n"
write_copy agents-snippet.md \
    "<!-- Paste this block into AGENTS.md / CLAUDE.md / junie guidelines for\n     hosts with no hooks and no MCP registration. -->\n\n" ""

# Qoder reads .qoder/rules/ from the repo root (T3); ship a bare copy there.
mkdir -p "$ROOT/.qoder/rules"
{ printf '%s\n' "$BODY"; } >"$ROOT/.qoder/rules/memvault.md"

# Antigravity ignores a root AGENTS.md and loads only rules/ from the plugin
# root, so generate the always-on rule inside that directory.
mkdir -p "$ROOT/rules"
{ printf '%s\n' "$BODY"; } >"$ROOT/rules/AGENTS.md"

# Batch-3 skill hosts read a repo-root skills/ (Swival `skills add`, generic
# skill-capable agents); `.openclaw/skills/` is a manual convenience copy —
# OpenClaw does not auto-discover that path (see integrations/README.md).
# Both are byte-copies of the plugin skills dir, kept in sync and
# parity-checked in CI.
mkdir -p "$ROOT/skills" "$ROOT/.openclaw/skills"
rm -rf "$ROOT"/skills/memvault-* "$ROOT"/.openclaw/skills/memvault-*
for skill_dir in "$ROOT"/plugins/memvault/skills/memvault-*; do
    cp -R "$skill_dir" "$ROOT/skills/"
    cp -R "$skill_dir" "$ROOT/.openclaw/skills/"
done

# QwenWork (千问办公) loads a plugin from a self-contained directory: the
# plugin root is the directory holding the manifest, and every declared
# skills/commands path must resolve inside it (no `..`, no symlinks — the
# runtime stager rejects both). So the plugin ships byte-copies of the
# canonical bundle instead of pointing at plugins/memvault/.
#
# Hand-written, never regenerated: .qwenwork-plugin/plugin.json (canonical),
# .mcp.json (host-owned MCP) and hooks/hooks.json (QwenWork-specific: no
# matcher, no statusMessage — see integrations/qwenwork/README.md).
QW_PLUGIN="$ROOT/integrations/qwenwork/plugin"
QW_MANIFEST="$QW_PLUGIN/.qwenwork-plugin/plugin.json"
[ -f "$QW_MANIFEST" ] || { echo "missing QwenWork manifest: $QW_MANIFEST" >&2; exit 1; }

mkdir -p "$QW_PLUGIN/.claude-plugin" "$QW_PLUGIN/skills" "$QW_PLUGIN/commands" \
    "$QW_PLUGIN/hooks" "$QW_PLUGIN/bin" "$QW_PLUGIN/assets"

# QwenWork's *runtime* contribution scanner only reads .qoder-plugin/ or
# .claude-plugin/plugin.json, while plugin management and ZIP install prefer
# .qwenwork-plugin/plugin.json. Both are needed, and they must not drift.
cp "$QW_MANIFEST" "$QW_PLUGIN/.claude-plugin/plugin.json"

for skill_dir in "$ROOT"/plugins/memvault/skills/memvault-*; do
    cp -R "$skill_dir" "$QW_PLUGIN/skills/"
done
cp "$ROOT"/plugins/memvault/commands/memvault-*.md "$QW_PLUGIN/commands/"
# hooks.json is QwenWork-specific; only the shell scripts are copies.
cp "$ROOT"/plugins/memvault/hooks/*.sh "$QW_PLUGIN/hooks/"
cp "$ROOT/plugins/memvault/bin/memvault-mcp-launcher" "$QW_PLUGIN/bin/"
cp "$ROOT/plugins/memvault/assets/memvault-logo.png" "$QW_PLUGIN/assets/"

printf 'regenerated rule copies in %s (plus .qoder/rules/, rules/, skills/, .openclaw/skills/)\n' "$OUT"
printf 'regenerated QwenWork plugin copies in %s\n' "$QW_PLUGIN"
