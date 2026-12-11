#!/usr/bin/env bash
# Build the helper, install it to ~/.local/bin, and link the plugin into DMS.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
cargo build --release --manifest-path "$here/helper/Cargo.toml"
install -Dm755 "$here/helper/target/release/dms-claude-usage" "$HOME/.local/bin/dms-claude-usage"
dest="$HOME/.config/dms/plugins/dmsClaudeUsage"
[ "$here" = "$(readlink -f "$dest" 2>/dev/null || true)" ] || ln -sfn "$here" "$dest"
if command -v dms >/dev/null; then
    dms ipc call plugin-scan scan >/dev/null || true
    sleep 1  # the scan finishes asynchronously
    dms ipc call plugins enable dmsClaudeUsage || true
fi
echo ">> done. Add “Claude Usage” to a bar in Settings → Widgets."
