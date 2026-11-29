# /// script
# requires-python = ">=3.11"
# ///
"""Writes src/kql/common-words.txt from SCOWL (development only).

    uv run tests/scripts/common-words.py <scowl-checkout> > src/kql/common-words.txt

<scowl-checkout> is the en-wl/wordlist repository on GitHub at tag
rel-2026.02.25 (the English Speller Database, formerly SCOWL, by Kevin
Atkinson; its licence is in NOTICE), after `make` has built `scowl.db`. The
list is its standard size, 60, in American and British spellings, with
variant level 1 and no special categories:

    ./scowl --db scowl.db word-list 60 A,B,Z 1 --categories=

Every entry that is letters only and at least four letters long is kept, in
lower case, sorted, once each. Capitalised entries and abbreviations are
kept too: days, months, languages, places, common first names and well-known
brands are as broad a search as any common word. Rule 3 already decides
shorter tokens (docs/safety.md, "Term classification").
"""

import re
import subprocess
import sys


def main(argv):
    if len(argv) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    listed = subprocess.run(
        [
            sys.executable,
            "./scowl",
            "--db",
            "scowl.db",
            "word-list",
            "60",
            "A,B,Z",
            "1",
            "--categories=",
        ],
        cwd=argv[0],
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=True,
    ).stdout
    words = {
        word
        for word in (line.strip().lower() for line in listed.splitlines())
        if re.fullmatch(r"[a-zß-öø-ÿ]{4,}", word)
    }
    sys.stdout.buffer.write(
        "".join(f"{word}\n" for word in sorted(words)).encode("utf-8")
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
