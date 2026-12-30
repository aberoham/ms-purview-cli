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
config_dir="${out}/no-config"
# Git Bash on Windows does not translate this variable for purview.exe, so
# both the binary and the check below get the Windows form of the path.
if command -v cygpath >/dev/null 2>&1; then
  config_dir="$(cygpath -m "$config_dir")"
fi
export PURVIEW_CONFIG_DIR="$config_dir"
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

# count <file> <text> <lines>: how many lines hold the text.
count() {
  local counted
  # 1 is no match; anything above is a failure to read.
  counted="$(grep -cF -- "$2" "$1" || [[ $? -eq 1 ]])"
  if [[ "$counted" -ne "$3" ]]; then
    echo "$(basename "$1") has ${counted} lines with $2, expected $3" >&2
    exit 1
  fi
}

# record <file> <entry> <text>: the record of the entry holds the text.
record() {
  local found
  found="$(grep -F -- "\"entry\":\"$2\"" "$1" || [[ $? -eq 1 ]])"
  if ! grep -qF -- "$3" <<<"$found"; then
    echo "$(basename "$1"): the record of $2 lacks $3" >&2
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
count "${out}/index.jsonl" '"joined":true' 12

# v0.5.0: export read, written to a file. Every item joins its row, and only
# item 12 (a Teams system message) has an error, so the run exits 4.
run 4 "${out}/read.jsonl" export read "$items" --report "$report"
lines "${out}/read.jsonl" 12
count "${out}/read.jsonl" '"joined":true' 12
count "${out}/read.jsonl" '"error":null' 11
record "${out}/read.jsonl" Exchange/Items/00000000000000000000000000000001.msg \
  '"body":"Moving orders-api on Monday."'
record "${out}/read.jsonl" Exchange/Items/0000000000000000000000000000000b.msg 'rich text"'
record "${out}/read.jsonl" Exchange/Items/0000000000000000000000000000000c.msg \
  '"error":"unsupportedClass"'

# The PST export: three files of 407 items each, every one joined and read.
pst="${fixtures}/PSTs.001.zip"
pst_report="${fixtures}/Reports-generated-pst-export.zip"
run 0 "${out}/pst-index.jsonl" export index "$pst" --report "$pst_report"
lines "${out}/pst-index.jsonl" 1221
count "${out}/pst-index.jsonl" '"joined":true' 1221
run 0 "${out}/pst-read.jsonl" export read "$pst" --report "$pst_report"
lines "${out}/pst-read.jsonl" 1221
count "${out}/pst-read.jsonl" '"joined":true' 1221
count "${out}/pst-read.jsonl" '"error":null' 1221
# Each item once: the pairs of file and item, repeats left out.
grep -oE '"(entry|item)":"[^"]*"' "${out}/pst-read.jsonl" | paste - - | sort -u >"${out}/pst-items.txt"
lines "${out}/pst-items.txt" 1221
count "${out}/pst-read.jsonl" '"folder":"Inbox/Projects/Été"' 3

if [[ -e "$PURVIEW_CONFIG_DIR" ]]; then
  echo "a local command created the configuration directory" >&2
  exit 1
fi
echo "smoke test on the generated fixtures passed"
