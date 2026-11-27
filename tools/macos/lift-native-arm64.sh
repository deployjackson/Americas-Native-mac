#!/bin/bash
# Lift the title's PE images to C and compile each image as an arm64 dylib.
# All generated files must live outside this repository and the source folder.
# Usage: tools/macos/lift-native-arm64.sh <game-folder> <new-lift-folder>
# VICTORY_EXTRA_SEEDS may name a file of additional main-image RVAs (one hex RVA per line).
set -euo pipefail
cd "$(dirname "$0")/../.."

fail() { echo "error: $*" >&2; exit 2; }
[[ $# -eq 2 ]] || { sed -n '2,4p' "$0"; exit 2; }
[[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] || fail "an Apple Silicon Mac is required"

game_dir="$(cd "$1" 2>/dev/null && pwd -P)" || fail "game folder does not exist: $1"
out_parent_arg="$(dirname "$2")"
out_name="$(basename "$2")"
[[ -d "$out_parent_arg" ]] || fail "the parent of the lift output must already exist: $out_parent_arg"
out_parent="$(cd "$out_parent_arg" && pwd -P)"
out_dir="$out_parent/$out_name"
repo_root="$(pwd -P)"
case "$game_dir/" in "$repo_root/"*) fail "game files must be outside the repository" ;; esac
case "$out_dir/" in "$repo_root/"*) fail "lift output must be outside the repository" ;; esac
case "$out_dir/" in "$game_dir/"*) fail "lift output must be outside the game folder" ;; esac
[[ ! -e "$out_dir" ]] || fail "choose a new lift output folder; this script never overwrites an existing folder: $out_dir"

free_kb="$(df -Pk "$out_parent" | awk 'NR == 2 { print $4 }')"
(( free_kb >= 10 * 1024 * 1024 )) || fail "at least 10 GiB free space is required for generated C and arm64 objects"

main="$(find "$game_dir" -maxdepth 1 -type f -iname 'game_*master.exe' -print -quit)"
[[ -n "$main" ]] || fail "no game_*master.exe found in $game_dir"
images=("$main")
while IFS= read -r image; do
  [[ "$image" == "$main" ]] || images+=("$image")
done < <(find "$game_dir" -maxdepth 1 -type f \( -iname '*.exe' -o -iname '*.dll' \) -print | sort)

toolchain="$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)"
export PATH="$(rustup run "$toolchain" rustc --print sysroot)/bin:$PATH"
source tools/macos/native-arm64-binary.sh
host="$(native_arm64_binary)" || fail "cannot resolve Cargo's target directory"
recomp="${host%/victory}/victory-recomp"
[[ -x "$recomp" ]] || fail "native recompiler missing; run tools/macos/native-arm64-setup.sh"

jobs="${VICTORY_LIFT_JOBS:-6}"
per_unit="${VICTORY_LIFT_FUNCTIONS_PER_UNIT:-2000}"
[[ "$jobs" =~ ^[1-9][0-9]*$ ]] || fail "VICTORY_LIFT_JOBS must be a positive integer"
(( jobs <= 6 )) || fail "VICTORY_LIFT_JOBS must be 6 or fewer"
[[ "$per_unit" =~ ^[1-9][0-9]*$ ]] || fail "VICTORY_LIFT_FUNCTIONS_PER_UNIT must be a positive integer"
mkdir -p "$out_dir"
mkdir -p "$out_dir/rt"

echo "Lifting ${#images[@]} PE images into $out_dir"
seed_file="$out_dir/escape-seeds.txt"
echo "Discovering direct targets not covered by function metadata"
nice -n 10 "$recomp" escapes "$main" > "$seed_file"
if [[ -n "${VICTORY_EXTRA_SEEDS:-}" ]]; then
  [[ -f "$VICTORY_EXTRA_SEEDS" ]] || fail "extra seed file does not exist: $VICTORY_EXTRA_SEEDS"
  cat "$VICTORY_EXTRA_SEEDS" >> "$seed_file"
fi

stems=()
for image in "${images[@]}"; do
  file_name="${image##*/}"
  stem="${file_name%.*}"
  stem="$(printf '%s' "$stem" | tr '[:upper:]' '[:lower:]')"
  for previous in "${stems[@]:-}"; do
    [[ "$previous" != "$stem" ]] || fail "duplicate image stem after lowercasing: $stem"
  done
  stems+=("$stem")
  image_dir="$out_dir/$stem"
  echo "Lifting $file_name"
  if [[ "$image" == "$main" ]]; then
    nice -n 10 "$recomp" lift-split "$image" "$image_dir" "$per_unit" "$seed_file"
  else
    nice -n 10 "$recomp" lift-split "$image" "$image_dir" "$per_unit"
  fi
done

common_flags="-arch arm64 -O2 -ffp-contract=off -mcpu=apple-m1 -mllvm -disable-machine-sink -mllvm -enable-misched=false -DRT_TSO"
main_stem="${stems[0]}"
main_dir="$out_dir/$main_stem"
echo "Building shared arm64 runtime"
nice -n 10 xcrun clang $common_flags -DRT_MULTI -dynamiclib -Wl,-undefined,dynamic_lookup \
  -I "$main_dir" "$main_dir/rt_host.c" -o "$out_dir/rt/librt.dylib"

for stem in "${stems[@]}"; do
  image_dir="$out_dir/$stem"
  cat > "$image_dir/Makefile.arm64" <<'MAKEFILE'
CC = xcrun clang
CFLAGS = -arch arm64 -O2 -ffp-contract=off -mcpu=apple-m1 -mllvm -disable-machine-sink -mllvm -enable-misched=false -DRT_TSO -I.
SOURCES = $(wildcard tu_*.c) table.c rt_unit.c
OBJECTS = $(patsubst %.c,obj/%.o,$(SOURCES))
obj/%.o: %.c
	@mkdir -p obj
	$(CC) $(CFLAGS) -c $< -o $@
MAKEFILE
  cat >> "$image_dir/Makefile.arm64" <<MAKEFILE
all: lib${stem}.dylib
lib${stem}.dylib: \$(OBJECTS)
	\$(CC) -arch arm64 -dynamiclib -Wl,-undefined,dynamic_lookup -o \$@ \$^
.PHONY: all
MAKEFILE
  echo "Compiling $stem"
  nice -n 10 make --no-print-directory -j "$jobs" -C "$image_dir" -f Makefile.arm64 all
done

echo "Lift complete: $out_dir"
echo "Function seeds: $seed_file"
du -sh "$out_dir"
echo "Run with: VICTORY_LIFT_DIR=\"$out_dir\" tools/macos/run-native-arm64.sh \"$main\""
