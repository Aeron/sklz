# Building

Building Sklz requires Rust 1.89 or later and a native build toolchain.
Sklz needs `git` on your `PATH` when using Git repositories as skill sources.

Supported release targets:

- Linux x86-64: `x86_64-unknown-linux-gnu`
- Linux ARM64: `aarch64-unknown-linux-gnu`
- Apple Silicon macOS: `aarch64-apple-darwin`

## Prebuilt binaries

Download the archive for your platform from the
[releases page](https://github.com/Aeron/sklz/releases), extract it, and put
`sklz` on your `PATH`. Release CI smoke-tests the archives on Ubuntu 24.04
and macOS 15. Older runtime versions are not verified by release CI.

The Homebrew formula is maintained separately in
[`Aeron/homebrew-tap`](https://github.com/Aeron/homebrew-tap).

## Install with Cargo

```sh
cargo install --locked sklz
```

Cargo's binary directory must be on your `PATH` to run `sklz`.

## Build from source

Clone the repository and build:

```sh
git clone https://github.com/Aeron/sklz.git
cd sklz
cargo build --release --locked
```

Cargo writes the release binary to `target/release/sklz` by default.
To install it into Cargo's binary directory instead:

```sh
cargo install --path . --locked
```

## Development

With [just](https://just.systems/) installed, run `just` to list available
commands.

```sh
just check
just release
just install
just run --help
just test
```

`just check` checks formatting, runs Clippy on all targets, and runs tests.
Build, install, lint, and test recipes forward extra arguments to Cargo.
`just run` forwards them to Sklz.

## Releases

Wait for the Testing run from a push to `main` to pass on the release commit,
then push a bare version tag matching `Cargo.toml`, such as `1.0.0`. The
Release workflow checks that exact commit and smoke-tests all three archives
before publishing the GitHub release. It then publishes to crates.io. Do not
create the GitHub release by hand.

Use **Re-run failed jobs** to retry a failure. If the staged archives have
expired before the GitHub release is published, rerun all jobs or dispatch the
workflow on the tag (for example, `gh workflow run release.yml --ref 1.0.0`).
If only crates.io publication failed, rerun that job without recreating the
GitHub release.
