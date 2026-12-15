"""Tests for the G08 graph tool. Negative fixtures run through the same code
path as real runs (cli.main -> check.py watchdog -> cargo, or modules.analyze)."""
from __future__ import annotations

import contextlib
import io
import json
import shutil
import tempfile
import unittest
from pathlib import Path

from depgraph import cli, enforce, modules, rustscan

FIX = Path(__file__).resolve().parent / "fixtures"
REAL_RULES = json.loads((Path(cli.HERE) / "rules.json").read_text(encoding="utf-8"))


def run_cli(*argv: str) -> tuple[int, str]:
    out = io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
        code = cli.main(list(argv))
    return code, out.getvalue()


class Tmp(unittest.TestCase):
    def setUp(self):
        self._d = tempfile.TemporaryDirectory()
        self.tmp = Path(self._d.name)
        self.addCleanup(self._d.cleanup)

    def copy_ws(self) -> Path:
        dst = self.tmp / "ws"
        shutil.copytree(FIX / "fx_ok", dst)
        return dst

    def cargo_check(self, ws: Path, configs="default,minimal,tns,tns-smol,wasm32,workspace", exc=None):
        exc = exc or self.tmp / "none.json"
        return run_cli("check", "--manifest-path", str(ws / "Cargo.toml"), "--offline", "--no-modules",
                       "--no-facade", "--only-configs", configs, "--exceptions", str(exc))


class LexerTests(unittest.TestCase):
    def test_comments_strings_chars(self):
        src = (FIX / "fx_module" / "src" / "noise.rs").read_text(encoding="utf-8")
        idents = [t.text for t in rustscan.lex(src) if t.kind == "ident"]
        self.assertEqual(idents.count("high"), 1)  # only the macro body; strings/comments dropped
        self.assertEqual(idents.count("crate"), 1)  # only $crate in the macro body
        kinds = [t.kind for t in rustscan.lex("fn f<'a>(x: &'a u8) { let c = 'x'; let n = '\\n'; }")]
        self.assertEqual(kinds.count("life"), 2)
        self.assertEqual(kinds.count("char"), 2)

    def test_nested_block_comment_and_raw_string(self):
        toks = rustscan.lex('/* a /* b */ use crate::x; */ r#"use crate::y;"# fn z() {}')
        self.assertEqual([t.text for t in toks if t.kind == "ident"], ["fn", "z"])

    def test_use_tree_nested(self):
        toks = rustscan.lex("use a::{b::{self, c as d}, e::*, f};")
        leaves, _ = rustscan.parse_use(toks, 0)
        got = sorted((".".join(l.path), l.alias, l.glob) for l in leaves)
        self.assertEqual(got, [("a.b", "b", False), ("a.b.c", "d", False), ("a.e", None, True), ("a.f", "f", False)])

    def test_cfg_predicates(self):
        def stripped(src):
            toks, whole = rustscan.strip_test_code(rustscan.lex(src))
            return " ".join(t.text for t in toks), whole
        self.assertNotIn("X", stripped("#[cfg(test)] mod t { use crate::X; } fn keep() {}")[0])
        self.assertIn("keep", stripped("#[cfg(test)] mod t { } fn keep() {}")[0])
        self.assertNotIn("X", stripped("#[cfg(all(test, feature = \"a\"))] fn f() { X }")[0])
        self.assertIn("X", stripped("#[cfg(any(test, feature = \"a\"))] fn f() { X }")[0])
        self.assertIn("X", stripped("#[cfg(not(test))] fn f() { X }")[0])
        self.assertNotIn("X", stripped("#[test] fn f() { X }")[0])
        self.assertTrue(stripped("#![cfg(test)] fn f() {}")[1])


