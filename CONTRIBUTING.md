# Contributing to purview

Instructions for an artificial intelligence (AI) coding agent working on this repository on someone's behalf.

## Before you change anything

- Read [AGENTS.md](AGENTS.md) first. It holds the full rules for architecture, command and output contracts, public-data limits, the write allow list, credential compatibility, Python use and service-claim evidence labels. Follow those rules; they are not repeated here.
- Start every change from an open issue (a bug report or change proposal) or an item in section 11 of [docs/SPEC.md](docs/SPEC.md). If the task is larger than a bug fix and has no issue, ask the user to open a **Change proposal** issue first.
- Keep each pull request to one logical change.
- Do not run the model reviews described in [AGENTS.md](AGENTS.md); the maintainer runs those.

## Docs and changelog

- If you add, remove or change a command or flag, update [docs/purview.1](docs/purview.1) to match the command tree.
- Add a bullet under `## Unreleased` in [CHANGELOG.md](CHANGELOG.md) for any user-visible change.

## Checks before opening a pull request

Run Cargo through rustup so `rust-toolchain.toml` selects Rust 1.100:

```bash
cargo fmt --all -- --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

While working on one area, `cargo test --test suite reads::` runs the tests of `tests/reads.rs` alone. List a new test file in `tests/suite.rs`.

Also run every check that applies to what you changed:

- **Public-data lint:** `cargo test --test fixture_lint` (always required, including documentation-only changes).
- **Manual page:** `cargo test --test man_page` and `mandoc -T lint docs/purview.1` (required for any change to commands, flags or [docs/purview.1](docs/purview.1)).
- **`.msg` cross-check:** when changing `src/msg/` or `export read`, run `uv run tests/scripts/msg-crosscheck.py` on generated fixtures (`PURVIEW_FIXTURES_DIR=<dir> cargo test --test generated -- --ignored`, then `purview export read`, using the flags in `.github/workflows/ci.yml`), or on an export the user may read with `--include-copilot`.
- **`.pst` cross-check:** when changing `src/pst/`, do the same with `uv run tests/scripts/pst-crosscheck.py`, which compares with libpff and needs records read with `--headers`.
- **Other areas:** for workflows, shell scripts, `contrib/create-purview-app.sh` or the macOS signing helper, run the checks listed under "Verification" in [AGENTS.md](AGENTS.md).
- **Diff check:** run `git diff --check` and inspect the full diff to confirm no credentials, tenant identifiers or real data were added.

## Posting issues and pull requests

Issue bodies, issue comments and pull request descriptions are public as soon as they are posted and are not scanned by continuous integration (CI).

1. Write the body to a file outside the repository.
2. Scan it with `PURVIEW_LINT_FILES=<file> cargo test --test fixture_lint -- --ignored`.
3. Remove by hand what the lint cannot catch: counts at tenant scale, field-test dates or search windows, and investigation details (see "Public repository data rules" in [AGENTS.md](AGENTS.md)).
4. Post the body with `--body-file`.

## Licence

Contributions are submitted under the MIT licence. See [LICENSE](LICENSE).
