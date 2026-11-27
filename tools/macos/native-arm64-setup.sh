#!/bin/bash
# Build the native Apple Silicon host and the x86-64-to-arm64 lifter.
# This path does not use Wine or Rosetta.
set -euo pipefail
cd "$(dirname "$0")/../.."

ok()   { printf '  \033[32mok\033[0m    %s\n' "$1"; }
fail() { printf '  \033[31mfail\033[0m  %s\n' "$1" >&2; exit 1; }

[[ "$(uname -s)" == Darwin ]] || fail "this script is for macOS"
[[ "$(uname -m)" == arm64 ]] || fail "an Apple Silicon Mac is required"
major="$(sw_vers -productVersion)"
major="${major%%.*}"
(( major >= 15 )) || fail "macOS 15 or newer is required"
ok "Apple Silicon, macOS $(sw_vers -productVersion)"

xcode-select -p >/dev/null 2>&1 || fail "install the Xcode command line tools with xcode-select --install"
command -v rustup >/dev/null 2>&1 || fail "install rustup from https://rustup.rs"

msc="${VICTORY_MSC_DYLIB:-/usr/local/lib/libmetalirconverter.dylib}"
[[ -f "$msc" ]] || fail "Metal Shader Converter is missing at $msc; install Apple's Metal Shader Converter or set VICTORY_MSC_DYLIB"

toolchain="$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
[[ -n "$toolchain" ]] || fail "could not read the pinned Rust toolchain"
rustup toolchain install "$toolchain" --profile minimal --component rustfmt >/dev/null
rustup target add --toolchain "$toolchain" aarch64-apple-darwin >/dev/null
export PATH="$(rustup run "$toolchain" rustc --print sysroot)/bin:$PATH"
export VICTORY_MSC_DYLIB="$msc"
ok "Rust $toolchain with aarch64-apple-darwin"

echo "Building native host and recompiler (arm64)"
nice -n 10 cargo build --release --target aarch64-apple-darwin -p victory -p victory-recomp -j 6

source tools/macos/native-arm64-binary.sh
bin="$(native_arm64_binary)" || fail "could not resolve the native binary path"
[[ -x "$bin" ]] || fail "build did not produce $bin"
file "$bin" | grep -q 'arm64' || fail "the resulting victory binary is not arm64"
"$bin" --version
ok "built native arm64 host: $bin"
echo "No game files were read or changed."
echo "To run a previously lifted title: VICTORY_LIFT_DIR=/outside/repo/lift tools/macos/run-native-arm64.sh /path/to/game_scarlett_master.exe"
