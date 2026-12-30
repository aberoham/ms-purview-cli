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

Reads every .pst file of mail in the zip with libpff and compares each message with
the record `purview export read` wrote for it: that both readers list the
same items, and each item's folder, class, Internet message ID, subject,
from and sender, recipients in order, times, attachments (name, size but
for a message, and whether it is one), transport headers (so `export read` needs --headers, and
--include-copilot when it holds such conversations), and the
words of its body. libpff gives no recipients or attachments for an item whose class
it does not know, such as a Teams message, which is counted apart. libpff gives a body taken from RTF as RTF only, so that one
is counted apart, when libpff finds an RTF property too. Its binding does not open
an attached message, but gives the first block of its properties: the class,
subject and ID that `export read` gives for the message must be in it. That
shows where they came from, not that nothing is missing.

Body words must be equal under --strict (for generated items), otherwise at
least 80% alike, which is counted apart, because the two readers turn HTML into
text differently. A
text that agrees only once each web address is left out, since `export read`
shortens them, is counted apart. Prints counts only, never a value, so it can
run on a private export; a failure gives the kind of its exception alone.
Counted apart too, and not as agreeing: a field empty in both readers, a body
that --cut-quoted or --max-body-chars cut, and a message with an error. So is an attached message whose properties need more than that first block.
Each .pst is copied to a temporary directory until it is read: a run that is
killed leaves the copies there.

Exits 1 when a field differs, an item is in one reader only, libpff cannot
read an item or a file, or nothing was compared; and under --strict when an
item or an attached message has an error, a field never agreed on any item,
a body was cut, or a text differs in a web address.

