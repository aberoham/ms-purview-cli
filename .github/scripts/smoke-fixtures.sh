#!/usr/bin/env bash
# Runs a packaged purview on the generated fixtures (tests/generated.rs):
# the local commands of docs/SPEC.md section 11's release smoke tests, with
# no sign-in, no network and no configuration directory.
#
#   .github/scripts/smoke-fixtures.sh <purview binary> <fixtures directory>
#
# Each command must give its documented exit code; outputs go to a
# temporary directory and only their line counts are checked.
set -euo pipefail

purview="$1"
fixtures="$2"
out="$(mktemp -d)"
export PURVIEW_CONFIG_DIR="${out}/no-config"
items="${fixtures}/Items.1.001.zip"
report="${fixtures}/Reports-generated-export.zip"

# run <expected exit> <output file> <purview arguments...>
run() {
  local expected="$1" file="$2"
  shift 2
  local status=0
  "$purview" "$@" >"$file" || status=$?
  if [[ "$status" -ne "$expected" ]]; then
    echo "purview $1 $2 exited ${status}, expected ${expected}" >&2
    exit 1
  fi
}

# lines <file> <count>
lines() {
  local counted
  counted="$(wc -l <"$1" | tr -d ' ')"
  if [[ "$counted" -ne "$2" ]]; then
    echo "$(basename "$1") has ${counted} lines, expected $2" >&2
    exit 1
  fi
}

# contains <file> <text>
contains() {
  if ! grep -qF -- "$2" "$1"; then
    echo "$(basename "$1") lacks: $2" >&2
    exit 1
  fi
}

# v0.2.0: parse summary, and --no-write refusing a write before sign-in.
run 0 "${out}/summary.json" --json parse summary "${fixtures}/estimate.zip"
contains "${out}/summary.json" '"kind": "estimate"'
run 1 "${out}/refused.json" --no-write --json case create --topic smoke
contains "${out}/refused.json" '"code": "WriteRefused"'

# v0.3.0: parse items and parse profile on the export's report.
run 0 "${out}/items.jsonl" parse items "$report"
lines "${out}/items.jsonl" 12
run 0 "${out}/profile.json" --json parse profile "$report"
contains "${out}/profile.json" '"classes"'

# v0.4.0: export index joins every entry to its row.
run 0 "${out}/index.jsonl" export index "$items" --report "$report"
lines "${out}/index.jsonl" 12

# v0.5.0: export read, written to a file; two items have an error (exit 4).
run 4 "${out}/read.jsonl" export read "$items" --report "$report"
lines "${out}/read.jsonl" 12
contains "${out}/read.jsonl" '"joined":true'

if [[ -e "$PURVIEW_CONFIG_DIR" ]]; then
  echo "a local command created the configuration directory" >&2
  exit 1
fi
echo "smoke test on the generated fixtures passed"
