# /// script
# requires-python = ">=3.11"
# dependencies = ["libpff-python==20261030"]
#
# [tool.uv]
# exclude-newer = "2026-11-20T00:00:00Z"
# ///
"""Cross-check `purview export read` against libpff (development only).

    uv run tests/scripts/pst-crosscheck.py <PSTs.zip> <export-read.jsonl>
        [--strict]

Reads every .pst file in the zip with libpff and compares each message with
the record `purview export read` wrote for it: that both readers list the
same items, and each item's folder, class, Internet message ID, subject,
sender, recipients in order, times, attachments (name, size and whether it
is a message), transport headers when the records have them (--headers), and
the words of its body. libpff gives a body taken from RTF as RTF only, so
that one is counted apart. Its binding does not open an attached message,
but gives the block of its properties: the class, subject and ID that
`export read` gives for the message must be in it.

Body words must be equal under --strict (for generated items), otherwise at
least 80% alike, because the two readers turn HTML into text differently. A
text that holds a web address, which `export read` shortens, is counted
apart when it differs. Prints counts only, never a value, so it can run on a
private export. Each .pst is copied to a temporary directory while it is
read.

Exits 1 when a field differs, an item is in one reader only, libpff cannot
read an item, or nothing was compared; and under --strict when an item has
an error, a field never agreed on any item, or one differs in a web address.

The shipped binary never needs this script or Python (AGENTS.md).
"""

import argparse
import html
import json
import re
import shutil
import sys
import tempfile
import zipfile
from collections import Counter
from concurrent.futures import ProcessPoolExecutor
from datetime import UTC, datetime
from pathlib import Path

import pypff

FIELDS = (
    "folder",
    "class",
    "internetMessageId",
    "subject",
    "from",
    "to",
    "cc",
    "bcc",
    "sent",
    "received",
    "attachments",
    "attached messages",
    "body",
)

