# Contributing to Rig Hub

Rig Hub is one native Rust app for your mouse, keyboard, cooler LCD, headset and mic on Linux.

## Build and test

On Debian/Ubuntu, install the build deps first:

```sh
sudo apt install libudev-dev pkg-config
```

Then build, test and lint:

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```

For a release binary: `cargo build --release`. The same commands work on Windows and macOS.

CI (`.github/workflows/ci.yml`) runs on every PR: `cargo build` and `cargo test`
on ubuntu-22.04, windows-latest and macos-15, plus `cargo clippy --all-targets -- -D warnings`
on Linux only. CI fails on any clippy warning, so run all three before opening a PR.

## Branches

`dev` is the default branch. Branch from `dev` and open PRs into `dev`.
`main` is prod: releases are a PR from `dev` into `main`. Don't open other PRs into `main`.

## Commits

Keep commits and PRs small and focused. Say what changed and why in the PR description.

AI-assisted PRs are welcome. Say so in the PR description (which tool or model).

## Reporting bugs

Open a GitHub issue at https://github.com/SusieeTheLinuxUser/rig-hub/issues with
steps to reproduce, what you expected, what happened, and your distro/version.
Security problems: open an issue without exploit details, or say so in the issue
and wait to be contacted.

## License

Contributions are under the repo's license, see [LICENSE](LICENSE) (GPL-3.0-or-later).
New code must be GPL-compatible.
