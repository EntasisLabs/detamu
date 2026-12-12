#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\([^"]*\)"/\1/p' Cargo.toml)"
MODE="${1:-check}"

CRATES=(
  detamu-core
  detamu-runtime
  detamu-model
  detamu-store
  detamu-model-code
  detamu-language
  detamu-language-lsp
  detamu-language-tree-sitter
  detamu-query
  detamu-sdk
  detamu-source-git
  detamu-surreal
  detamu-code-coverage
  detamu-language-lizard
  detamu-language-rust
  detamu-language-rust-analyzer
  detamu-query-code
  detamu-rpc
  detamu
  detamu-engine
)

# Every publishable workspace member must appear above, in dependency order.
# examples/index-and-query stays publish = false and is intentionally omitted.
verify_publish_list() {
  cargo metadata --locked --format-version 1 --no-deps | python3 -c '
import json, sys
version, *order = sys.argv[1:]
packages = {p["name"]: p for p in json.load(sys.stdin)["packages"]}
public = {name for name, p in packages.items() if p["publish"] != []}
if public != set(order) or len(order) != len(public):
    sys.exit(f"Duplicate or mismatched publish list: {public ^ set(order)}")
for name, package in packages.items():
    if package["version"] != version:
        sys.exit(f"Wrong workspace version for {name}")
    for dep in package["dependencies"]:
        sibling = dep["name"]
        if sibling not in packages and not dep.get("path"):
            continue
        if sibling not in public or not dep.get("path") or dep["req"] != "^" + version:
            sys.exit(f"Invalid internal requirement: {name} -> {sibling}")
        if name in public and order.index(sibling) >= order.index(name):
            sys.exit(f"Publish {sibling} before {name}")
' "$VERSION" "${CRATES[@]}"
}

check_workspace() {
  verify_publish_list
  cargo fmt --all --check
  cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
  cargo test --locked --workspace
  cargo test --locked --workspace --all-features
  cargo check --locked -p detamu --no-default-features --features code,surreal -p detamu-source-git -p detamu-language-rust -p detamu-language
  cargo check --locked -p detamu --features code,runtime,surreal
  cargo tree --locked --workspace --all-features -i surrealdb | grep -Fx "surrealdb v4.1.0"
  cargo package --workspace --locked --exclude detamu-index-and-query
}

# cargo info can resolve a local workspace member. Read the public sparse
# index directly; only a valid response missing the version means pending.
crate_is_published() {
  local crate="$1" state
  state="$(curl -qfsS --max-time 30 --retry 2 "https://index.crates.io/de/ta/$crate" | python3 -c '
import json, sys
name, version = sys.argv[1:]
rows = [json.loads(line) for line in sys.stdin]
if not rows or any(row["name"] != name for row in rows):
    sys.exit("Unexpected crates.io index response")
for row in rows:
    if row["vers"] == version:
        if row["yanked"]:
            sys.exit(f"{name}@{version} is yanked")
        print("published")
        break
else:
    print("pending")
' "$crate" "$VERSION")" || exit 1
  [[ "$state" == published ]]
}

wait_for_registry() {
  local crate="$1"
  local attempts=0
  until crate_is_published "$crate"; do
    attempts=$((attempts + 1))
    if [[ "$attempts" -ge 30 ]]; then
      echo "Timed out waiting for ${crate}@${VERSION} to reach the crates.io index." >&2
      return 1
    fi
    sleep 5
  done
}

case "$MODE" in
  check)
    check_workspace
    ;;
  status)
    verify_publish_list
    for crate in "${CRATES[@]}"; do
      if crate_is_published "$crate"; then
        echo "published ${crate}@${VERSION}"
      else
        echo "pending   ${crate}@${VERSION}"
      fi
    done
    ;;
  publish)
    if [[ "${DETAMU_PUBLISH:-}" != "1" ]]; then
      echo "Refusing to publish. Re-run with DETAMU_PUBLISH=1 after reviewing the release." >&2
      exit 2
    fi
    if ! changes="$(git status --porcelain)" || [[ -n "$changes" ]]; then
      echo "Refusing to publish from a dirty worktree." >&2
      exit 2
    fi
    check_workspace
    for crate in "${CRATES[@]}"; do
      if crate_is_published "$crate"; then
        echo "Skipping ${crate}@${VERSION}; already published."
        continue
      fi
      echo "Publishing ${crate}@${VERSION}"
      if ! cargo publish --registry crates-io --locked -p "$crate"; then
        # The upload can succeed even if Cargo loses the response. Recheck the
        # exact registry version before treating the command failure as fatal.
        if crate_is_published "$crate"; then
          echo "Skipping ${crate}@${VERSION}; crates.io now reports it published."
          continue
        fi
        echo "Publishing stopped at ${crate}@${VERSION}." >&2
        echo "After resolving the registry error, rerun this command; published versions will be skipped." >&2
        exit 1
      fi
      wait_for_registry "$crate"
    done
    ;;
  *)
    echo "usage: scripts/publish-crates.sh [check|status|publish]" >&2
    exit 2
    ;;
esac
