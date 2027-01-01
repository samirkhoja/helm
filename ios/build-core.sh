#!/bin/bash
# Builds the phone's Rust core (crates/helm-remote-client) for iOS and its
# Simulator, and writes the Swift package Xcode uses it through:
# ios/HelmRemoteCore. Run it before opening the project, and again after
# changing any crate the core uses.
#
#   ios/build-core.sh              both, optimized
#   ios/build-core.sh --simulator  only the Simulator's, faster to build
set -euo pipefail

cd "$(dirname "$0")/.."
# Homebrew's cargo, when it comes first, doesn't have the iOS targets.
export PATH="$HOME/.cargo/bin:$PATH"
export IPHONEOS_DEPLOYMENT_TARGET=26.0
# Its own folder, so it doesn't undo the desktop app's builds.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/ios}"

targets=(aarch64-apple-ios aarch64-apple-ios-sim)
if [[ "${1:-}" == "--simulator" ]]; then
    targets=(aarch64-apple-ios-sim)
fi
package=ios/HelmRemoteCore
work="$CARGO_TARGET_DIR/package"

for target in "${targets[@]}"; do
    rustup target list --installed | grep -qx "$target" || rustup target add "$target"
done
build=(cargo build --locked --release --lib --package helm-remote-client)
for target in "${targets[@]}"; do
    build+=(--target "$target")
done
"${build[@]}"

# The Swift side, read from the library itself so the two always match.
rm -rf "$work"
mkdir -p "$work/headers" "$work/swift"
library="$CARGO_TARGET_DIR/${targets[0]}/release/libhelm_remote_client.a"
cargo run --locked --quiet --package helm-remote-client --features bindgen --bin uniffi-bindgen -- \
    generate --library "$library" --language swift --out-dir "$work/swift"
cp "$work"/swift/*.h "$work/headers/"
cat "$work"/swift/*.modulemap > "$work/headers/module.modulemap"

arguments=()
for target in "${targets[@]}"; do
    arguments+=(-library "$CARGO_TARGET_DIR/$target/release/libhelm_remote_client.a")
    arguments+=(-headers "$work/headers")
done
rm -rf "$package/HelmRemoteFFI.xcframework"
xcodebuild -create-xcframework "${arguments[@]}" -output "$package/HelmRemoteFFI.xcframework" >/dev/null
mkdir -p "$package/Sources/HelmRemoteCore"
cp "$work"/swift/*.swift "$package/Sources/HelmRemoteCore/"
echo "Built $package"
