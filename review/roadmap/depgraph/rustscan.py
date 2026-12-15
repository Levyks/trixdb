"""Small Rust lexer and module/use scanner (stdlib only).

Interim aid only: the Cargo package graph is the final authority for crate
boundaries.  This scanner exists so that the monolithic ``trixdb-sql`` crate
can be checked module-by-module until the packages are carved out.

What it does:
  * lexes Rust well enough to ignore line/nested block comments, string,
    raw-string, byte-string and char literals, and to tell lifetimes from chars;
  * drops items guarded by ``#[cfg(test)]`` (also ``all(test, ..)``) and
    ``#[test]`` functions, plus ``#![cfg(test)]`` files;
  * walks ``mod`` declarations (inline and file modules, ``#[path]``);
  * extracts every ``use`` tree (nested groups, ``as``, ``*``, ``self``) and
    every inline ``crate::``/``super::``/``self::`` path;
  * resolves paths through ``use`` re-exports so ``crate::Engine`` lands on the
    module that owns ``Engine``.

Known limits are listed in LIMITS and printed by ``graph.py modules --limits``.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path

LIMITS = [
    "Names are resolved lexically, not with rustc: a path whose first segment is neither "
    "crate/self/super nor a child module or imported alias is treated as external.",
    "Glob re-exports (pub use x::*) are not expanded; an item reached through a glob is "
    "attributed to the module that spells the path.",
    "Relative inline paths without crate/self/super (e.g. `scan::f()` after `use self::scan;`) "
    "are covered only through the `use` that introduced them.",
    "Macro bodies (macro_rules!) are scanned as ordinary tokens; $crate paths are ignored.",
    "Only cfg(test)/test-only predicates are skipped; other cfg (features, targets) are all scanned.",
    "Trait-method and type-driven coupling (calls through values, generics) is invisible; "
    "only textual module references are seen.",
    "Items in the same file as a cfg(test) attribute on a statement/expression (not an item) "
    "are not skipped.",
]


@dataclass
class Tok:
    kind: str  # ident | punct | str | char | num | life
    text: str
    line: int


def lex(src: str) -> list[Tok]:
    toks: list[Tok] = []
    i, n, line = 0, len(src), 1

    def is_id_start(c: str) -> bool:
        return c == "_" or c.isalpha()

    def is_id(c: str) -> bool:
        return c == "_" or c.isalnum()

    while i < n:
        c = src[i]
        if c == "\n":
            line += 1
            i += 1
        elif c in " \t\r":
            i += 1
        elif src.startswith("//", i):
            while i < n and src[i] != "\n":
                i += 1
        elif src.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if src.startswith("/*", i):
                    depth += 1
                    i += 2
                elif src.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    if src[i] == "\n":
                        line += 1
                    i += 1
        elif c == '"' or (c in "bc" and src.startswith('"', i + 1)) or (c == "b" and src.startswith("c\"", i + 1)):
            start_line = line
            i = src.index('"', i) + 1
            while i < n and src[i] != '"':
                if src[i] == "\\":
                    if i + 1 < n and src[i + 1] == "\n":
                        line += 1
                    i += 1
                if i < n and src[i] == "\n":
                    line += 1
                i += 1
            i += 1
            toks.append(Tok("str", '""', start_line))
        elif c in "rbc" and _raw_string_at(src, i):
            start_line = line
            j = i
            while src[j] != "r":
                j += 1
            j += 1
            hashes = 0
            while src[j] == "#":
                hashes += 1
                j += 1
            end = '"' + "#" * hashes
            j += 1  # opening quote
            k = src.find(end, j)
            k = n if k < 0 else k
            line += src.count("\n", j, k)
            i = min(n, k + len(end))
            toks.append(Tok("str", '""', start_line))
        elif c == "b" and src.startswith("'", i + 1):
            i += 1  # byte literal: fall through to char handling next loop turn
        elif c == "'":
            if i + 1 < n and src[i + 1] == "\\":
                j = i + 2
                while j < n and src[j] != "'":
                    j += 1
                i = j + 1
                toks.append(Tok("char", "''", line))
            elif i + 2 < n and src[i + 2] == "'":
                i += 3
                toks.append(Tok("char", "''", line))
            else:
                j = i + 1
                while j < n and is_id(src[j]):
                    j += 1
                toks.append(Tok("life", src[i:j], line))
                i = j
        elif c == "r" and src.startswith("#", i + 1) and i + 2 < n and is_id_start(src[i + 2]):
            j = i + 2
            while j < n and is_id(src[j]):
                j += 1
            toks.append(Tok("ident", src[i + 2 : j], line))
            i = j
        elif is_id_start(c):
            j = i
            while j < n and is_id(src[j]):
                j += 1
            toks.append(Tok("ident", src[i:j], line))
            i = j
        elif c.isdigit():
            j = i
            while j < n and (is_id(src[j])):
                j += 1
            toks.append(Tok("num", src[i:j], line))
            i = j
        elif src.startswith("::", i):
            toks.append(Tok("punct", "::", line))
            i += 2
        else:
            toks.append(Tok("punct", c, line))
            i += 1
    return toks


def _raw_string_at(src: str, i: int) -> bool:
    j = i
    if src[j] in "bc":
        j += 1
    if j >= len(src) or src[j] != "r":
        return False
    j += 1
    while j < len(src) and src[j] == "#":
        j += 1
    return j < len(src) and src[j] == '"'


# ---------------------------------------------------------------- attributes


def _match_close(toks: list[Tok], i: int) -> int:
    """toks[i] is an opening bracket; return index of its matching close."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    stack = [pairs[toks[i].text]]
    j = i + 1
    while j < len(toks) and stack:
        t = toks[j]
        if t.kind == "punct":
            if t.text in pairs:
                stack.append(pairs[t.text])
            elif t.text == stack[-1]:
                stack.pop()
        j += 1
    return j - 1


