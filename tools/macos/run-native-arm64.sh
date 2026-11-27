#!/bin/bash
# Runs a title previously lifted and compiled for Apple Silicon.
# Usage: VICTORY_LIFT_DIR=<lift folder> tools/macos/run-native-arm64.sh [options] <game folder or .exe>
set -uo pipefail
cd "$(dirname "$0")/../.."

headless=()
seconds=0
console=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --headless) headless=(--headless); shift ;;
    --seconds) seconds="$2"; shift 2 ;;
    --console) console="$2"; shift 2 ;;
    --console=*) console="${1#--console=}"; shift ;;
    -h|--help)
      sed -n '2,3p' "$0"
      echo "  --headless            present to an offscreen Metal layer"
      echo "  --seconds N           stop after N seconds"
      echo "  --console MODEL       series-s or series-x"
      exit 0
      ;;
    *) break ;;
  esac
done
[[ $# -eq 1 ]] || { sed -n '2,3p' "$0"; exit 2; }

fail() { echo "error: $*" >&2; exit 2; }
lift_dir="${VICTORY_LIFT_DIR:-}"
[[ -n "$lift_dir" && -d "$lift_dir" ]] || fail "set VICTORY_LIFT_DIR to the compiled lift folder"
[[ -f "$lift_dir/rt/librt.dylib" ]] || fail "missing $lift_dir/rt/librt.dylib"

target="$1"
if [[ -d "$target" ]]; then
  exe="$(find "$target" -maxdepth 1 -iname 'game_*master.exe' -print -quit)"
  [[ -n "$exe" ]] || fail "no game_*master.exe found in $target"
else
  exe="$target"
fi
[[ -f "$exe" ]] || fail "not a file: $exe"

base="${exe##*/}"
stem="${base%.*}"
stem="$(printf '%s' "$stem" | tr '[:upper:]' '[:lower:]')"
[[ -f "$lift_dir/$stem/lib$stem.dylib" ]] || fail "missing ARM64 lift for $base at $lift_dir/$stem/lib$stem.dylib"

msc="${VICTORY_MSC_DYLIB:-/usr/local/lib/libmetalirconverter.dylib}"
[[ -f "$msc" ]] || fail "Metal Shader Converter is missing at $msc"
export VICTORY_MSC_DYLIB="$msc"
export VICTORY_LIFT_DIR="$lift_dir"

ram_gb=$(( $(sysctl -n hw.memsize) / 1073741824 ))
if [[ -z "$console" ]]; then
  if (( ram_gb <= 16 )); then console="series-s"; else console="series-x"; fi
fi

source tools/macos/native-arm64-binary.sh
toolchain="$(sed -n 's/^channel = \"\(.*\)\"/\1/p' rust-toolchain.toml)"
[[ -n "$toolchain" ]] || fail "could not read the pinned Rust toolchain"
command -v rustup >/dev/null 2>&1 || fail "rustup is required to resolve the native host"
export PATH="$(rustup run "$toolchain" rustc --print sysroot)/bin:$PATH"
bin="$(native_arm64_binary)" || exit 2
[[ -x "$bin" ]] || fail "native host missing at $bin; run tools/macos/native-arm64-setup.sh"
file "$bin" | grep -q 'arm64' || fail "refusing to launch a non-arm64 host"

run_dir="runs/$(date +%Y%m%d-%H%M%S)-arm64"
mkdir -p "$run_dir"
log="$run_dir/victory.log"
{
  echo "# $(sw_vers -productName) $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string), ${ram_gb} GB, console=${console}, arm64"
  echo "# commit $(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
} > "$log"

export VICTORY_GUESS_GRAPHICS="${VICTORY_GUESS_GRAPHICS:-1}"
export VICTORY_KEYS="${VICTORY_KEYS:-$(seq 4 2 80 | sed 's/$/:Enter/' | paste -sd, -)}"
echo "Running native arm64: $exe (console=$console)"
echo "Log: $log"

"$bin" run --execute --console "$console" ${headless[@]+"${headless[@]}"} --unimplemented zero "$exe" >> "$log" 2>&1 &
pid=$!
if (( seconds > 0 )); then
  ( sleep "$seconds"; kill "$pid" 2>/dev/null ) &
fi
wait "$pid"
rc=$?

echo
echo "Exit code $rc. Last lines of the log:"
sed 's/\x1b\[[0-9;]*m//g' "$log" | tail -15 | cut -c1-200
exit "$rc"
