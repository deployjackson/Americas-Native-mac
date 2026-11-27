# Shared by native-arm64-setup.sh and run-native-arm64.sh, from the workspace root.
# Cargo resolves environment and local/global target-directory overrides.
native_arm64_binary() {
  local target_dir
  if ! target_dir=$(set -o pipefail
    cargo metadata --format-version 1 --no-deps --offline |
      /usr/bin/plutil -extract target_directory raw -expect string -o - -
  ); then
    echo "Cannot resolve Cargo's target directory. Check the Cargo error above." >&2
    return 1
  fi
  if [[ -z "$target_dir" || "$target_dir" != /* ]]; then
    echo "Cargo metadata did not provide an absolute target directory." >&2
    return 1
  fi
  printf '%s/aarch64-apple-darwin/release/victory\n' "$target_dir"
}
