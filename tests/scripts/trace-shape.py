#!/usr/bin/env python3
"""Compare the flows of tests/fixtures/exchanges/ with real traces.

    python3 tests/scripts/trace-shape.py TRACE_DIR... [--flow FILE]... [--show-keys]

TRACE_DIR is searched for the files `purview --trace` writes. Traces hold
tenant data and stay outside the repository; run this on your own computer.
For each exchange of a flow, the script looks for traced exchanges of the
same method, route and status whose bodies have the same operation type,
action and status, and compares the request and answer: which keys each has,
and the JSON type of each value. Records of a list are compared by kind in
the same way. It prints routes, key names, types and the names of the
headers in HEADERS, and never a value. A key that no public fixture has
could be tenant text, such as an alias, and is printed as {key}; --show-keys
prints its name instead, and that output must stay private.

Each exchange is one of:

  same      every key and type agrees
  noted     nothing contradicts the traces, but they do not settle
            everything: a kind of record is on one side only, traces also
            hold a type the flow does not show, or only some have a key
  differs   the flow has a key or type no such trace has, or lacks a key that
            every such trace has
  untraced  no such exchange was traced, so its shape rests on documentation

Exits 1 when any exchange differs, 2 when no trace was found.
"""

import argparse
import collections
import json
import pathlib
import re
import sys
from urllib.parse import urlsplit

FIXTURES = pathlib.Path(__file__).resolve().parents[1] / "fixtures"
FLOWS = FIXTURES / "exchanges"
GRAPH = "graph.microsoft.com"
# A path segment is a route word only when it is listed here; any other is
# an id or an address and is printed as {id}.
WORDS = frozenset(
    "v1.0 security cases ediscoveryCases searches operations custodians "
    "noncustodialDataSources legalHolds userSources siteSources reviewSets queries "
    "custodianSources noncustodialSources additionalSources "
    "lastEstimateStatisticsOperation estimateStatistics exportReport exportResult "
    "addToReviewSet export close users groups mySite".split()
)
# Keys that say which kind of record a body is. Two records of different
# kinds are not compared.
KINDS = ("@odata.type", "action", "status")
DOWNLOAD = "download "
# How the name of a downloaded file starts. Its URL does not say what it is:
# an export's has no query, and an estimate's has `downloadType` (Observed).
FILES = ("Reports", "Items", "PSTs")
# Answer headers the tool reads.
HEADERS = ("location", "retry-after")


def file_kinds(bodies):
    """The action and file kind of each file operations list, by download URL."""
    kinds = {}
    for body in bodies:
        for key in ("exportFileMetadata", "reportFileMetadata"):
            files = body.get(key) if isinstance(body, dict) else None
            for file in files if isinstance(files, list) else ():
                if isinstance(file, dict) and isinstance(file.get("downloadUrl"), str):
                    name = re.split(r"[-.]", str(file.get("fileName")))[0]
                    name = name if name in FILES else "{other}"
                    kinds[file["downloadUrl"]] = f"{body.get('action')} {name}"
    return kinds


def route(url, kinds):
    parts = urlsplit(url)
    if parts.hostname != GRAPH:
        return DOWNLOAD + kinds.get(url, "{other}")
    words = [w if w in WORDS else "{id}" for w in parts.path.split("/") if w]
    return "/" + "/".join(words)


def kind(body):
    if not isinstance(body, dict):
        return ()
    return tuple(str(body.get(key)) for key in KINDS)


def type_name(value):
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, (int, float)):
        return "number"
    if isinstance(value, str):
        return "string"
    return "list" if isinstance(value, list) else "object"


def into_list(step):
    """Whether a step of a key path is into a list's records, by their kind."""
    return isinstance(step, tuple)


class Shape:
    """The key paths of one exchange, or of several merged."""

    def __init__(self):
        self.types = {}  # Path to the types found there.
        self.found = collections.Counter()  # How often each path was there.
        self.objects = collections.Counter()  # How often it was an object.
        self.exchanges = 1

    def add(self, value, at):
        self.types.setdefault(at, set()).add(type_name(value))
        self.found[at] += 1
        if isinstance(value, dict):
            self.objects[at] += 1
            for key, inner in value.items():
                self.add(inner, (*at, key))
        elif isinstance(value, list):
            for inner in value:
                self.add(inner, (*at, (kind(inner),)))

    def merge(self, other):
        for path, names in other.types.items():
            self.types.setdefault(path, set()).update(names)
        self.found += other.found
        self.objects += other.objects
        self.exchanges += other.exchanges

    def always(self, path):
        """Whether every object that could hold `path` does."""
        if into_list(path[-1]):
            return True
        could = self.objects[path[:-1]] if len(path) > 1 else self.exchanges
        return self.found[path] == could


def exchange_shape(request, headers, body, compare_body):
    result = Shape()
    result.add(request, ("request",))
    if compare_body:
        result.add(body, ("answer",))
    names = {name.lower() for name in headers} if isinstance(headers, dict) else ()
    for name in HEADERS:
        if name in names:
            result.add("", (f"header {name}",))
    return result


def keys_of(value):
    if isinstance(value, dict):
        for key, inner in value.items():
            yield key
            yield from keys_of(inner)
    elif isinstance(value, list):
        for inner in value:
            yield from keys_of(inner)


def public_keys():
    """Every key of the public fixtures, which are safe to print."""
    known = set()
    for path in FIXTURES.rglob("*.json"):
        known.update(keys_of(json.loads(path.read_text(encoding="utf-8"))))
    return known


