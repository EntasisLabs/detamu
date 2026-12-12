# Native SurrealDB 4.1 storage transition

Detamu 0.3.0 pins `surrealdb = "=4.1.0"` with `kv-mem` and `kv-surrealkv`,
without SDK defaults. A host passing a client directly must resolve that
same crate. Check `cargo tree -i surrealdb` and `cargo tree -i surrealdb-types`
in the final application. Memory stores have no on-disk migration.

## Moving from Detamu 0.2.x (SurrealDB 3.x)

`ensure_schema` updates Detamu field definitions **after** opening a database.
It is not a file-format converter. SurrealDB 4.1 guards against opening
legacy stores by default. Detamu does not opt in, remove a failed store,
or fall back to memory. Treat an open error as a stop condition.

1. Stop all writers and close the old engine. Back up the entire directory
   offline, including logs, and retain the old executable, namespace, database,
   analyzer settings, source revisions and external inputs. Verify restoration
   using the old binary on a separate copy. Record snapshot IDs, coverage,
   entity/relation counts and representative queries for comparison.
2. For reproducible indexes prefer a **new directory**. Run `detamu init NEW`,
   then `detamu index REPO NEW --revision OID` for each required revision with
   the same repository identity and analysis inputs. Reindexing cannot recover
   missing source, historical diagnostics, or unrelated application data.
   For non-reproducible or shared stores, keep the old system until a complete
   host-specific migration (including non-Detamu records) is validated.
3. If investigating the experimental converter, use a **disposable offline
   clone only** and a separate migration process. It can rewrite files
   irreversibly. Start again from a fresh clone after any failure. The
   embedded SDK needs explicit configuration (see below); do not enable
   this on normal application startup.
4. Reopen without the flag in a new process. Compare `snapshots`, `find`,
   `stats` and dependency queries, test replacement writes and another restart
   on staging data. Switch paths only after checking all required state.
5. To roll back, stop 4.x, isolate its directory and restart the old binary
   against an untouched 3.x backup. Never downgrade converted files. Plan to
   replay any writes since cutover separately; keeping writes paused through
   acceptance avoids that gap.

## Disposable fixture result (not a compatibility guarantee)

Detamu 0.2.0 with SurrealDB 3.2.3 / SurrealKV 0.21.2 indexed a two-function
Rust Git fixture (three entities, two relations). On separate offline copies:

- The Detamu CLI linked to SurrealDB 4.1.0 refused the directory both by default and with the suggested
  `SURREAL_EXPERIMENTAL_UPGRADE_FROM_3X=true` environment variable. The old
  CLI could still read the default-refused copy with identical `snapshots`.
- On a third copy a one-off Rust SDK probe passed
  `Config::default().datastore_option("experimental_upgrade_from_3x", true)`
  alongside the clone path to `Surreal::new::<SurrealKv>((path, config))`,
  awaited startup and `db.shutdown()`, then exited. The normal Detamu CLI
  reopened the converted directory without options. `snapshots` and Rust
  function `find` JSON matched 3.2.3 byte for byte. Reindexing the same OID
  and reopening preserved the query result. A fresh 4.1.0 rebuild also
  matched. This checks a small Detamu-only store, not arbitrary host data.

See [release prerequisites](PUBLISHING.md#surrealdb-4-release-gate).

## Native release dependency audit (0.3.0)

Cargo.lock covers more targets than the binaries we ship. SurrealDB 4.1.0
selects `jsonwebtoken` 11 with `aws_lc_rs` on native targets and `rust_crypto`
on WebAssembly. The latter pulls in `rsa` 0.9.10 (RUSTSEC-2023-0071),
`crypto-bigint` 0.5.5 (RUSTSEC-2026-0387) and `curve25519-dalek` 4.1.3
(RUSTSEC-2026-0620). None is in the locked CLI graph for the four native
release targets. This assessment does not cover WebAssembly or consumers
that enable other features through dependency unification.

Keep these alerts visible. The RSA fix requires `rsa` 0.10, outside the
range accepted by `jsonwebtoken` 11. Recheck when SurrealDB updates its JWT
dependency, and before adding targets or changing crypto features. Run
`cargo audit` and compare each target in `.github/workflows/release.yml`:

```sh
cargo tree --locked -p detamu-engine --target x86_64-unknown-linux-gnu --prefix none
cargo tree --locked --workspace --all-features --target wasm32-unknown-unknown -i rsa
```
