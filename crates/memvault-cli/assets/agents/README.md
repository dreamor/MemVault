# Embedded agent assets

These files are compiled into `memvault-cli` so `memvault-cli agents install`
works after `cargo install`, Homebrew, or the one-line installer — without a
source checkout.

The repository paths below remain the canonical sources:

- `integrations/opencode/plugins/memvault/index.js` (+ `package.json` ESM marker)
- `integrations/opencode/command/memvault-review.md`
- `integrations/opencode/command/memvault-save.md`
- `integrations/rules/agents-snippet.md`
- `plugins/memvault/hooks/` (shared lifecycle hooks for QwenWork/Qoder)
- `plugins/memvault/skills/` (OpenClaw skill set)
- `integrations/qwenwork/plugin/` (native QwenWork plugin tree)

Run `scripts/sync-agent-assets.sh` after editing any of them. Binary assets
such as the QwenWork icon are copied by that script rather than hand-edited.
CI runs
`scripts/check-agent-assets.sh` and fails if the copies drift.
