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
        [--strict] [--expect-error ENTRY=CODE]...

Reads every .msg in the items zip with extract-msg, from memory, and compares
subject, sender address, To and CC addresses (local parts, as sets), sent time
and body text with the records `purview export read` wrote for the same zip.
The body compared is the HTML body's text unless it is only white space,
else the text body, as `export read` chooses; the HTML is decoded with its code page. Body
text is compared as lower-case words: equal under --strict (for generated
items), otherwise at least 80% alike, because the two readers turn HTML into
text differently. A field empty in both readers is counted apart, not as
agreeing. Prints counts only, never a value, so it can run on a private
export: items compared, agreements and differences per field, and items
either reader could not read.

Exits 1 when a field differs on an item both readers read; an entry has no
record, more than one, or a record names no entry in the zip; extract-msg
cannot read an item or a field (apart from an item `export read` gives as
`unsupportedClass`, the one exemption in docs/SPEC.md section 8.7); no field
was compared at all; or, when any --expect-error is given, a record's error
is not the one expected for its entry (none for an entry not named). Under
--strict it also exits 1 when a field never agreed on any item, or when an
item was counted apart for a reason seen in real exports (a sender with no
SMTP address, a sender in another domain, recipients without addresses),
because generated items have none.

The shipped binary never needs this script or Python (AGENTS.md).
"""

import argparse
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


# The error codes `export read` writes; any other value is counted as
# "other", so that a record's text never reaches the output.
ERRORS = {
    "attachmentOnly",
    "bodyDecode",
    "cfbInvalid",
    "emptyBody",
    "entryTooLarge",
    "entryUnreadable",
    "noBody",
    "redactionFailed",
    "rtfOnly",
    "unsupportedClass",
}


# Windows code pages whose Python codec is not `cp<number>`.
CODECS = {
    # utf-8-sig drops a byte-order mark, as encoding_rs does.
    65001: "utf-8-sig",
    1200: "utf-16-le",
    1201: "utf-16-be",
    10000: "mac_roman",
    10007: "mac_cyrillic",
    20127: "ascii",
    20866: "koi8_r",
    21866: "koi8_u",
    50220: "iso2022_jp",
    50221: "iso2022_jp",
    50222: "iso2022_jp",
    51932: "euc_jp",
    54936: "gb18030",
    28603: "iso8859_13",
    28605: "iso8859_15",
    **{28590 + n: f"iso8859_{n}" for n in range(1, 10)},
}


def html_source(message):
    """The HTML body as text: a binary PidTagHtml decoded with
    PidTagInternetCodepage (UTF-8 when it is missing), by Python's codecs
    rather than by guessing. An unknown code page is an error, so the body
    counts as unread."""
    raw = message.htmlBody
    if not isinstance(raw, bytes):
        return raw
    prop = message.props.get("3FDE0003")
    codepage = prop.value if prop is not None else 65001
    return raw.decode(CODECS.get(codepage, f"cp{codepage}"))


def html_text(raw):
    """An HTML body as rough text, for the word comparison."""
    raw = re.sub(r"(?is)<(head|style|script)\b.*?</\1\s*>|<!--.*?-->", " ", raw or "")
    return html.unescape(re.sub(r"<[^>]+>", " ", raw))


def their_body(message):
    """The HTML body's text when it is not only white space, else the text
    body, as `export read` chooses."""
    if message.htmlBody:
        text = html_text(html_source(message))
        if text.strip():
            return text
    return message.body or ""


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
        "body": lambda: their_body(message),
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


# The fields compared, and the outcomes counted apart that only real exports
# explain; --strict refuses them.
FIELDS = ("subject", "sent", "from", "to", "cc", "body")
APART = (
    "from: no SMTP address in either",
    "from: same local part, other domain",
    "to: no SMTP addresses from extract-msg",
    "cc: no SMTP addresses from extract-msg",
)


def compare_body(record, their_body, counts, exact):
    ours_body = (record.get("body") or "").strip()
    if their_body.strip():
        if exact:
            return bool(ours_body) and words(ours_body) == words(their_body)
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


def compare(record, theirs, counts, exact):
    """Counts each field of one item as agreeing, differing, or apart. A
    field extract-msg could not read (None) is counted as such."""
    comparers = {
        "subject": lambda value: compare_text(record, "subject", value, counts),
        "sent": lambda value: compare_text(record, "sent", value, counts),
        "from": lambda value: compare_from(record, value, counts),
        "to": lambda value: compare_recipients(record, "to", value, counts),
        "cc": lambda value: compare_recipients(record, "cc", value, counts),
        "body": lambda value: compare_body(record, value, counts, exact),
    }
    for field, compare_field in comparers.items():
        if theirs[field] is None:
            counts[f"extract-msg could not read {field}"] += 1
            continue
        same = compare_field(theirs[field])
        if same is not None:
            counts[f"{field}: {'agree' if same else 'differ'}"] += 1


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("zip_path", metavar="items.zip")
    parser.add_argument("jsonl_path", metavar="export-read.jsonl")
    parser.add_argument("--strict", action="store_true")
    parser.add_argument(
        "--expect-error", action="append", default=[], metavar="ENTRY=CODE"
    )
    args = parser.parse_args(argv)
    expected = {}
    for pair in args.expect_error:
        entry, separator, code = pair.partition("=")
        if not separator or not entry or code not in ERRORS:
            parser.error("--expect-error takes ENTRY=CODE with a known error code")
        expected[entry] = code
    return args, expected


def read_records(jsonl_path, counts):
    """The messages' records by entry: what is only listed is not compared. A
    repeated entry is counted and keeps its first record."""
    ours = {}
    with open(jsonl_path, encoding="utf-8") as handle:
        for line in handle:
            record = json.loads(line)
            if record["kind"] != "message":
                counts["listed, not compared"] += 1
            elif record["entry"] in ours:
                counts["records repeated"] += 1
            else:
                ours[record["entry"]] = record
    return ours


def check_error(record, expected, counts):
    error = record.get("error")
    if error:
        label = error if error in ERRORS else "other"
        counts[f"export read error: {label}"] += 1
    if expected is not None and error != expected.get(record["entry"]):
        counts["export read error not as expected"] += 1


def main(argv):
    args, expected = arguments(argv)
    counts = Counter()
    ours = read_records(args.jsonl_path, counts)
    with zipfile.ZipFile(args.zip_path) as archive:
        names = [
            name
            for name in archive.namelist()
            if name.lower().endswith(".msg") and not name.startswith("SharePoint/")
        ]
        counts["records for no entry"] += len(set(ours) - set(names))
        counts["expected errors for no entry"] += len(set(expected) - set(names))
        for name in names:
            counts["items"] += 1
            record = ours.get(name)
            if record is None:
                counts["missing from export read"] += 1
                continue
            check_error(record, expected or None, counts)
            try:
                message = extract_msg.openMsg(io.BytesIO(archive.read(name)))
            except Exception:  # noqa: BLE001 - any failure is a count
                if record.get("error") == "unsupportedClass":
                    counts["extract-msg could not read: unsupportedClass"] += 1
                else:
                    counts["extract-msg could not read"] += 1
                continue
            compare(record, their_fields(message), counts, args.strict)
    for key in sorted(key for key in counts if counts[key]):
        print(f"{key}: {counts[key]}")
    failed = (
        any(key.endswith(": differ") for key in counts)
        or any(
            counts[key]
            for key in (
                "missing from export read",
                "records repeated",
                "records for no entry",
                "expected errors for no entry",
                "export read error not as expected",
            )
        )
        or any(
            key.startswith("extract-msg could not read")
            for key in counts
            if not key.endswith(": unsupportedClass")
        )
        or not any(key.endswith(": agree") for key in counts)
        or (
            args.strict
            and (
                any(not counts[f"{field}: agree"] for field in FIELDS)
                or any(counts[key] for key in APART)
            )
        )
    )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
