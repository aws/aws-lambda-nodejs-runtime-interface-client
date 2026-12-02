#!/bin/sh
set -eu

cd "$(dirname "$0")/.."
if [ "$(uname -s)" != Linux ]; then
    echo "The experimental Rust client requires Linux." >&2
    exit 1
fi

crate=src/native/rust
target="$crate/target"
case "$PWD" in
    */node_modules/*)
        target=$(mktemp -d)
        trap 'rm -rf "$target"' EXIT
        ;;
esac
cargo build --manifest-path "$crate/Cargo.toml" --target-dir "$target" --release --locked
# Rename instead of truncating a shared object that might still be mapped.
cp "$target/release/librapid_client.so" rapid-client.tmp.node
mv rapid-client.tmp.node rapid-client.node
