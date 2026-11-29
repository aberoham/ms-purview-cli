# /// script
# requires-python = ">=3.11"
# dependencies = ["extract-msg==0.55.0"]
#
# [tool.uv]
# # Packages published after this instant are not used, so extract-msg's own
# # dependencies (RTFDE, olefile and the rest) resolve the same way each run.
# exclude-newer = "2026-11-20T00:00:00Z"
# ///
"""Cross-check `purview export read` against extract-msg (development only).

    uv run tests/scripts/msg-crosscheck.py <items.zip> <export-read.jsonl>

Reads every .msg in the items zip with extract-msg, from memory, and compares
subject, sender address, To and CC addresses (local parts, as sets), sent time
and body text with the records `purview export read` wrote for the same zip.
A field empty in both readers is counted apart, not as agreeing. Prints counts
only, never a value, so it can run on a private export: items compared,
agreements and differences per field, and items either reader could not read.
Exits 1 when a field differs on an item both readers read, a record is
missing, extract-msg cannot read an item or a field (apart from an item
`export read` gives as `unsupportedClass`, the one exemption in
docs/SPEC.md section 8.7), or no field was compared at all.

The shipped binary never needs this script or Python (AGENTS.md).
"""

import difflib
import html
import io
import json
import re
import sys
import zipfile
from collections import Counter
from datetime import UTC
from email.utils import getaddresses

import extract_msg


def words(text):
    return re.sub(r"\s+", " ", re.sub(r"[^\w@.]+", " ", text or "")).strip().lower()


def html_text(raw):
    """extract-msg's HTML body as rough text, for the word comparison."""
    if isinstance(raw, bytes):
        raw = raw.decode("utf-8", "replace")
    raw = re.sub(r"(?is)<(head|style|script)\b.*?</\1\s*>|<!--.*?-->", " ", raw or "")
    return html.unescape(re.sub(r"<[^>]+>", " ", raw))


