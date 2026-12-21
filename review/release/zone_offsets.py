"""Regenerate the offset-only projection of chrono-tz's public-domain tzdb data.

Run with the path to chrono-tz-0.10.4/src/prebuilt/timezones.rs, then run
the trixdb-ir zone tests. Normal Cargo builds use the checked-in bytes.
"""
import argparse
import hashlib
from pathlib import Path
import re
import struct

SOURCE_SHA256 = "7d91787728ab990bf57334e3f9502d3ba0f744bd431608732f3fa48176b4ca72"
OUTPUT = Path(__file__).resolve().parents[2] / "crates/trixdb-ir/src/zone-offsets.bin"


def encode(initial, changes):
    # Each half of the timeline fits in unsigned 32-bit seconds relative
    # to 1970. Keep the search keys contiguous and the offsets separate.
    times = bytearray()
    indices = bytearray()
    offsets = {}
    for t, base, dst in [(0, *initial), *changes]:
        t = int(t)
        if not -(1 << 32) <= t < (1 << 32):
            raise ValueError("transition outside the two timestamp ranges")
        times.extend(struct.pack("<I", t & 0xffffffff))
        indices.append(offsets.setdefault(int(base) + int(dst), len(offsets)))
    return times + indices + b"".join(struct.pack("<i", offset) for offset in offsets)


def project(source):
    if hashlib.sha256(source).hexdigest() != SOURCE_SHA256:
        raise ValueError("review the pinned chrono-tz version and generated format first")
    declarations, spans = source.decode().split("impl TimeSpans for Tz")
    variants = declarations.split("pub enum Tz {")[1].split("}")[0]
    names = re.findall(r"^    (\w+),$", variants, re.M)
    blocks = re.split(r"Tz::(\w+) => \{", spans)
    if blocks[1::2] != names:
        raise ValueError("transition order differs from Tz discriminants")
    index = bytearray()
    data = bytearray()
    ranges = {}
    for block in blocks[2::2]:
        initial = re.search(r"first: FixedTimespan \{\s+utc_offset: (-?\d+),\s+dst_offset: (-?\d+),", block)
        changes = re.findall(r"\((-?\d+), FixedTimespan \{ utc_offset: (-?\d+), dst_offset: (-?\d+),", block)
        if not initial or len(changes) + 1 != block.count("FixedTimespan {"):
            raise ValueError("incomplete transition data")
        packed = bytes(encode(initial.groups(), changes))
        split = 1 + sum(int(t) < 0 for t, _, _ in changes)
        key = (packed, split, len(changes))
        if key not in ranges:
            ranges[key] = (len(data), len(changes) + 1, split)
            data.extend(packed)
        index.extend(struct.pack("<IHH", *ranges[key]))
    return index + data


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    OUTPUT.write_bytes(project(parser.parse_args().source.read_bytes()))
