"""Server-side allocation sites of `wire_patterns` dhat profiles.

    python -B bench/campaign3/wire_sites.py <dhat-heap.json> <requests> [top]

Each allocation is attributed to the client when any frame of its stack is in
the client crates (`oracle_thin`, `mysql_async`, `mysql_common`), to the server
otherwise. Prints allocations per request for both, then the server's top
sites: the first frame outside the allocator and the standard library, and
the frame that called it.
"""

import collections
import json
import sys

PATH, REQUESTS = sys.argv[1], int(sys.argv[2])
TOP = int(sys.argv[3]) if len(sys.argv) > 3 else 25
CLIENT = ("oracle_thin::", "mysql_async::", "mysql_common::", "<oracle_thin::", "<mysql_async::",
          "<mysql_common::", "wire_patterns::")
SKIP = ("alloc::", "dhat::", "core::", "std::", "hashbrown::", "<alloc::", "<core::", "__rust", "<dhat",
        "<std::", "smallvec::", "<smallvec", "enum2$<core", "bytes::", "<bytes::", "tokio::", "<tokio::")


def frame(text):
    text = text.split(": ", 1)[-1]
    name = text.split(" (")[0]
    location = text.split("(")[-1].rstrip(")").split("\\")[-1]
    return name, location


with open(PATH, encoding="utf-8") as f:
    data = json.load(f)
server, client = 0, 0
sites = collections.Counter()
for point in data["pps"]:
    names = [frame(data["ftbl"][i]) for i in point["fs"]]
    if any(name.startswith(CLIENT) for name, _ in names):
        client += point["tbk"]
        continue
    server += point["tbk"]
    own = [f"{name[:90]} @{location}" for name, location in names if not name.startswith(SKIP)]
    sites[" <- ".join(own[:2]) or "?"] += point["tbk"]
print(f"server {server / REQUESTS:.1f} allocs/request, client {client / REQUESTS:.1f}")
for site, count in sites.most_common(TOP):
    print(f"  {count / REQUESTS:7.1f}  {site[:260]}")
