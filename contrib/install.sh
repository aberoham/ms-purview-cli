#!/usr/bin/env bash
# Build, verify, sign and atomically install purview for the current user.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL_DIR="${PURVIEW_INSTALL_DIR:-$HOME/.local/bin}"
RELEASE_BIN="$REPO_ROOT/target/release/purview"
INSTALL_BIN="$INSTALL_DIR/purview"

cd "$REPO_ROOT"

# The commit that `purview version` prints is read from PURVIEW_BUILD_COMMIT
# at compile time. A value already supplied is kept; an empty one counts as
# unset. Otherwise it is the checkout's HEAD, with `-dirty` when the working
# tree differs from it. Nothing is recorded when git is missing, fails, or
# finds REPO_ROOT below the top of a checkout: a source archive unpacked
# inside another repository must not report that repository's commit. The
# function runs in a subshell, where git's repository variables (GIT_DIR and
# the like) are cleared, so that git finds the checkout from REPO_ROOT alone.
checkout_commit() (
  command -v git >/dev/null 2>&1 || return 0
  for name in $(git rev-parse --local-env-vars 2>/dev/null); do
    unset "$name"
  done
  prefix=$(git -C "$REPO_ROOT" rev-parse --show-prefix 2>/dev/null) || return 0
  [ -z "$prefix" ] || return 0
  head=$(git -C "$REPO_ROOT" rev-parse --verify --quiet 'HEAD^{commit}' 2>/dev/null) || return 0
  changes=$(git -C "$REPO_ROOT" status --porcelain 2>/dev/null) || return 0
  if [ -n "$changes" ]; then
    head="$head-dirty"
  fi
  printf '%s\n' "$head"
)

if [ -z "${PURVIEW_BUILD_COMMIT:-}" ]; then
  PURVIEW_BUILD_COMMIT=$(checkout_commit)
fi
if [ -n "$PURVIEW_BUILD_COMMIT" ]; then
  export PURVIEW_BUILD_COMMIT
  echo "==> Build commit: $PURVIEW_BUILD_COMMIT"
else
  unset PURVIEW_BUILD_COMMIT
  echo "==> Build commit: not recorded"
fi

echo "==> Running tests"
cargo test --all-targets --locked

echo "==> Building release binary"
cargo build --release --locked

if [ "$(uname -s)" = "Darwin" ]; then
  echo "==> Signing release binary"
  "$REPO_ROOT/contrib/resign.sh" "$RELEASE_BIN"
fi

echo "==> Smoke-testing release binary"
"$RELEASE_BIN" version >/dev/null
"$RELEASE_BIN" --help >/dev/null

mkdir -p "$INSTALL_DIR"
STAGED_BIN=$(mktemp "$INSTALL_DIR/.purview.install.XXXXXX")
cleanup() {
  rm -f "$STAGED_BIN"
}
trap cleanup EXIT

install -m 0755 "$RELEASE_BIN" "$STAGED_BIN"
if [ "$(uname -s)" = "Darwin" ]; then
  codesign --verify --strict "$STAGED_BIN"
fi
mv -f "$STAGED_BIN" "$INSTALL_BIN"
trap - EXIT

if [ "$(uname -s)" = "Darwin" ]; then
  codesign --verify --strict "$INSTALL_BIN"
fi
"$INSTALL_BIN" version >/dev/null

echo "installed: $INSTALL_BIN"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) echo "warning: $INSTALL_DIR is not on PATH" >&2 ;;
esac