The shipped binary never needs this script or Python (AGENTS.md).
"""

import argparse
import codecs
import html
import json
import operator
import re
import shutil
import sys
import tempfile
import warnings
import zipfile
from collections import Counter
from concurrent.futures import ProcessPoolExecutor, wait
from datetime import UTC, datetime
from functools import partial
from itertools import zip_longest
from pathlib import Path

import pypff

# A warning can name a file in the zip, so it is an error, which cannot.
warnings.simplefilter("error")

FIELDS = (
    "folder",
    "class",
    "internetMessageId",
    "subject",
    "from",
    "sender",
    "to",
    "cc",
    "bcc",
    "headers",
    "sent",
    "received",
    "attachments",
    "attached messages",
    "body",
)

# A time that Python cannot hold.
LATE = "after the year 9999"

# Windows code pages whose Python codec is not `cp<number>`.
CODECS = {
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


def words(text):
    return re.sub(r"[^\w@.]+", " ", text or "").strip().lower().split()


def html_text(raw):
    """An HTML body as rough text, for the word comparison, with what an
    image says it shows."""
    raw = re.sub(r"(?is)<(head|style|script)\b.*?</\1\s*>|<!--.*?-->", " ", raw)
    raw = re.sub(r"(?is)<img\b[^>]*?\balt\s*=\s*[\"']([^\"'>]*)[^>]*>", r" \1 ", raw)
    return html.unescape(re.sub(r"<[^>]+>", " ", raw))


def decoded(data, codepage):
    """Text in a Windows code page; one Python has no codec for is read as
    UTF-8, as the tool does."""
    codec = CODECS.get(codepage, f"cp{codepage}")
    try:
        codecs.lookup(codec)
    except LookupError:
        codec = "utf-8"
    return data.decode(codec, "replace")


def entries(record_set, codepage=1252):
    """The properties by id, and under "codepage" that of 8-bit text."""
    found = {e.entry_type: e for e in record_set.entries if e.entry_type is not None}
    return found | {"codepage": codepage}


def properties(item, codepage=1252):
    found = {"codepage": codepage}
    for n in range(item.number_of_record_sets):
        found |= entries(item.get_record_set(n), codepage)
    return found


def text(found, *ids):
    """The first property of `ids` that holds text."""
    for wanted in ids:
        entry = found.get(wanted)
        if entry is not None and entry.data:
            # Not libpff's own conversion, which refuses half a character.
            if entry.value_type == 0x1F:
                value = entry.data.decode("utf-16-le", "replace")
            else:
                value = decoded(entry.data, found["codepage"])
            if value := value.rstrip("\0"):
                return value
    return None


def moment(found, wanted):
    """A time as `export read` writes it, to the second."""
    entry = found.get(wanted)
    ticks = int.from_bytes(entry.data[:8], "little") if entry and entry.data else 0
    if not ticks:
        return None
    seconds = ticks // 10**7 - 11_644_473_600
    try:
        return datetime.fromtimestamp(seconds, UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    except (OverflowError, ValueError):
        return LATE


def number(found, wanted, default=0):
    entry = found.get(wanted)
    return entry.get_data_as_integer() if entry is not None else default


def same_time(ours, theirs):
    """Python has no year after 9999, which the tool writes with a sign."""
    return (ours or "").startswith("+") if theirs == LATE else ours == theirs


def recipients(message, codepage):
    """Each kind's names and addresses, in the table's order."""
    kinds = {1: [], 2: [], 3: []}
    table = message.recipients
    for n in range(table.number_of_record_sets if table is not None else 0):
        found = entries(table.get_record_set(n), codepage)
        kind = kinds.get(number(found, 0x0C15, 1) & 0x0FFFFFFF, kinds[1])
        kind.append([text(found, 0x3001), text(found, 0x39FE, 0x3003)])
    return kinds


def attachments(message, codepage):
    listed, blocks = [], []
    for n in range(message.number_of_attachments):
        attachment = message.get_attachment(n)
        found = properties(attachment, codepage)
        embedded = number(found, 0x3705) == 5
        name = text(found, 0x3707, 0x3704)
        # libpff refuses to give the size of content that is not stored.
        stored = 0x3701 in found
        size = attachment.size if stored else number(found, 0x0E20, None)
        listed.append([name, embedded, None if embedded else size])
        if embedded:
            blocks.append(attachment.read_buffer(size) if stored else b"")
    return listed, blocks


def body(message, found):
    """The body's text, and whether it can only be the RTF's."""
    entry = found.get(0x1013)
    if entry is not None and entry.data:
        if entry.value_type == 0x102:
            shown = decoded(entry.data, number(found, 0x3FDE, 65001))
        else:
            shown = text(found, 0x1013) or ""
        shown = html_text(shown)
        if shown.strip():
            return shown, False
    plain = text(found, 0x1000) or ""
    return plain, not plain.strip() and 0x1009 in found


def read_message(message, folder):
    found = properties(message)
    codepage = found["codepage"] = number(found, 0x3FFD, 1252)
    subject = text(found, 0x37)
    if subject and subject[0] == "\x01":
        # Two characters that say how long the prefix is.
        subject = subject[2:] or None
    # An item of a class libpff does not know, such as a Teams message, has
    # its properties and neither recipients nor attachments.
    whole = isinstance(message, pypff.message)
    kinds = recipients(message, codepage) if whole else dict.fromkeys((1, 2, 3))
    listed, blocks = attachments(message, codepage) if whole else (None, None)
    shown, only_rtf = body(message, found)
    sender = [text(found, 0x0C1A), text(found, 0x5D01, 0x0C1F)]
    named = [text(found, 0x42), text(found, 0x5D02, 0x65)]
    return {
        "folder": folder,
        "class": text(found, 0x1A),
        "internetMessageId": text(found, 0x1035),
        "subject": subject,
        "from": named if any(named) else sender,
        "sender": sender,
        "to": kinds[1],
        "cc": kinds[2],
        "bcc": kinds[3],
        "sent": moment(found, 0x39),
        "received": moment(found, 0x0E06),
        "headers": text(found, 0x7D),
        "attachments": listed,
        "body": shown,
        "only RTF": only_rtf,
    }, blocks


def without_addresses(value):
    """Texts with each web address, and what follows it, left out."""
    if isinstance(value, list):
        return [without_addresses(one) for one in value]
    if isinstance(value, str):
        return re.sub(r"https?:\S*", "https:", value)
    return value


def same_words(ours, theirs, exact):
    if bool((ours or "").strip()) != bool((theirs or "").strip()):
        return False
    texts = [(ours or "").split(), (theirs or "").split()]
    ours, theirs = words(ours), words(theirs)
    if not ours and not theirs:
        # Signs alone, such as an emoji.
        return texts[0] == texts[1]
    if exact or not ours or not theirs:
        return ours == theirs
    shared = (Counter(ours) & Counter(theirs)).total()
    return 2 * shared >= 0.8 * (len(ours) + len(theirs))


def same_lines(ours, theirs):
    """Whether two texts are equal, whatever ends their lines."""
    ours, theirs = (re.sub("\r\n?", "\n", text or "") for text in (ours, theirs))
    return ours == theirs


def holds(block, message):
    """How an attached message's own short texts compare with its block."""
    if block is None or message is None or not message.get("class"):
        return "differ"
    texts = [message.get(key) for key in ("class", "internetMessageId", "subject")]
    # The block lists each property that has a value: id, type, and where.
    for value, wanted in zip(texts, (b"\x1a\0", b"\x35\x10", b"\x37\0"), strict=True):
        if not value and re.search(
            re.escape(wanted + b"\x1f\0") + rb"(?!\0{4})", block
        ):
            return "differ"
    if all(value.encode("utf-16-le") in block for value in texts if value):
        return "agree"
    texts = re.split(r"https?:\S*", "\n".join(filter(None, texts)))
    parts = [part for text in texts for part in text.split("\n")]
    if all(part.encode("utf-16-le") in block for part in parts):
        return "apart, but for a web address"
    # A value has at most 3,580 bytes there, so one that did not fit the
    # first block of 8 KB left it more than half full.
    return "apart, in a later block" if len(block) > 4096 else "differ"