def _pred_test_only(toks: list[Tok], i: int, end: int) -> bool:
    """Evaluate a cfg predicate in toks[i:end]; True if it can only hold under cfg(test)."""
    if i >= end:
        return False
    t = toks[i]
    if t.kind == "ident" and t.text in ("all", "any", "not") and i + 1 < end and toks[i + 1].text == "(":
        close = _match_close(toks, i + 1)
        parts, depth, start = [], 0, i + 2
        for j in range(i + 2, close):
            tx = toks[j]
            if tx.kind == "punct" and tx.text in "([{":
                depth += 1
            elif tx.kind == "punct" and tx.text in ")]}":
                depth -= 1
            elif tx.kind == "punct" and tx.text == "," and depth == 0:
                parts.append((start, j))
                start = j + 1
        if start < close:
            parts.append((start, close))
        res = [_pred_test_only(toks, a, b) for a, b in parts]
        if t.text == "all":
            return any(res)
        if t.text == "any":
            return bool(res) and all(res)
        return False  # not(...) is production code
    return t.kind == "ident" and t.text == "test" and (i + 1 >= end or toks[i + 1].text != "=")


def attr_is_test_only(toks: list[Tok], open_idx: int) -> bool:
    """toks[open_idx] is the '[' of #[...] / #![...]."""
    close = _match_close(toks, open_idx)
    body = open_idx + 1
    if body < close and toks[body].text == "test" and body + 1 == close:
        return True
    if body + 1 < close and toks[body].text == "cfg" and toks[body + 1].text == "(":
        return _pred_test_only(toks, body + 2, _match_close(toks, body + 1))
    return False


