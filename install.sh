#!/bin/sh
# Builds twin and installs it for this user: ~/.local/share/twin, linked from ~/.local/bin.
set -eu
cd "$(dirname "$0")"
cargo build --release --bin twin
share="$HOME/.local/share/twin"
mkdir -p "$share" "$HOME/.local/bin"
# Replace, never overwrite in place: a Mac kills a running program whose file changes.
for file in target/release/twin target/release/libwebgpu_dawn.dylib; do
  [ -e "$file" ] || continue
  cp -L "$file" "$share/new" && mv -f "$share/new" "$share/$(basename "$file")"
done
ln -sf "$share/twin" "$HOME/.local/bin/twin"
"$HOME/.local/bin/twin" --version