def their_fields(message):
    """The fields compared, each read on its own: a field extract-msg cannot
    read is None, and the others are still compared."""
    getters = {
        # extract-msg keeps a trailing NUL that the format pads with.
        "subject": lambda: (message.subject or "").rstrip("\0"),
        "from": lambda: message.sender or "",
        "to": lambda: message.to or "",
        "cc": lambda: message.cc or "",
        # The same instant, which extract-msg gives in local time.
        "sent": lambda: (
            message.date.astimezone(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
            if message.date
            else ""
        ),
        "body": lambda: message.body or html_text(message.htmlBody),
    }
    fields = {}
    for field, get in getters.items():
        try:
            fields[field] = get()
        except Exception:  # noqa: BLE001 - any failure is a count
            fields[field] = None
    return fields


def address(mailbox):
    return (mailbox or {}).get("address") or ""


def recipients(listed):
    """An extract-msg header string split at each `;` outside quotes, where
    a backslash escapes the next character."""
    parts, current, quoted, escaped = [], [], False, False
    for char in listed or "":
        if escaped:
            escaped = False
        elif char == "\\":
            escaped = True
        elif char == '"':
            quoted = not quoted
        elif char == ";" and not quoted:
            parts.append("".join(current))
            current = []
            continue
        current.append(char)
    parts.append("".join(current))
    return parts


def addresses_in(listed):
    """The addresses in an extract-msg header string, lower case."""
    return {addr.lower() for _, addr in getaddresses(recipients(listed)) if "@" in addr}


def locals_in(listed):
    """The local parts of the addresses in an extract-msg header string,
    whose recipients are separated by `;`."""
    return {
        addr.split("@")[0].lower()
        for _, addr in getaddresses(recipients(listed))
        if "@" in addr
    }


def compare_from(record, their_listed, counts):
    """True or False when the senders were compared, None when counted apart."""
    ours_from = address(record.get("from")).lower()
    their_from = addresses_in(their_listed)
    if ours_from.startswith("/") and not their_from:
        # No SMTP sender: the Exchange address against a display name.
        counts["from: no SMTP address in either"] += 1
    elif (
        "@" in ours_from
        and their_from
        and {ours_from} != their_from
        and {ours_from.split("@")[0]} == {a.split("@")[0] for a in their_from}
    ):
        # `from` (PidTagSentRepresentingSmtpAddress) against extract-msg's
        # sender, the From header's address, which can be the same mailbox in
        # another of its domains (Observed). Counted apart: neither agreement
        # nor a failure.
        counts["from: same local part, other domain"] += 1
    elif ours_from or their_from:
        return {ours_from} == their_from
    else:
        counts["from: empty in both"] += 1
    return None


def compare_recipients(record, field, their_listed, counts):
    """A recipient can be shown under another of its addresses, so the local
    parts are compared, as sets."""
    ours_set = {
        address(m).split("@")[0].lower() for m in record.get(field) or [] if address(m)
    }
    theirs_set = locals_in(their_listed)
    if not theirs_set and their_listed.strip():
        # extract-msg shows display names only.
        counts[f"{field}: no SMTP addresses from extract-msg"] += 1
    elif ours_set or theirs_set:
        return ours_set == theirs_set
    else:
        counts[f"{field}: empty in both"] += 1
    return None


def compare_body(record, their_body, counts):
    ours_body = (record.get("body") or "").strip()
    if their_body.strip():
        ratio = difflib.SequenceMatcher(
            None, words(ours_body), words(their_body), autojunk=False
        ).ratio()
        return bool(ours_body) and ratio >= 0.8
    if ours_body:
        # A body only one reader found is a difference.
        return False
    counts["body: empty in both"] += 1
    return None


def compare_text(record, field, theirs, counts):
    ours = record.get(field) or ""
    if ours or theirs:
        return ours == theirs
    counts[f"{field}: empty in both"] += 1
    return None


def compare(record, theirs, counts):
    """Counts each field of one item as agreeing, differing, or apart. A
    field extract-msg could not read (None) is counted as such."""
    comparers = {
        "subject": lambda value: compare_text(record, "subject", value, counts),
        "sent": lambda value: compare_text(record, "sent", value, counts),
        "from": lambda value: compare_from(record, value, counts),
        "to": lambda value: compare_recipients(record, "to", value, counts),
        "cc": lambda value: compare_recipients(record, "cc", value, counts),
        "body": lambda value: compare_body(record, value, counts),
    }
    for field, compare_field in comparers.items():
        if theirs[field] is None:
            counts[f"extract-msg could not read {field}"] += 1
            continue
        same = compare_field(theirs[field])
        if same is not None:
            counts[f"{field}: {'agree' if same else 'differ'}"] += 1


def main(argv):
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    zip_path, jsonl_path = argv
    ours = {}
    with open(jsonl_path, encoding="utf-8") as handle:
        for line in handle:
            record = json.loads(line)
            ours[record["entry"]] = record
    counts = Counter()
    with zipfile.ZipFile(zip_path) as archive:
        for name in archive.namelist():
            if not name.lower().endswith(".msg"):
                continue
            counts["items"] += 1
            record = ours.get(name)
            if record is None:
                counts["missing from export read"] += 1
                continue
            if record.get("error"):
                counts["export read error: " + record["error"]] += 1
            try:
                message = extract_msg.openMsg(io.BytesIO(archive.read(name)))
            except Exception:  # noqa: BLE001 - any failure is a count
                if record.get("error") == "unsupportedClass":
                    counts["extract-msg could not read: unsupportedClass"] += 1
                else:
                    counts["extract-msg could not read"] += 1
                continue
            compare(record, their_fields(message), counts)
    for key in sorted(counts):
        print(f"{key}: {counts[key]}")
    failed = (
        any(key.endswith(": differ") for key in counts)
        or counts["missing from export read"]
        or any(
            key.startswith("extract-msg could not read")
            for key in counts
            if not key.endswith(": unsupportedClass")
        )
        or not any(key.endswith(": agree") for key in counts)
    )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