def _skip_item(toks: list[Tok], i: int) -> int:
    """Return the index just past the item starting at toks[i] (after its attributes)."""
    n = len(toks)
    j = i
    # leading attributes
    while j + 1 < n and toks[j].text == "#" and toks[j + 1].text in "[!":
        k = j + 1
        if toks[k].text == "!":
            k += 1
        j = _match_close(toks, k) + 1
    # head keyword
    k = j
    quals = {"pub", "unsafe", "async", "extern", "default", "safe"}
    while k < n and (toks[k].text in quals or toks[k].kind == "str"):
        if toks[k].text == "pub" and k + 1 < n and toks[k + 1].text == "(":
            k = _match_close(toks, k + 1)
        k += 1
    expr_item = False
    if k < n:
        kw = toks[k].text
        nxt = toks[k + 1].text if k + 1 < n else ""
        if kw in ("static", "type", "use", "let"):
            expr_item = True
        elif kw == "const" and nxt not in ("fn", "unsafe", "async", "extern"):
            expr_item = True
    depth = 0
    while j < n:
        t = toks[j]
        if t.kind == "punct":
            if t.text in "([{":
                depth += 1
            elif t.text in ")]}":
                depth -= 1
                if depth == 0 and t.text == "}" and not expr_item:
                    return j + 1
                if depth < 0:
                    return j
            elif t.text == ";" and depth == 0:
                return j + 1
        j += 1
    return n


def strip_test_code(toks: list[Tok]) -> tuple[list[Tok], bool]:
    """Remove cfg(test)/#[test] items. Returns (tokens, whole_file_is_test)."""
    out: list[Tok] = []
    i, n = 0, len(toks)
    while i < n:
        t = toks[i]
        if t.text == "#" and i + 2 < n and toks[i + 1].text == "!" and toks[i + 2].text == "[":
            if attr_is_test_only(toks, i + 2):
                return [], True
            i = _match_close(toks, i + 2) + 1
            continue
        if t.text == "#" and i + 1 < n and toks[i + 1].text == "[":
            # gather the run of attributes; skip the item if any is test-only
            j, test = i, False
            while j + 1 < n and toks[j].text == "#" and toks[j + 1].text == "[":
                test = test or attr_is_test_only(toks, j + 1)
                j = _match_close(toks, j + 1) + 1
            if test:
                i = _skip_item(toks, j)
                continue
            out.extend(toks[i:j])
            i = j
            continue
        out.append(t)
        i += 1
    return out, False


# ---------------------------------------------------------------- use trees


@dataclass
class UseLeaf:
    path: list[str]  # full path segments, leading crate/self/super/ident
    alias: str | None  # name bound in scope ("_" for `as _`), None for globs
    glob: bool
    line: int


def _parse_use_tree(toks: list[Tok], i: int, end: int, prefix: list[str], out: list[UseLeaf]) -> int:
    """Parse one tree starting at i; returns the index after it."""
    path = list(prefix)
    line = toks[i].line if i < end else 0
    if i < end and toks[i].text == "::":
        i += 1
    while i < end:
        t = toks[i]
        if t.text == "{":
            close = _match_close(toks, i)
            j = i + 1
            while j < close:
                j = _parse_use_tree(toks, j, close, path, out)
                if j < close and toks[j].text == ",":
                    j += 1
            return close + 1
        if t.text == "*":
            out.append(UseLeaf(path, None, True, t.line))
            return i + 1
        if t.kind == "ident":
            if t.text == "as":  # unreachable here; handled below
                break
            path = path + [t.text]
            line = t.line
            i += 1
            if i < end and toks[i].text == "::":
                i += 1
                continue
            alias = path[-1]
            if i + 1 < end and toks[i].text == "as" and toks[i].kind == "ident":
                alias = toks[i + 1].text
                i += 2
            leaf = path
            if leaf[-1] == "self" and len(leaf) > len(prefix) and len(leaf) > 1:
                leaf = leaf[:-1]
                if alias == "self":
                    alias = leaf[-1]
            out.append(UseLeaf(leaf, alias, False, line))
            return i
        i += 1
    return i


def parse_use(toks: list[Tok], i: int) -> tuple[list[UseLeaf], int]:
    """toks[i] is the `use` keyword. Returns leaves and index after the `;`."""
    j = i + 1
    depth = 0
    while j < len(toks):
        t = toks[j]
        if t.kind == "punct" and t.text in "{":
            depth += 1
        elif t.kind == "punct" and t.text == "}":
            depth -= 1
        elif t.text == ";" and depth <= 0:
            break
        j += 1
    leaves: list[UseLeaf] = []
    _parse_use_tree(toks, i + 1, j, [], leaves)
    return leaves, j + 1


