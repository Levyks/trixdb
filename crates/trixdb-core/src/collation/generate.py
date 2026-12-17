"""Regenerate weights.bin from a MySQL 8.4 server.

    python generate.py <container> [password]

The weights are those of the Unicode collation tables (UCA 9.0, 5.2 and 4.0)
and of the 8-bit character sets. They are read through WEIGHT_STRING, so the
file holds exactly what the reference compares with. The layout is described
in mod.rs.
"""
import itertools
import struct
import subprocess
import sys
from pathlib import Path

SERVER = sys.argv[1]
PASSWORD = sys.argv[2] if len(sys.argv) > 2 else "pw"
MAX = "set cte_max_recursion_depth=2000000;set group_concat_max_len=10000000;"


def query(sql):
    run = subprocess.run(
        ["docker", "exec", "-i", SERVER, "mysql", "--default-character-set=utf8mb4", "-uroot", "-p" + PASSWORD, "-N", "-B"],
        input=sql.encode(), capture_output=True)
    if run.returncode:
        sys.exit(run.stderr.decode())
    return [line.split("\t") for line in run.stdout.decode("utf-8", "replace").split("\n") if line]


def numbers(a, b, expression):
    return query(f"{MAX}with recursive s(n) as (select {a} union all select n+1 from s where n<{b}) select n,{expression} from s")


TEXT = "convert(char(n using utf32) using utf8mb4)"


def weights(collation, ranges):
    out = {}
    for a, b in ranges:
        for n, h in numbers(a, b, f"hex(weight_string({TEXT} collate {collation}))"):
            out[int(n)] = h
    return out


def words(h):
    return [int(h[i:i + 4], 16) for i in range(0, len(h), 4)]


def levels(h, count):
    if count == 1:
        return [words(h)]
    out = [[]]
    for w in words(h):
        if w == 0:
            out.append([])
        else:
            out[-1].append(w)
    while len(out) < count:
        out.append([])
    return out


def varint(v):
    out = bytearray()
    while v >= 0x80:
        out.append(v & 0x7F | 0x80)
        v >>= 7
    out.append(v)
    return bytes(out)


def entry(lv):
    """flags: bits 0-5 primary count (63: escaped), 6: plain secondaries, 7: plain tertiaries."""
    n = len(lv[0])
    plain2 = len(lv) < 2 or lv[1] == [0x20] * n
    plain3 = len(lv) < 3 or lv[2] == [0x02] * n
    out = bytearray([min(n, 63) | plain2 << 6 | plain3 << 7])
    if n >= 63:
        out += varint(n)
    for w in lv[0]:
        out += struct.pack("<H", w)
    if not plain2:
        out += varint(len(lv[1])) + b"".join(varint(w) for w in lv[1])
    if not plain3:
        out += varint(len(lv[2])) + b"".join(varint(w) for w in lv[2])
    return bytes(out)


HAN_END = {4: 0x9FA5, 5: 0x9FCB, 9: 0x9FD5}
EXTENSIONS = {
    4: [(0x3400, 0x4DB5), (0x20000, 0x2A6D6)],
    5: [(0x3400, 0x4DB5), (0x20000, 0x2A6D6), (0x2A700, 0x2B734)],
    9: [(0x3400, 0x4DB5), (0x20000, 0x2A6D6), (0x2A700, 0x2B734), (0x2B740, 0x2B81D), (0x2B820, 0x2CEA1)],
}
COMPATIBILITY = (0xFA0E, 0xFA0F, 0xFA11, 0xFA13, 0xFA14, 0xFA1F, 0xFA21, 0xFA23, 0xFA24, 0xFA27, 0xFA28, 0xFA29)