# Windows code pages whose Python codec is not `cp<number>`.
CODECS = {
    65001: "utf-8-sig",
    1200: "utf-16-le",
    1201: "utf-16-be",
    10000: "mac_roman",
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


def words(text):
    return re.sub(r"[^\w@.]+", " ", text or "").strip().lower().split()


def html_text(raw):
    """An HTML body as rough text, for the word comparison, with what an
    image says it shows."""
    raw = re.sub(r"(?is)<(head|style|script)\b.*?</\1\s*>|<!--.*?-->", " ", raw)
    raw = re.sub(r"(?is)<img\b[^>]*?\balt\s*=\s*[\"']([^\"'>]*)[^>]*>", r" \1 ", raw)
    return html.unescape(re.sub(r"<[^>]+>", " ", raw))


def entries(record_set):
    return {e.entry_type: e for e in record_set.entries if e.entry_type is not None}


def properties(item):
    found = {}
    for n in range(item.number_of_record_sets):
        found |= entries(item.get_record_set(n))
    return found


def text(found, *ids):
    """The first property of `ids` that holds text."""
    for wanted in ids:
        entry = found.get(wanted)
        if entry is not None and entry.data:
            value = (entry.get_data_as_string() or "").rstrip("\0")
            if value:
                return value
    return None


def moment(found, wanted):
    """A time as `export read` writes it, to the second."""
    entry = found.get(wanted)
    ticks = int.from_bytes(entry.data[:8], "little") if entry and entry.data else 0
    if not ticks:
        return None
    seconds = ticks // 10**7 - 11_644_473_600
    return datetime.fromtimestamp(seconds, UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def number(found, wanted, default=0):
    entry = found.get(wanted)
    return entry.get_data_as_integer() if entry is not None else default


def recipients(message):
    """Each kind's names and addresses, in the table's order."""
    kinds = {1: [], 2: [], 3: []}
    table = message.recipients
    for n in range(table.number_of_record_sets if table is not None else 0):
        found = entries(table.get_record_set(n))
        kind = kinds.get(number(found, 0x0C15, 1) & 0xF)
        if kind is not None:
            kind.append([text(found, 0x3001), text(found, 0x39FE, 0x3003)])
    return kinds


def attachments(message):
    listed, blocks = [], []
    for n in range(message.number_of_attachments):
        attachment = message.get_attachment(n)
        found = properties(attachment)
        embedded = number(found, 0x3705) == 5
        name = text(found, 0x3707, 0x3704, 0x3001)
        listed.append([name, embedded, None if embedded else attachment.size])
        if embedded:
            blocks.append(attachment.read_buffer(attachment.size))
    return listed, blocks


def body(message, found):
    raw = message.html_body
    if raw:
        codepage = number(found, 0x3FDE, 65001)
        codec = CODECS.get(codepage, f"cp{codepage}")
        shown = html_text(raw.decode(codec, "replace"))
        if shown.strip():
            return shown
    return text(found, 0x1000) or ""


def read_message(message, folder):
    found = properties(message)
    subject = text(found, 0x37)
    if subject and subject[0] == "\x01":
        # Two characters that say how long the prefix is.
        subject = subject[2:] or None
    kinds = recipients(message)
    listed, blocks = attachments(message)
    return {
        "folder": folder,
        "class": text(found, 0x1A),
        "internetMessageId": text(found, 0x1035),
        "subject": subject,
        "from": [text(found, 0x42), text(found, 0x5D02, 0x65)],
        "to": kinds[1],
        "cc": kinds[2],
        "bcc": kinds[3],
        "sent": moment(found, 0x39),
        "received": moment(found, 0x0E06),
        "headers": text(found, 0x7D),
        "attachments": listed,
        "body": body(message, found),
    }, blocks


def same_words(ours, theirs, exact):
    ours, theirs = words(ours), words(theirs)
    if exact or not ours or not theirs:
        return ours == theirs
    shared = (Counter(ours) & Counter(theirs)).total()
    return 2 * shared >= 0.8 * (len(ours) + len(theirs))


def holds(block, message):
    """Whether an attached message's own short texts are in its block."""
    if message is None:
        return False
    texts = [message.get(key) for key in ("class", "internetMessageId", "subject")]
    return all(value.encode("utf-16-le") in block for value in texts if value)


def compare(record, theirs, blocks, counts, exact):
    def tally(field, same, value=""):
        if not same and re.search("https?:", json.dumps(value)):
            counts[f"{field}: apart, holds a web address"] += 1
        else:
            counts[f"{field}: {'agree' if same else 'differ'}"] += 1

    if record.get("error"):
        counts["items with an error"] += 1
    people = {
        key: [[m["name"], m["address"]] for m in record.get(key) or []]
        for key in ("to", "cc", "bcc")
    }
    sender = record.get("from") or {}
    ours = {
        **record,
        **people,
        "from": [sender.get("name"), sender.get("address")],
        "attachments": [
            [a["name"], a["embedded"], None if a["embedded"] else a["size"]]
            for a in record.get("attachments") or []
        ],
    }
    for field in FIELDS:
        if field in ("body", "attached messages"):
            continue
        a, b = ours.get(field), theirs[field]
        if not a and not b or a == b == [None, None]:
            counts[f"{field}: empty in both"] += 1
        else:
            tally(field, a == b, b)
    if record.get("headers"):
        tally(
            "headers",
            words(record["headers"]) == words(theirs["headers"]),
            theirs["headers"],
        )
    attached = [a["message"] for a in record.get("attachments") or [] if a["embedded"]]
    for block, message in zip(blocks, attached, strict=False):
        tally("attached messages", holds(block, message))
    if record.get("bodySource") == "rtf" or not theirs["body"].strip():
        found = "from RTF" if record.get("body") else "empty in both"
        counts[f"body: {found}"] += 1
    elif record.get("bodyTruncated") or record.get("quotedCut"):
        counts["body: cut"] += 1
    else:
        tally("body", same_words(record.get("body"), theirs["body"], exact))


def read_file(path, records, exact):
    """Compares one .pst with its records, by item."""
    counts = Counter()
    file = pypff.file()
    file.open(str(path))
    folders = [(file.get_root_folder(), None)]
    while folders:
        folder, name = folders.pop()
        for n in range(folder.number_of_sub_folders):
            held = folder.get_sub_folder(n)
            folders.append((held, "/".join(filter(None, [name, held.name]))))
        for n in range(folder.number_of_sub_messages):
            message = folder.get_sub_message(n)
            counts["items"] += 1
            record = records.pop(f"{message.identifier:08x}", None)
            if record is None:
                counts["items only libpff lists"] += 1
                continue
            try:
                theirs, blocks = read_message(message, name)
            except Exception:  # noqa: BLE001 - any failure is a count
                counts["items libpff could not read"] += 1
                continue
            compare(record, theirs, blocks, counts, exact)
    for record in records.values():
        # An item that no folder gives, which libpff calls an orphan.
        apart = record.get("folder") is None
        counts[f"items only export read lists{', in no folder' if apart else ''}"] += 1
    file.close()
    return counts


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("zip_path", metavar="PSTs.zip")
    parser.add_argument("jsonl_path", metavar="export-read.jsonl")
    parser.add_argument("--strict", action="store_true")
    args = parser.parse_args(argv)
    counts, ours = Counter(), {}
    with open(args.jsonl_path, encoding="utf-8") as handle:
        for line in handle:
            record = json.loads(line)
            if record.get("item"):
                items = ours.setdefault(record["entry"], {})
                counts["records repeated"] += record["item"] in items
                items[record["item"]] = record
    with (
        tempfile.TemporaryDirectory() as folder,
        zipfile.ZipFile(args.zip_path) as archive,
        ProcessPoolExecutor(4) as pool,
    ):
        jobs = []
        for n, info in enumerate(archive.infolist()):
            if not info.filename.lower().endswith(".pst"):
                continue
            path = Path(folder, f"{n}.pst")
            with archive.open(info) as source, path.open("wb") as copy:
                shutil.copyfileobj(source, copy, 1 << 20)
            records = ours.pop(info.filename, {})
            jobs.append(pool.submit(read_file, path, records, args.strict))
        for job in jobs:
            counts += job.result()
    counts["records of no file in the zip"] += sum(map(len, ours.values()))
    for key in sorted(key for key in counts if counts[key]):
        print(f"{key}: {counts[key]}")
    wrong = [
        key
        for key in counts
        if counts[key]
        and (
            key.endswith(": differ")
            or key
            in (
                "items only libpff lists",
                "items only export read lists",
                "items libpff could not read",
                "records of no file in the zip",
                "records repeated",
            )
            or args.strict
            and (key == "items with an error" or ": apart" in key)
        )
    ]
    missing = args.strict and any(not counts[f"{field}: agree"] for field in FIELDS)
    return 1 if wrong or missing or not counts["class: agree"] else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
