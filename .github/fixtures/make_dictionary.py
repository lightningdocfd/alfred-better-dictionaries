#!/usr/bin/env python3
"""Write a small made-up dictionary for CI's smoke test.

usage: make_dictionary.py <out_dir>   ->  <out_dir>/MadeUp.dictionary

Every word and definition here is invented, so nothing of Apple's is committed.
The bundle has the layout `bd import` reads (see bd/src/appledict.rs):
Contents/Info.plist and Contents/Resources/Body.data, whose body starts at 0x60
and holds one zlib section of length-prefixed <d:entry> records. The smoke test
in .github/workflows/build.yml looks up these words, so change them together.
"""
import pathlib
import plistlib
import struct
import sys
import zlib

NAME = "Made Up Dictionary"
BUNDLE_ID = "com.example.betterdict.madeup"

ENTRY = (
    '<d:entry xmlns:d="http://www.apple.com/DTDs/DictionaryService-1.0.rng" '
    'id="{id}" d:title="{word}" class="entry">'
    '<span class="hg"><span class="hw">{word}</span> '
    '<span class="prx">| <span d:prn="IPA" class="ph">{ipa}</span> |</span>{forms}</span>'
    '<span class="se1"><span d:def="1" class="df">{definition}</span></span>'
    "</d:entry>"
)

# word, pronunciation, inflected forms, definition
WORDS = [
    ("glimmerwick", "ˈɡlɪməwɪk", [], "an invented lantern that only shines on Tuesdays"),
    ("snorbit", "ˈsnɔːbɪt", ["snorbitted", "snorbitting"], "to fold a map the wrong way on purpose"),
    ("plonkery", "ˈplɒŋkəri", [], "a shop that sells nothing but left-handed teaspoons"),
]


def entry(number, word, ipa, forms, definition):
    spans = ", ".join(f'<span class="inf">{f}</span>' for f in forms)
    return ENTRY.format(
        id=f"e{number}",
        word=word,
        ipa=ipa,
        forms=f' <span class="infg">({spans})</span>' if forms else "",
        definition=definition,
    )


def body_data(entries):
    plain = b"".join(struct.pack("<i", len(e)) + e for e in (s.encode() for s in entries))
    packed = zlib.compress(plain)
    # section header: compressed size + 8, unused, decompressed size
    section = struct.pack("<iii", len(packed) + 8, 0, len(plain)) + packed
    header = bytearray(0x60)
    # body length counted from 0x40; (0, -1) after it marks a body starting at 0x60
    struct.pack_into("<iii", header, 0x40, 0x20 + len(section), 0, -1)
    return bytes(header) + section


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    contents = pathlib.Path(sys.argv[1]) / "MadeUp.dictionary" / "Contents"
    (contents / "Resources").mkdir(parents=True, exist_ok=True)
    with open(contents / "Info.plist", "wb") as f:
        plistlib.dump({"CFBundleIdentifier": BUNDLE_ID, "CFBundleDisplayName": NAME}, f)
    entries = [entry(n, *w) for n, w in enumerate(WORDS, 1)]
    (contents / "Resources" / "Body.data").write_bytes(body_data(entries))


if __name__ == "__main__":
    main()