# ---------------------------------------------------------------- module tree


@dataclass
class Ref:
    """A textual reference from module `module` to absolute path `path`."""

    module: str  # dotted module path of the referencing module ("" = crate root)
    path: list[str]  # absolute segments after resolving self/super; first is 'crate' or external
    line: int
    file: str
    via: str  # "use" | "inline"


@dataclass
class ModuleInfo:
    path: str  # "a::b", "" for root
    file: str
    children: set[str] = field(default_factory=set)
    # name -> absolute target path (list) for `use` bindings, or None for globs
    aliases: dict[str, list[str]] = field(default_factory=dict)
    globs: list[list[str]] = field(default_factory=list)
    is_pub_mod: dict[str, bool] = field(default_factory=dict)


@dataclass
class CrateScan:
    modules: dict[str, ModuleInfo]
    refs: list[Ref]
    pub_use: list[tuple[str, str, list[str], int]]  # (module, file, path, line) of plain `pub use`; external paths kept as written
    pub_mods: list[tuple[str, str]]  # (module path, visibility) for every `pub mod`
    ext_refs: list[Ref] = field(default_factory=list)  # references to watched external crates
    gaps: list[tuple[str, str, int]] = field(default_factory=list)  # (kind, file, line): scanner cannot see everything
    pattern_refs: list[Ref] = field(default_factory=list)  # token patterns such as DbError::Oracle
    extern_aliases: dict[str, str] = field(default_factory=dict)  # `extern crate x as y` -> {y: x}


def _split_mod(mod: str) -> list[str]:
    return mod.split("::") if mod else []


def _abs_path(cur: list[str], segs: list[str], children_of) -> list[str] | None:
    """Make `segs` absolute within the crate.  Returns None for external paths."""
    if not segs:
        return None
    head = segs[0]
    if head == "crate":
        return ["crate"] + segs[1:]
    if head in ("self", "super"):
        base = list(cur)
        k = 0
        while k < len(segs) and segs[k] in ("self", "super"):
            if segs[k] == "super":
                if base:
                    base.pop()
            k += 1
        return ["crate"] + base + segs[k:]
    if head in children_of("::".join(cur)):
        return ["crate"] + cur + segs
    return None


def scan_crate(src_root: Path, entry: str = "lib.rs", rel_to: Path | None = None,
               watch: set[str] | frozenset[str] = frozenset(),
               patterns: dict[str, list[str]] | None = None) -> CrateScan:
    """Scan a crate; re-scans once if `extern crate x as y` aliases a watched crate."""
    scan = _scan_crate(src_root, entry, rel_to, set(watch), patterns or {})
    extra = {a for a, x in scan.extern_aliases.items() if x in watch and a not in watch}
    if extra:
        scan = _scan_crate(src_root, entry, rel_to, set(watch) | extra, patterns or {})
    if scan.extern_aliases:
        for r in scan.ext_refs:
            r.path[0] = scan.extern_aliases.get(r.path[0], r.path[0])
    return scan