def implicit(n, uca, source):
    """Weights the reader derives instead of storing. Keep in step with `Uca::derived`."""
    if uca > 4 and 0xAC00 <= n <= 0xD7A3:
        at = n - 0xAC00
        jamo = [0x1100 + at // 588, 0x1161 + at % 588 // 28] + ([0x11A7 + at % 28] if at % 28 else [])
        return [sum((source[j][level] for j in jamo), []) for level in range(len(source[jamo[0]]))]
    if uca == 9 and 0x17000 <= n <= 0x187EC:
        return [[0xFB00, n - 0x17000 | 0x8000], [0x20], [0x02]]
    han = 0x4E00 <= n <= HAN_END[uca] or n in COMPATIBILITY
    ext = any(a <= n <= b for a, b in EXTENSIONS[uca])
    base = 0xFB40 if han else 0xFB80 if ext else 0xFBC0
    return [[base + (n >> 15), n & 0x7FFF | 0x8000], [0x20], [0x02]]


def table(source, uca):
    """Entries of every character whose weights the implicit rule does not give."""
    body, last, count = bytearray(), 0, 0
    for n in sorted(source):
        lv = source[n]
        if lv == implicit(n, uca, source)[:len(lv)]:
            continue
        body += varint(n - last) + entry(lv)
        last, count = n, count + 1
    return struct.pack("<I", count) + bytes(body)


BMP = [(0, 0xD7FF), (0xE000, 0xFFFF)]
ALL = [(0, 0xD7FF), (0xE000, 0x1FFFF), (0x20000, 0x2FFFF), (0xE0000, 0xE01FF)]
sections, written = [], {}


def section(kind, name, payload):
    """Kind 6 names an earlier section with the same contents."""
    same = written.setdefault((kind, payload), name)
    if same != name:
        kind, payload = 6, same.encode()
    sections.append(bytes([kind, len(name)]) + name.encode() + struct.pack("<I", len(payload)) + payload)


root9 = {n: levels(h, 3) for n, h in weights("utf8mb4_0900_as_cs", ALL).items()}
section(0, "uca900", table(root9, 9))
root4 = {n: levels(h, 1) for n, h in weights("utf8mb4_unicode_ci", BMP).items()}
section(1, "uca400", table(root4, 4))
root5 = {n: levels(h, 1) for n, h in weights("utf8mb4_unicode_520_ci", ALL).items()}
section(1, "uca520", table(root5, 5))
general = {n: levels(h, 1) for n, h in weights("utf8mb4_general_ci", BMP).items()}
body, last, count = bytearray(), 0, 0
for n, lv in general.items():
    if lv[0] != [n]:
        body += varint(n - last) + struct.pack("<H", lv[0][0])
        last, count = n, count + 1
section(2, "general", struct.pack("<I", count) + bytes(body))

collations = query("select collation_name,character_set_name from information_schema.collations order by id")
names = [c for c, _ in collations]
tailored = [(c, 9) for c in names if c.endswith("_0900_as_cs") and c != "utf8mb4_0900_as_cs" and "_ja_" not in c and "_zh_" not in c]
tailored += [(c, 4) for c in names if c.startswith("utf8mb4_") and c.endswith("_ci") and "0900" not in c
             and c not in ("utf8mb4_general_ci", "utf8mb4_unicode_ci", "utf8mb4_unicode_520_ci")]
LETTERS = [*range(0x41, 0x5B), *range(0x61, 0x7B), *range(0xC0, 0x250), *range(0x300, 0x346), 0x27, 0xB7, 0x2019,
           *range(0x400, 0x460)]


def upper_first(lv):
    """The third level of a collation that sorts capitals first."""
    return [lv[0], lv[1], [x for w in lv[2] for x in ((0x100 if w in UPPER else 0x300) | w,)]]


UPPER = {8, 9, 10, 11, 12, 14, 17, 18, 29}
for name, uca in tailored:
    root, depth, span = (root9, 3, ALL) if uca == 9 else (root4, 1, BMP)
    own = {n: levels(h, depth) for n, h in weights(name, span).items()}
    capitals = name == "utf8mb4_da_0900_as_cs"
    base = {n: upper_first(lv) for n, lv in root.items()} if capitals else root
    changed = [(n, lv) for n, lv in sorted(own.items()) if lv != base[n]]
    pairs = []
    ids = ",".join(map(str, LETTERS))
    sql = (f"{MAX}with recursive s(n) as (select 1 union all select n+1 from s where n<1200), t as (select n,{TEXT} c from s "
           f"where n in ({ids}) union all select 8217,convert(char(8217 using utf32) using utf8mb4)) "
           f"select x.n,y.n,hex(weight_string(concat(x.c,y.c) collate {name})) from t x, t y")
    for a, b, h in query(sql):
        a, b, lv = int(a), int(b), levels(h, depth)
        if lv != [x + y for x, y in zip(own[a], own[b])]:
            pairs.append(((a, b), lv))
    if pairs:
        known = {key: lv for key, lv in pairs}
        az = {x for key in known for x in key if 0x61 <= x <= 0x7A}
        spelled = [t for t in itertools.product(sorted(az), repeat=3)] if uca == 9 and "hu" in name else []
        cased = [tuple(c - 0x20 * bit for c, bit in zip(t, bits)) for t in spelled for bits in itertools.product((0, 1), repeat=3)]
        for at in range(0, len(cased), 2000):
            rows = " union all ".join(f"select {a},{b},{c}" for a, b, c in cased[at:at + 2000])
            for a, b, c, h in query(f"select a,b,c,hex(weight_string(convert(char(a,b,c using ascii) using utf8mb4) collate {name})) "
                                    f"from (select 0 a,0 b,0 c union all {rows}) z where a>0"):
                a, b, c, lv = int(a), int(b), int(c), levels(h, depth)
                join = lambda p, q: [x + y for x, y in zip(p, q)]
                left = join(known.get((a, b)) or join(own[a], own[b]), own[c])
                right = join(own[a], known.get((b, c)) or join(own[b], own[c]))
                if lv != left and lv != right:
                    pairs.append(((a, b, c), lv))
    payload = bytearray([uca, capitals]) + struct.pack("<I", len(changed))
    last = 0
    for n, lv in changed:
        payload += varint(n - last) + entry(lv)
        last = n
    payload += struct.pack("<I", len(pairs))
    for key, lv in pairs:
        payload += bytes([len(key)]) + b"".join(varint(c) for c in key) + entry(lv)
    section(3, name, bytes(payload))
    print(name, len(changed), len(pairs), len(payload), flush=True)

single = [c for c, in query("select character_set_name from information_schema.character_sets where maxlen=1 order by 1") if c != "binary"]
for charset in single:
    codes = numbers(0, 255, f"hex(convert(char(n using {charset}) using utf32))")
    table8 = [int(h, 16) for _, h in codes]
    # A byte without a character is converted to '?'.
    table8 = [0xFFFF if c == 0x3F and n != 0x3F else c for n, c in enumerate(table8)]
    section(4, charset, struct.pack("<256H", *table8))
for name, charset in collations:
    if charset in single and not name.endswith("_bin") and name not in ("latin2_czech_cs", "cp1250_czech_cs", "tis620_thai_ci"):
        out = bytearray()
        for _, h in numbers(0, 255, f"hex(weight_string(char(n using {charset}) collate {name}))"):
            w = bytes.fromhex(h)
            out += bytes([len(w)]) + w
        section(5, name, bytes(out))

Path(__file__).with_name("weights.bin").write_bytes(b"".join(sections))
print("sections", len(sections), "bytes", sum(map(len, sections)))