def is_cut(record):
    """Whether the body, or that of a message attached, was cut."""
    held = [a.get("message") for a in record.get("attachments") or []]
    cut = record.get("bodyTruncated") or record.get("quotedCut")
    return bool(cut) or any(is_cut(one) for one in held if one)


def errors(record):
    """How many messages have an error: the record's, and those attached."""
    held = [a.get("message") for a in record.get("attachments") or []]
    return bool(record.get("error")) + sum(errors(one) for one in held if one)


def compare(record, theirs, blocks, counts, exact):
    def tally(field, a, b, same=operator.eq):
        if same(a, b):
            counts[f"{field}: agree"] += 1
        elif same(without_addresses(a), without_addresses(b)):
            counts[f"{field}: apart, but for a web address"] += 1
        else:
            counts[f"{field}: differ"] += 1

    counts["messages with an error"] += errors(record)
    people = {
        key: [[m["name"], m["address"]] for m in record.get(key) or []]
        for key in ("to", "cc", "bcc")
    }
    for key in ("from", "sender"):
        one = record.get(key) or {}
        people[key] = [one.get("name"), one.get("address")]
    ours = {
        **record,
        **people,
        "attachments": [
            [a["name"], a["embedded"], None if a["embedded"] else a["size"]]
            for a in record.get("attachments") or []
        ],
    }
    for field in FIELDS:
        if field in ("body", "attached messages", "headers"):
            continue
        a, b = ours.get(field), theirs[field]
        if field in ("to", "cc", "bcc", "attachments") and b is None:
            counts[f"{field}: not given by libpff"] += 1
        elif not a and not b or a == b == [None, None]:
            counts[f"{field}: empty in both"] += 1
        else:
            tally(
                field, a, b, same_time if field in ("sent", "received") else operator.eq
            )
    if record.get("headers") or theirs["headers"]:
        tally("headers", record.get("headers"), theirs["headers"], same_lines)
    else:
        counts["headers: empty in both"] += 1
    attached = [a["message"] for a in record.get("attachments") or [] if a["embedded"]]
    for block, message in zip_longest(blocks, attached) if blocks is not None else ():
        counts[f"attached messages: {holds(block, message)}"] += 1
    ours_body = record.get("body")
    if is_cut(record):
        counts["body: cut"] += 1
    elif not (ours_body or "").strip() and not theirs["body"].strip():
        unread = theirs["only RTF"] and not record.get("error")
        counts[f"body: {'differ' if unread else 'empty in both'}"] += 1
    elif theirs["only RTF"]:
        counts["body: from RTF"] += 1
    elif exact or same_words(ours_body, theirs["body"], exact=True):
        tally("body", ours_body, theirs["body"], partial(same_words, exact=True))
    elif same_words(ours_body, theirs["body"], exact=False):
        counts["body: mostly alike"] += 1
    else:
        tally("body", ours_body, theirs["body"], partial(same_words, exact=False))


def read_items(file, records, exact):
    """Compares one .pst with its records, by item."""
    counts = Counter()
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
        # An item that no folder gives is one that libpff does not list.
        apart = record.get("folder") is None
        counts[f"items only export read lists{', in no folder' if apart else ''}"] += 1
    return counts


def read_file(path, records, exact):
    """Compares a copy of a .pst, then deletes the copy."""
    file = pypff.file()
    try:
        file.open(str(path))
        return read_items(file, records, exact)
    finally:
        path.unlink()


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
            elif record["kind"] == "message" and record["entry"].lower().endswith(
                ".pst"
            ):
                counts["records without an item"] += 1
    with (
        tempfile.TemporaryDirectory() as folder,
        zipfile.ZipFile(args.zip_path) as archive,
        ProcessPoolExecutor(4) as pool,
    ):
        jobs = []
        for n, info in enumerate(archive.infolist()):
            name = info.filename
            # One below SharePoint/ is a user's document.
            if not name.lower().endswith(".pst") or name.startswith("SharePoint/"):
                continue
            # Few copies are kept at a time, as each can be large.
            wait([job for job in jobs if not job.done()][:-4])
            path = Path(folder, f"{n}.pst")
            with archive.open(info) as source, path.open("wb") as copy:
                shutil.copyfileobj(source, copy, 1 << 20)
            records = ours.pop(info.filename, {})
            jobs.append(pool.submit(read_file, path, records, args.strict))
        for job in jobs:
            try:
                counts += job.result()
            except Exception:  # noqa: BLE001 - any failure is a count
                counts["files libpff could not read"] += 1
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
                "items only export read lists, in no folder",
                "files libpff could not read",
                "items libpff could not read",
                "records of no file in the zip",
                "records repeated",
                "records without an item",
            )
            or args.strict
            and (key in ("messages with an error", "body: cut") or ": apart" in key)
        )
    ]
    missing = args.strict and any(not counts[f"{field}: agree"] for field in FIELDS)
    return 1 if wrong or missing or not counts["class: agree"] else 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except Exception as error:  # noqa: BLE001 - its text can name a file
        sys.exit(f"failed: {type(error).__name__}")
