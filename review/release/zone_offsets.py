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


def encode(t, base, dst):
    offset = int(base) + int(dst)
    if not -(1 << 17) <= offset < (1 << 17):
        raise ValueError("offset exceeds signed 18-bit field")
    return struct.pack("<q", (int(t) << 18) | (offset & 0x3ffff))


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
        # A sentinel makes the first interval cover all earlier instants.
        rows = [(-(1 << 45), *initial.groups()), *changes]
        packed = b"".join(encode(t, base, dst) for t, base, dst in rows)
        if packed not in ranges:
            ranges[packed] = (len(data), len(packed))
            data.extend(packed)
        index.extend(struct.pack("<II", *ranges[packed]))
    return index + data


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    OUTPUT.write_bytes(project(parser.parse_args().source.read_bytes()))