def _scan_crate(src_root: Path, entry: str, rel_to: Path | None, watch: set[str],
                patterns: dict[str, list[str]]) -> CrateScan:
    rel_to = rel_to or src_root
    gaps: list[tuple[str, str, int]] = []
    pattern_refs: list[Ref] = []
    extern_aliases: dict[str, str] = {}
    modules: dict[str, ModuleInfo] = {}
    raw: list[tuple[str, list[UseLeaf], bool, str]] = []  # module, leaves, is_pub, file
    inline_raw: list[tuple[str, list[str], int, str]] = []
    ext_inline: list[Ref] = []
    pub_mods: list[tuple[str, str]] = []

    def relname(p: Path) -> str:
        try:
            return p.relative_to(rel_to).as_posix()
        except ValueError:
            return p.as_posix()

    def visit(file: Path, mod: str, stem_dir: Path, toks: list[Tok], info: ModuleInfo) -> None:
        """Scan tokens for module `mod`; recurse into inline and file child modules."""
        i, n = 0, len(toks)
        # stack of (module path, dir for children, close index) for inline modules
        stack: list[tuple[str, Path, int, ModuleInfo]] = []
        cur_mod, cur_dir, cur_info = mod, stem_dir, info
        while i < n:
            while stack and i >= stack[-1][2]:
                cur_mod, cur_dir, _, cur_info = stack.pop()
            t = toks[i]
            prev = toks[i - 1].text if i else ""
            if t.kind == "ident" and t.text == "mod" and i + 1 < n and toks[i + 1].kind == "ident" and prev != "::":
                name = toks[i + 1].text
                # visibility
                vis = ""
                k = i - 1
                if k >= 0 and toks[k].text == ")":
                    d = 1
                    k -= 1
                    while k >= 0 and d:
                        d += (toks[k].text == ")") - (toks[k].text == "(")
                        k -= 1
                    vis = "pub(restricted)" if k >= 0 and toks[k].text == "pub" else ""
                    k -= 0
                elif k >= 0 and toks[k].text == "pub":
                    vis = "pub"
                full = f"{cur_mod}::{name}" if cur_mod else name
                cur_info.children.add(name)
                if vis == "pub":
                    pub_mods.append((full, vis))
                child_info = ModuleInfo(full, relname(file))
                if i + 2 < n and toks[i + 2].text == "{":
                    modules[full] = child_info
                    close = _match_close(toks, i + 2)
                    stack.append((cur_mod, cur_dir, close + 1, cur_info))
                    cur_mod, cur_dir, cur_info = full, cur_dir / name, child_info
                    i += 3
                    continue
                # file module
                cands = [cur_dir / f"{name}.rs", cur_dir / name / "mod.rs"]
                found = next((c for c in cands if c.is_file()), None)
                if found is not None:
                    ctoks, whole_test = strip_test_code(lex(found.read_text(encoding="utf-8")))
                    if not whole_test:
                        child_info.file = relname(found)
                        modules[full] = child_info
                        child_dir = found.parent if found.name == "mod.rs" else found.parent / found.stem
                        visit(found, full, child_dir, ctoks, child_info)
                else:
                    gaps.append(("unresolved-mod", relname(file), t.line))
                i += 2
                continue
            if t.kind == "ident" and t.text == "include" and i + 1 < n and toks[i + 1].text == "!":
                gaps.append(("include", relname(file), t.line))
            if t.text == "#" and i + 3 < n and toks[i + 1].text == "[" and toks[i + 2].text == "path" \
                    and toks[i + 3].text == "=":
                gaps.append(("path-attr", relname(file), t.line))
            if t.kind == "ident" and t.text == "extern" and i + 2 < n and toks[i + 1].text == "crate" \
                    and toks[i + 2].kind == "ident":
                name = toks[i + 2].text
                alias = name
                if i + 4 < n and toks[i + 3].text == "as":
                    alias = toks[i + 4].text
                extern_aliases[alias] = name
            for pname, ptoks in patterns.items():
                if t.text == ptoks[0] and [x.text for x in toks[i : i + len(ptoks)]] == ptoks:
                    pattern_refs.append(Ref(cur_mod, [pname], t.line, relname(file), "pattern"))
            if t.kind == "ident" and t.text == "use" and prev not in (".", "::", "$"):
                leaves, nxt = parse_use(toks, i)
                is_pub = _has_pub(toks, i)
                raw.append((cur_mod, leaves, is_pub, relname(file)))
                i = nxt
                continue
            if (
                t.kind == "ident"
                and t.text in ("crate", "super", "self")
                and i + 1 < n
                and toks[i + 1].text == "::"
                and (prev != "::" or _leading_colons(toks, i))
                and not (prev == "in" and i >= 2 and toks[i - 2].text == "(")
            ):
                segs = [t.text]
                j = i + 1
                while j + 1 < n and toks[j].text == "::" and toks[j + 1].kind == "ident":
                    segs.append(toks[j + 1].text)
                    j += 2
                inline_raw.append((cur_mod, segs, t.line, relname(file)))
                i = j
                continue
            if (
                t.kind == "ident"
                and t.text in watch
                and i + 1 < n
                and toks[i + 1].text == "::"
                and (prev not in ("::", ".") or (prev == "::" and _leading_colons(toks, i)))
            ):
                segs = [t.text]
                j = i + 1
                while j + 1 < n and toks[j].text == "::" and toks[j + 1].kind == "ident":
                    segs.append(toks[j + 1].text)
                    j += 2
                ext_inline.append(Ref(cur_mod, segs, t.line, relname(file), "inline"))
                i = j
                continue
            i += 1

    lib = src_root / entry
    root_toks, whole = strip_test_code(lex(lib.read_text(encoding="utf-8")))
    root = ModuleInfo("", relname(lib))
    modules[""] = root
    if not whole:
        visit(lib, "", src_root, root_toks, root)

    def children_of(m: str) -> set[str]:
        mi = modules.get(m)
        return mi.children if mi else set()

    refs: list[Ref] = []
    pub_use: list[tuple[str, str, list[str], int]] = []
    ext_refs: list[Ref] = list(ext_inline)
    for mod, leaves, is_pub, file in raw:
        cur = _split_mod(mod)
        for lf in leaves:
            ap = _abs_path(cur, lf.path, children_of)
            if ap is None:
                if is_pub:
                    pub_use.append((mod, file, lf.path + (["*"] if lf.glob else []), lf.line))
                if lf.path and lf.path[0] in watch:
                    ext_refs.append(Ref(mod, lf.path, lf.line, file, "use"))
                if lf.alias and lf.alias != "_" and not lf.glob:
                    # may still alias an external crate/ item; remember as external marker
                    modules[mod].aliases[lf.alias] = ["<ext>"] + lf.path
                continue
            refs.append(Ref(mod, ap, lf.line, file, "use"))
            if lf.glob:
                modules[mod].globs.append(ap)
            elif lf.alias and lf.alias != "_":
                modules[mod].aliases[lf.alias] = ap
            if is_pub:
                pub_use.append((mod, file, ap + (["*"] if lf.glob else []), lf.line))
    for mod, segs, line, file in inline_raw:
        ap = _abs_path(_split_mod(mod), segs, children_of)
        if ap is not None:
            refs.append(Ref(mod, ap, line, file, "inline"))
    return CrateScan(modules, refs, pub_use, pub_mods, ext_refs, gaps, pattern_refs, extern_aliases)


