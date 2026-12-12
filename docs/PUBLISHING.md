# Publishing Detamu crates

Detamu uses one synchronized workspace version. Every internal dependency carries
both a local `path` and a crates.io `version`, so local development uses the
workspace while published manifests resolve entirely through the registry.

## SurrealDB 4 release gate

Detamu 0.3.0 moves the native adapter and CLI from SurrealDB 3.2.3 to
**4.1.0** (Rust 1.95+). This is a breaking change: `SurrealStore::new`
and `database()` expose SDK types and the on-disk format changes. Upgrade
all Detamu dependencies together. Back up offline and rebuild reproducible
indexes in a new directory; there is no automatic conversion. Follow the
[migration and rollback notes](SURREALDB.md) before opening existing data.
The bounded-memory indexing and query paths are unchanged.

Require green native minimum-version CI and the preflight below.
Publish dependencies before the facade and CLI; then verify a registry-only
consumer with `default-features = false`, `code,surreal`, matching language
and Git crates and a single `surrealdb = "=4.1.0"`. Until then use matching
local paths for testing, not a mix of these crates and published 0.2.0.

## Public entry points

Most consumers should start with the `detamu` facade:

```toml
[dependencies]
detamu = "0.3"
```

Its default features expose generic queries and runtime discovery in addition to
the kernel, model contracts, SDK, and store contract. Features are additive:

```toml
detamu = { version = "0.3", features = ["code", "surreal"] }
```

- `query`: generic snapshot filtering, traversal, and diffs;
- `runtime`: optional analyzer runtime discovery;
- `code`: the code ontology and code-aware query facade; implies `query`;
- `surreal`: in-memory SurrealDB and persistent SurrealKV storage;
- `full`: all facade integrations.

Specialized embedders may depend directly on crates such as `detamu-sdk`,
`detamu-source-git`, or a language adapter. The standalone CLI installs with:

```bash
# Once 0.3.0 is published:
cargo install --locked detamu-engine --version 0.3.0
```

## Preflight

From a clean commit with current stable Cargo, rustfmt, Clippy, Git,
Bash, curl and Python 3.8+, check exact versions on the public crates.io
sparse index and run the local preflight. Neither command uploads anything.
`pending` means the version is absent, not that it is reserved. A failed
lookup or yanked version stops the check; verify any existing release
before resuming.

```bash
./scripts/publish-crates.sh status
./scripts/publish-crates.sh check
```

Both validate workspace versions, internal requirements and the publish
order against Cargo metadata. `check` runs formatting, warning-denied
all-target/all-feature Clippy, default and all-feature tests, and facade
checks. `cargo package --workspace --locked --exclude detamu-index-and-query`
stages unpublished siblings
together and verifies the archives. Inspect `target/package/*.crate` for
registry-only internal dependencies, the SDK pin and the CLI binary.

## Shipping a release

Binary archives and crates.io are separate steps. The GitHub workflow publishes
the `detamu` binary only. crates.io stays on this script, run by hand, with no
registry token stored in the repository.

1. Land the version bump on `main`. `[workspace.package].version` and every
   internal `workspace.dependencies` pin must be the same value.
2. Tag that commit and push the tag. The tag must be `v` plus the workspace
   version (`v0.3.0` for workspace version `0.3.0`):

```bash
VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\([^"]*\)"/\1/p' Cargo.toml)"
git tag "v${VERSION}"
git push origin "v${VERSION}"
```

3. [`.github/workflows/release.yml`](../.github/workflows/release.yml) runs on
   that tag. It builds release archives for Linux x86_64 (`ubuntu-24.04`),
   macOS arm64, macOS x86_64 (`macos-15-intel`), and Windows x86_64, refuses a
   tag that does not match the workspace version, and publishes a GitHub
   Release containing the archives, `sha256sums.txt`, and generated notes.
   `workflow_dispatch` can rebuild an existing `v*` tag. An empty dispatch input
   builds the current ref and does not publish a release.
4. Authenticate with `cargo login` or `CARGO_REGISTRY_TOKEN` on the machine
   that will upload, then publish the crates from a clean checkout of the
   tagged commit:

```bash
DETAMU_PUBLISH=1 ./scripts/publish-crates.sh publish
```

The script publishes in dependency order and waits for each version to appear in
the crates.io index before publishing dependents. It refuses a dirty worktree and
requires the `DETAMU_PUBLISH=1` guard. Before each upload it checks the exact
`crate@version` in crates.io and skips it when already published. If crates.io
rate-limits or interrupts a release, wait for the reported retry time and run
the same command again; it resumes at the first unpublished crate. A failed
upload is also rechecked in case the registry accepted it but Cargo lost the
response. `examples/index-and-query` is `publish = false` and is left out.

The order is:

```text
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
```

After the crates are on the index, set `VERSION` as above, then run from
a directory outside the workspace:

```bash
cargo info "detamu@${VERSION}"
cargo info "detamu-engine@${VERSION}"
```

`scripts/install.sh` then installs the binary from the GitHub Release for that
tag.

## Medousa dependency

For the embedded indexing configuration checked by preflight, use:

```toml
detamu = { version = "0.3", default-features = false, features = ["code", "surreal"] }
detamu-source-git = "0.3"
detamu-language = "0.3"
detamu-language-rust = "0.3"
```

For runtime discovery as well, change the facade dependency to:

```toml
[dependencies]
detamu = { version = "0.3", features = ["code", "runtime", "surreal"] }
```

This does not install Lizard or language-server executables. Medousa Packages
continues to own those binaries and points Detamu at `{dataDir}` using
`DETAMU_RUNTIME_DIR`.

If Medousa needs to run indexing in-process, add the analyzer crates it actually
hosts rather than enabling a monolithic agent bundle:

```toml
detamu-code-coverage = "0.3"
detamu-language-lizard = "0.3"
detamu-language-rust = "0.3"
detamu-language-rust-analyzer = "0.3"
detamu-source-git = "0.3"
```

This preserves Detamu's hexagonal boundary: the facade supplies contracts and
composable implementations, while Medousa chooses the source, analyzers, package
lifecycle, and user workflow.
