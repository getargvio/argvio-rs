# Contributing to argvio-rs

Thanks for considering a contribution. This SDK is embedded in many downstream
CLI tools, so changes here have a wide blast radius: please read this before
opening a PR.

## Ground rules

- **No panics.** Every public method must contain panics internally and degrade
  to a no-op rather than crash the host CLI. `unwrap`, `expect` and `panic!` are
  denied by clippy outside tests. A PR that adds a public method must include a
  test that proves it doesn't panic on disabled, zero-value or malformed input.
- **No new dependencies without justification.** Every transitive dependency is a
  supply-chain and binary-size cost imposed on every vendor. If your change needs
  a new crate, say why in the PR description and why the standard library or an
  existing dependency (OpenTelemetry, clap) doesn't already cover it. The consent
  file's tiny JSON reader exists to avoid pulling in a JSON library.
- **The tier→field mapping is not yours to redefine.** The `cli.analytics.tier`
  allowlist mirrors a schema owned by the server repo (`schema/allowlist/v1.yaml`
  in `getargvio/argvio`). If you need to add or change a taxonomy field, get the
  server-side schema change merged first, then update this repo to match. Don't
  invent fields or tiers here. The names must also stay identical to
  [argvio-go](https://github.com/getargvio/argvio-go) and
  [argvio-node](https://github.com/getargvio/argvio-node).
- **Non-blocking is a hard requirement.** Anything on the hot path of a `record_*`
  call must be cheap and must not perform network or file I/O synchronously. The
  install ID file is read and written on the background worker for that reason.
- **Nothing the user typed reaches the wire.** Flag values, mistyped commands and
  error text are never parameters. A new API that takes free-form text needs a
  fixed vocabulary or the identifier validation in `taxonomy.rs`.
- **No `unsafe` outside `usage.rs`.** `unsafe_code` is denied for the workspace;
  `usage.rs` is the one audited exception (`getrusage`).

## Development

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
cargo fmt --all
cargo test -p argvio --release --test bench -- --ignored --nocapture   # per-call cost
```

The tests under `crates/argvio/tests` run a real client against an in-process
OTLP receiver (HTTP and gRPC) and decode what arrives, tier by tier. Prefer
adding to those over mocking the client.

## Supported versions

CI builds on the latest stable Rust. We track the current OpenTelemetry Rust
crates (`opentelemetry`, `opentelemetry_sdk`, `opentelemetry-otlp`), which share
one version number and break often: bump all three together. `argvio-clap` tracks
clap 4.

## Commit / PR style

- Keep PRs focused on one change.
- Explain *why*, not just *what*, in the PR description, especially for anything
  touching consent, tiering, or the worker queue.
- Add or update rustdoc on any public item you touch: this crate's docs are a
  public API surface other companies depend on.

## Releases

Releases are automated with [release-plz](https://release-plz.dev): please don't
bump versions, edit changelogs or tag releases in a PR.

- Write commits as [conventional commits](https://www.conventionalcommits.org)
  (`feat:`, `fix:`, `feat!:` for a breaking change). They decide the next
  version and become the changelog.
- On every push to `main`, release-plz opens or updates a release PR with the new
  versions and each crate's `CHANGELOG.md`. A maintainer reviews and merges it.
- Merging it publishes `argvio` and then `argvio-clap` to crates.io (in that
  order, since the second depends on the first) and creates a git tag and GitHub
  release for each.
- A breaking change to a library's public API fails the release PR
  (`cargo-semver-checks`) unless the version bump is a breaking one.

Maintainers: the repository needs a `CARGO_REGISTRY_TOKEN` secret (scopes
`publish-new` and `publish-update`), and Settings → Actions → General →
"Allow GitHub Actions to create and approve pull requests". See
`release-plz.toml` for the configuration.