class ModuleFixtureTests(Tmp):
    UNITS = {"low": "core", "mid": "catalog", "high": "engine", "noise": "core"}

    def setup_repo(self, patch=None) -> Path:
        repo = self.tmp / "repo"
        shutil.copytree(FIX / "fx_module", repo)
        if patch:
            patch(repo)
        rules = json.loads(json.dumps(REAL_RULES))
        rules["module_check"].update({"src": "src", "units": self.UNITS, "ignore_units": ["<root>"]})
        rules["facade"]["crate_dir"] = "src"
        (repo / "rules.json").write_text(json.dumps(rules), encoding="utf-8")
        return repo

    def analyze(self, repo):
        rules = json.loads((repo / "rules.json").read_text(encoding="utf-8"))
        return modules.analyze(repo / "src", rules["module_check"], rules, rel_to=repo)

    def test_finds_nested_group_super_and_reexport_but_ignores_comments_strings_tests(self):
        rep = self.analyze(self.setup_repo())
        got = sorted((v["category"], v["from"], v["to"]) for v in rep["violations"])
        self.assertEqual(got, [
            ("module-edge", "low", "high"),       # hidden in nested use group
            ("module-edge", "low", "mid"),        # core -> catalog (plain use)
            ("module-edge", "mid", "high"),       # super:: inline and crate::Thing re-export
            ("module-external", "low", "sqlparser"),  # code use only; string/comment/test ignored
        ])
        low_high = next(v for v in rep["violations"] if (v["from"], v["to"]) == ("low", "high"))
        self.assertEqual(low_high["example"], "src/low.rs:11")
        self.assertEqual(rep["unmapped"], [])

    def test_cli_fails_then_passes_with_exceptions_then_stale_and_increase(self):
        repo = self.setup_repo()
        base = ["check", "--repo", str(repo), "--rules", str(repo / "rules.json"), "--no-cargo", "--no-facade"]
        exc = repo / "exc.json"
        code, out = run_cli(*base, "--exceptions", str(exc))
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION module-edge:low->high", out)
        # baseline generated from the current violations passes
        self.assertEqual(run_cli("init-exceptions", "--repo", str(repo), "--rules", str(repo / "rules.json"),
                                 "--no-cargo", "--no-facade", "--exceptions", str(exc))[0], 2)  # needs every check
        rules = enforce.Rules(json.loads((repo / "rules.json").read_text(encoding="utf-8")))
        rep = self.analyze(repo)
        doc = enforce.new_exceptions_doc(enforce.module_violations(rep), rules)
        exc.write_text(json.dumps(doc), encoding="utf-8")
        code, out = run_cli(*base, "--exceptions", str(exc))
        self.assertEqual(code, 0, out)
        # fix the nested-group import: its exception becomes stale -> failure
        low = repo / "src" / "low.rs"
        low.write_text(low.read_text(encoding="utf-8").replace("high::{inner::{self, Deep}, Other},", ""),
                       encoding="utf-8")
        low_text = low.read_text(encoding="utf-8").replace("inner::Deep, Deep, Other", "Ok1")
        low.write_text(low_text, encoding="utf-8")
        code, out = run_cli(*base, "--exceptions", str(exc))
        self.assertEqual(code, 1, out)
        self.assertIn("STALE exception", out)
        self.assertIn("module-edge:low->high", out)
        # shrink removes it and the check passes again
        self.assertEqual(run_cli("shrink-exceptions", "--repo", str(repo), "--rules", str(repo / "rules.json"),
                                 "--no-cargo", "--no-facade", "--exceptions", str(exc))[0], 0)
        self.assertEqual(run_cli(*base, "--exceptions", str(exc))[0], 0)

    def test_unmapped_module_fails(self):
        repo = self.setup_repo(lambda r: (r / "src" / "extra.rs").write_text("pub fn f() {}\n"))
        (repo / "src" / "lib.rs").write_text((repo / "src" / "lib.rs").read_text() + "pub mod extra;\n")
        self.assertEqual(self.analyze(repo)["unmapped"], ["extra"])


class RatchetTests(unittest.TestCase):
    V = [{"category": "module-edge", "from": "a", "to": "b", "id": "module-edge:a->b", "detail": "x"}]

    def doc(self, ids, mx):
        entries = [{"id": f"module-edge:{i}", "category": "module-edge", "from": i.split("->")[0],
                    "to": i.split("->")[1], "owner_goal": "G11", "removal_milestone": "G11 complete"} for i in ids]
        return {"exceptions": entries, "max": {"module-edge": mx}}

    def ev(self, v, doc, base=None):
        return enforce.evaluate(v, doc, {"module-edge"}, base)["errors"]

    def test_clean(self):
        self.assertEqual(self.ev(self.V, self.doc(["a->b"], 1)), [])

    def test_stale_exception(self):
        errs = self.ev(self.V, self.doc(["a->b", "c->d"], 2))
        self.assertTrue(any(e.startswith("STALE exception") and "c->d" in e for e in errs), errs)

    def test_count_increase_over_recorded_max(self):
        errs = self.ev(self.V, self.doc(["a->b"], 0))
        self.assertTrue(any("EXCEPTION COUNT INCREASE" in e for e in errs), errs)

    def test_count_increase_against_baseline(self):
        base = self.doc([], 0)
        errs = self.ev(self.V, self.doc(["a->b"], 1), base)
        self.assertTrue(any("EXCEPTION ADDED" in e for e in errs), errs)
        self.assertTrue(any("relative to baseline" in e for e in errs), errs)

    def test_ceiling_slack_must_shrink(self):
        errs = self.ev(self.V, self.doc(["a->b"], 5))
        self.assertTrue(any("CEILING SLACK" in e for e in errs), errs)

    def test_missing_owner(self):
        d = self.doc(["a->b"], 1)
        del d["exceptions"][0]["owner_goal"]
        self.assertTrue(any("owner_goal" in e for e in self.ev(self.V, d)))

    def test_new_violation_uncovered(self):
        errs = self.ev(self.V + [{"category": "module-edge", "id": "module-edge:x->y", "detail": ""}],
                       self.doc(["a->b"], 1))
        self.assertTrue(any(e.startswith("VIOLATION module-edge:x->y") for e in errs))