def _leading_colons(toks: list[Tok], i: int) -> bool:
    """toks[i-1] is `::`: True when that `::` starts the path (`::sqlparser::x`)."""
    return i < 2 or (toks[i - 2].kind != "ident" and toks[i - 2].text != ">")


def _has_pub(toks: list[Tok], i: int) -> bool:
    """True only for plain `pub` (restricted `pub(crate)` etc. is not public API)."""
    k = i - 1
    return k >= 0 and toks[k].text == "pub"


def resolve(scan: CrateScan, path: list[str], _depth: int = 0) -> str | None:
    """Resolve an absolute path to the dotted module path that owns it.

    Descends through child modules; at the first non-module segment consults the
    module's `use` aliases (re-exports) and continues from the aliased target.
    Returns None when the path leaves the crate.
    """
    if _depth > 12 or not path or path[0] != "crate":
        return None
    mod = ""
    segs = path[1:]
    idx = 0
    while idx < len(segs):
        name = segs[idx]
        mi = scan.modules.get(mod)
        child = f"{mod}::{name}" if mod else name
        if mi is not None and name in mi.children and child in scan.modules:
            mod = child
            idx += 1
            continue
        if mi is not None and name in mi.aliases:
            tgt = mi.aliases[name]
            if tgt and tgt[0] == "<ext>":
                return None
            if tgt == ["crate"] + segs[: idx + 1] or (len(tgt) == 1 and tgt[0] == "crate"):
                return mod
            return resolve(scan, tgt + segs[idx + 1 :], _depth + 1)
        return mod  # an item defined (or glob-imported) in `mod`
    return mod