def shown(path, known):
    """`path` as printed. `known` is the keys to show, or None for all."""
    text = path[0]
    for step in path[1:]:
        if into_list(step):
            text += "[]"
        else:
            text += "." + (step if known is None or step in known else "{key}")
    return text


def traces(folders):
    records = []
    for folder in folders:
        for path in sorted(pathlib.Path(folder).rglob("*.json")):
            try:
                record = json.loads(path.read_text(encoding="utf-8"))
                request, answer = record["request"], record["response"]
                if not (
                    isinstance(request["method"], str)
                    and isinstance(request["url"], str)
                    and isinstance(answer["status"], int)
                ):
                    continue
                urlsplit(request["url"])
                records.append(
                    (
                        (request["method"], request["url"], answer["status"]),
                        request.get("body"),
                        answer.get("headers"),
                        answer.get("body"),
                    )
                )
            except (OSError, ValueError, KeyError, TypeError, AttributeError):
                continue  # Not a trace file.
    kinds = file_kinds(body for _, _, _, body in records)
    found = {}
    for (method, url, status), request, headers, body in records:
        key = (method, route(url, kinds), status)
        download = key[1].startswith(DOWNLOAD)
        one = exchange_shape(request, headers, body, not download)
        kept = found.setdefault((key, () if download else kind(body)), one)
        if kept is not one:
            kept.merge(one)
    return found


def missing_parent(path, there):
    """The nearest ancestor of `path` that `there` has."""
    while path not in there:
        path = path[:-1]
    return path


def compare(flow, traced, known):
    """The differences and the notes, as sets of lines."""
    differences, notes = set(), set()
    for path in set(traced.types) - set(flow.types):
        parent = missing_parent(path[:-1], flow.types) if len(path) > 1 else ()
        top = path[: len(parent) + 1]
        if into_list(top[-1]):
            if "list" in flow.types[parent]:
                notes.add(
                    f"{shown(parent, known)}[]: a kind of record only in traces"
                )
        elif parent and "object" not in flow.types[parent]:
            continue  # The parent's own type is reported below.
        elif traced.always(top):
            differences.add(f"{shown(top, known)}: in every trace, not in the flow")
        else:
            notes.add(f"{shown(top, known)}: in some traces, not in the flow")
    for path in set(flow.types) - set(traced.types):
        parent = missing_parent(path[:-1], traced.types) if len(path) > 1 else ()
        top = path[: len(parent) + 1]
        if into_list(top[-1]):
            if "list" in traced.types[parent]:
                notes.add(
                    f"{shown(parent, known)}[]: a kind of record only in the flow"
                )
        elif not parent or "object" in traced.types[parent]:
            differences.add(f"{shown(top, known)}: only in the flow")
    for path in set(flow.types) & set(traced.types):
        ours, theirs = flow.types[path], traced.types[path]
        if ours - theirs:
            differences.add(
                f"{shown(path, known)}: {'/'.join(sorted(ours - theirs))} in the flow, "
                f"{'/'.join(sorted(theirs))} in traces"
            )
        elif theirs - ours:
            also = "/".join(sorted(theirs - ours))
            notes.add(f"{shown(path, known)}: also {also} in traces")
        if traced.always(path) and not flow.always(path):
            differences.add(
                f"{shown(path, known)}: in every trace, not in every record of the flow"
            )
        elif not traced.always(path):
            notes.add(f"{shown(path, known)}: missing from some traces")
    return differences, notes


def check(flow_file, found, known):
    flow = json.loads(flow_file.read_text(encoding="utf-8"))
    kinds = file_kinds(
        [*flow["bodies"].values(), *(entry.get("body") for entry in flow["exchanges"])]
    )
    lines, differs = [], False
    seen = set()
    for number, entry in enumerate(flow["exchanges"], 1):
        body = entry.get("body")
        if isinstance(body, str):
            body = flow["bodies"][body]
        key = (entry["method"], route(entry["url"], kinds), entry["status"])
        download = key[1].startswith(DOWNLOAD)
        wanted = (key, () if download else kind(body))
        one = exchange_shape(
            entry.get("request"), entry.get("headers"), body, not download
        )
        mark = (wanted, json.dumps([entry.get("request"), entry.get("headers"), body]))
        if mark in seen:
            continue
        seen.add(mark)
        label = f"{number}. {key[0]} {key[1]} {key[2]}"
        if wanted not in found:
            lines.append(f"  untraced  {label}")
            continue
        differences, notes = compare(one, found[wanted], known)
        state = "differs" if differences else "noted" if notes else "same"
        lines.append(f"  {state:<8}  {label}")
        lines.extend(f"              {line}" for line in sorted(differences))
        lines.extend(f"              note: {line}" for line in sorted(notes))
        differs = differs or bool(differences)
    return lines, differs


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("traces", nargs="+", metavar="TRACE_DIR")
    parser.add_argument("--flow", action="append", type=pathlib.Path)
    parser.add_argument("--show-keys", action="store_true")
    options = parser.parse_args(arguments)
    known = None if options.show_keys else public_keys()
    found = traces(options.traces)
    if not found:
        print("no trace files found", file=sys.stderr)
        return 2
    differs = False
    for flow_file in options.flow or sorted(FLOWS.glob("*.json")):
        lines, one = check(flow_file, found, known)
        print(flow_file.name)
        print("\n".join(lines))
        differs = differs or one
    return 1 if differs else 0


if __name__ == "__main__":
    sys.exit(main())