class ConfigRuleTests(unittest.TestCase):
    def graph(self, cfg, nodes):
        return {"configs": {cfg: {"flags": [], "normal": {"nodes": nodes, "edges": []}}}, "metadata": {}}

    def test_tokio_in_smol_only_and_embedded(self):
        rules = enforce.Rules(REAL_RULES)
        v = enforce.package_violations(self.graph("tns-smol", ["tokio@1.0.0", "smol@2.0.0"]), rules)
        self.assertEqual([x["id"] for x in v], ["config-closure:tns-smol->tokio"])
        v = enforce.package_violations(self.graph("default", ["tokio@1.0.0"]), rules)
        self.assertEqual([x["id"] for x in v], ["config-closure:default->tokio"])
        self.assertEqual(enforce.package_violations(self.graph("tns", ["tokio@1.0.0"]), rules), [])

    def test_c_backed_engine(self):
        rules = enforce.Rules(REAL_RULES)
        v = enforce.package_violations(self.graph("default", ["rusqlite@0.3.0"]), rules)
        self.assertEqual([x["category"] for x in v], ["c-backed-engine"])

    def test_facade_reexport_allowlist(self):
        rules = enforce.Rules(REAL_RULES)
        re_ = [{"path": "trixdb_core::Value", "file": "f", "line": 1}, {"path": "trixdb_sql::Engine", "file": "f", "line": 2}]
        self.assertEqual([v["to"] for v in enforce.facade_violations(re_, rules)], ["trixdb_sql::Engine"])


class CargoFixtureTests(Tmp):
    """Real offline workspaces driven through check.py + cargo."""

    def test_passing_workspace(self):
        code, out = self.cargo_check(self.copy_ws())
        self.assertEqual(code, 0, out)
        self.assertIn("graph check passed", out)

    def test_forbidden_direct_package_edge(self):
        ws = self.copy_ws()
        m = ws / "crates" / "trixdb-ir" / "Cargo.toml"
        m.write_text(m.read_text() + 'trixdb-storage = { path = "../trixdb-storage" }\n')
        code, out = self.cargo_check(ws)
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION package-edge:trixdb-ir->trixdb-storage", out)

    def test_forbidden_transitive_tokio(self):
        ws = self.copy_ws()
        m = ws / "crates" / "trixdb-ir" / "Cargo.toml"
        m.write_text(m.read_text() + 'trixdb-glue = { path = "../trixdb-glue" }\n')
        g = ws / "crates" / "trixdb-glue" / "Cargo.toml"
        g.write_text(g.read_text() + 'tokio = { path = "../../stubs/tokio" }\n')
        code, out = self.cargo_check(ws)
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION closure-forbidden:trixdb-ir->tokio", out)
        self.assertIn("VIOLATION config-closure:default->tokio", out)
        self.assertIn("VIOLATION config-closure:wasm32->tokio", out)
        self.assertNotIn("config-closure:tns->tokio", out)

    def test_tokio_hidden_in_smol_only_graph(self):
        ws = self.copy_ws()
        m = ws / "crates" / "trixdb-server-tns" / "Cargo.toml"
        m.write_text(m.read_text().replace('runtime-smol = ["dep:smol"]', 'runtime-smol = ["dep:smol", "dep:tokio"]'))
        code, out = self.cargo_check(ws)
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION config-closure:tns-smol->tokio", out)

    def test_graph_json_is_deterministic_and_separates_kinds(self):
        ws = self.copy_ws()
        a, b = self.tmp / "a.json", self.tmp / "b.json"
        for p in (a, b):
            self.assertEqual(run_cli("graph", "--manifest-path", str(ws / "Cargo.toml"), "--offline",
                                     "--only-configs", "default,tns", "--out", str(p))[0], 0)
        self.assertEqual(a.read_text(), b.read_text())
        doc = json.loads(a.read_text())
        self.assertEqual(sorted(doc["metadata"]["default"]["edges"]), ["build", "dev", "normal"])
        self.assertIn(["trixdb@0.1.0", "trixdb-engine@0.1.0"], doc["configs"]["default"]["normal"]["edges"])
        self.assertNotIn("tokio@1.0.0", doc["configs"]["default"]["normal"]["nodes"])
        self.assertIn("tokio@1.0.0", doc["configs"]["tns"]["normal"]["nodes"])


if __name__ == "__main__":
    unittest.main()
