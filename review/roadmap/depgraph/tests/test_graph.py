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

    def git(self, repo, *a):
        import subprocess
        subprocess.run(["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t", *a], check=True,
                       capture_output=True)

    def commit_files(self, repo: Path, *names: str):
        if not (repo / ".git").exists():
            self.git(repo, "init", "-q")
        self.git(repo, "add", *names)
        self.git(repo, "commit", "-q", "-m", "baseline")

    def copy_ws(self) -> Path:
        dst = self.tmp / "ws"
        shutil.copytree(FIX / "fx_ok", dst)
        shutil.copytree(FIX / "stubs", self.tmp / "stubs")  # registry stand-ins live outside the workspace
        return dst

    def cargo_check(self, ws: Path, configs="default,minimal,tns,tns-smol,wasm32,workspace", exc=None,
                    target_boundaries=False):
        exc = exc or self.tmp / "none.json"
        rules = json.loads(json.dumps(REAL_RULES))
        rules["external_path_packages"] += ["tokio", "smol", "sqlparser"]  # offline stand-ins for registry crates
        rules["components"]["core"]["packages"].append("trixdb-glue")  # helper crate of the fixture workspace
        if target_boundaries:
            rules["target_boundaries"]["enforce"] = True
        (self.tmp / "rules.json").write_text(json.dumps(rules), encoding="utf-8")
        if not exc.exists():
            exc.write_text(json.dumps({"exceptions": [], "max": {}}), encoding="utf-8")
            self.commit_files(self.tmp, exc.name)
        return run_cli("check", "--manifest-path", str(ws / "Cargo.toml"), "--offline", "--no-modules",
                       "--no-facade", "--only-configs", configs, "--exceptions", str(exc),
                       "--rules", str(self.tmp / "rules.json"),
                       "--repo", str(self.tmp))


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

    def test_sql_frontends_keep_package_boundaries(self):
        src = self.tmp / REAL_RULES["frontend_modules"]["src"]
        (src / "dialect").mkdir(parents=True)
        (src / "lib.rs").write_text("pub mod frontend; pub mod dialect; mod ddl;")
        (src / "ddl.rs").write_text("use crate::dialect::oracle::Allowed;")
        (src / "frontend.rs").write_text("use crate::dialect::mysql::Command;")
        (src / "dialect/mod.rs").write_text("pub mod mysql; pub mod oracle;")
        (src / "dialect/mysql.rs").write_text("use crate::frontend::Allowed; use super::oracle::Statement;")
        (src / "dialect/oracle.rs").write_text("use trixdb_engine::Session; use crate::ddl::Definition;")
        edges = {(v["from_component"], v["to_component"])
                 for v in modules.frontend_violations(self.tmp, REAL_RULES)}
        self.assertEqual(edges, {("frontend-support", "dialect-mysql"),
                                 ("dialect-mysql", "dialect-oracle"),
                                 ("dialect-oracle", "engine"), ("dialect-oracle", "sql-frontend")})

    def test_finds_nested_group_super_and_reexport_but_ignores_comments_strings_tests(self):
        rep = self.analyze(self.setup_repo())
        got = sorted((v["category"], v["from"], v["to"]) for v in rep["violations"])
        self.assertEqual(got, [
            ("module-edge", "low", "high"),       # hidden in nested use group
            ("module-edge", "low", "mid"),        # core -> catalog (plain use)
            ("module-edge", "mid", "high"),       # super:: inline and crate::Thing re-export
            ("module-edge", "noise", "high"),     # $crate:: path inside a macro body
            ("module-external", "low", "sqlparser"),  # code use only; string/comment/test ignored
        ])
        low_high = next(v for v in rep["violations"] if (v["from"], v["to"]) == ("low", "high"))
        self.assertEqual(low_high["example"], "src/low.rs:11")
        self.assertEqual(rep["unmapped"], [])

    def test_cli_fails_then_passes_with_exceptions_then_stale_and_increase(self):
        repo = self.setup_repo()
        base = ["check", "--repo", str(repo), "--rules", str(repo / "rules.json"), "--no-cargo", "--no-facade"]
        exc = repo / "exc.json"
        empty = {"exceptions": [], "max": {}}
        (repo / "empty.json").write_text(json.dumps(empty), encoding="utf-8")
        self.commit_files(repo, "empty.json")
        code, out = run_cli(*base, "--exceptions", str(repo / "empty.json"))
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION module-edge:low->high", out)
        self.assertEqual(run_cli("init-exceptions", "--repo", str(repo), "--rules", str(repo / "rules.json"),
                                 "--no-cargo", "--no-facade", "--exceptions", str(exc))[0], 2)  # needs every check
        rules = enforce.Rules(json.loads((repo / "rules.json").read_text(encoding="utf-8")))
        rep = self.analyze(repo)
        doc = enforce.new_exceptions_doc(enforce.module_violations(rep), rules)
        exc.write_text(json.dumps(doc), encoding="utf-8")
        self.commit_files(repo, "exc.json")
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

    def test_runtime_ownership_is_non_waivable_even_with_empty_exceptions(self):
        v = [{"category": "runtime-ownership", "from": "default", "to": "tokio",
              "id": "runtime-ownership:default->tokio", "detail": "runtime in memory closure"}]
        empty = {"exceptions": [], "max": {}}
        res = enforce.evaluate(v, empty, {"runtime-ownership"})
        self.assertEqual(res["covered"], 0)
        self.assertTrue(any(e.startswith("VIOLATION runtime-ownership:default->tokio")
                            for e in res["errors"]), res["errors"])
        waived = {
            "exceptions": [{
                "id": "runtime-ownership:default->tokio",
                "category": "runtime-ownership",
                "from": "default",
                "to": "tokio",
                "owner_goal": "A",
                "removal_milestone": "A complete",
            }],
            "max": {"runtime-ownership": 1},
        }
        res = enforce.evaluate(v, waived, {"runtime-ownership"})
        self.assertTrue(any("NON-WAIVABLE exception" in e for e in res["errors"]), res["errors"])
        self.assertTrue(any(e.startswith("VIOLATION runtime-ownership:default->tokio")
                            for e in res["errors"]), res["errors"])
        self.assertEqual(res["covered"], 0)
        with self.assertRaises(ValueError):
            enforce.new_exceptions_doc(v, enforce.Rules(REAL_RULES))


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


class UnsupportedTargetEdgeTests(unittest.TestCase):
    """An edge cargo reports only for a target no build supports."""

    CHAIN = [["trixdb-core@1", "uuid@1"], ["uuid@1", "js-sys@1"], ["js-sys@1", "futures-util@1"]]

    def ids(self, all_edges, wasm_edges=()):
        def tree(target, edges):
            nodes = sorted({n for edge in edges for n in edge})
            return {"flags": ["--target", target], "normal": {"nodes": nodes, "edges": list(edges)}}

        graph = {"configs": {
            "workspace": tree("all", all_edges),
            "wasm32": tree("wasm32-unknown-unknown", wasm_edges),
        }}
        return {v["id"] for v in enforce.package_violations(graph, enforce.Rules(REAL_RULES))}

    def test_listed_edge_is_not_followed(self):
        self.assertEqual(self.ids(self.CHAIN), set())

    def test_another_path_to_the_same_crate_is_still_forbidden(self):
        edges = self.CHAIN + [["trixdb-core@1", "futures-util@1"]]
        self.assertEqual(self.ids(edges), {"closure-forbidden:trixdb-core->futures-util"})

    def test_listed_edge_in_a_supported_build_is_reported(self):
        self.assertIn("closure-forbidden:uuid@1->js-sys@1", self.ids(self.CHAIN, self.CHAIN[:2]))

    def test_a_version_spec_exempts_that_version_line_only(self):
        tail = ["js-sys@1", "futures-util@1"]
        for version, expected in [
            ("0.4.4", set()),
            ("0.2.16", {"closure-forbidden:trixdb-core->futures-util"}),
            ("0.40.0", {"closure-forbidden:trixdb-core->futures-util"}),
        ]:
            rng = f"getrandom@{version}"
            edges = [["trixdb-core@1", rng], [rng, "js-sys@1"], tail]
            self.assertEqual(self.ids(edges), expected, version)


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
        g.write_text(g.read_text() + 'tokio = { path = "../../../stubs/tokio" }\n')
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

    def test_target_boundary_engine_forbidden_dialect_dependency(self):
        ws = self.copy_ws()
        dialect = ws / "crates" / "trixdb-dialect-oracle"
        (dialect / "src").mkdir(parents=True)
        (dialect / "src" / "lib.rs").write_text("pub fn thing() {}\n", encoding="utf-8")
        (dialect / "Cargo.toml").write_text(
            '[package]\nname = "trixdb-dialect-oracle"\nversion.workspace = true\n'
            'edition.workspace = true\n', encoding="utf-8")
        m = ws / "crates" / "trixdb-engine" / "Cargo.toml"
        m.write_text(m.read_text().replace(
            "[features]",
            'trixdb-dialect-oracle = { path = "../trixdb-dialect-oracle" }\n\n[features]',
        ))
        (ws / "crates" / "trixdb-engine" / "src" / "lib.rs").write_text(
            "pub fn check() { let _ = trixdb_dialect_oracle::thing; }\n", encoding="utf-8")
        code, out = self.cargo_check(ws, target_boundaries=True)
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION target-boundary:trixdb-engine->trixdb-dialect-oracle", out)
        self.assertIn("VIOLATION target-boundary:module:trixdb-engine->trixdb_dialect_oracle", out)

    def test_target_boundary_parser_hidden_behind_public_reexport(self):
        ws = self.copy_ws()
        (ws / "crates" / "trixdb-engine" / "src" / "lib.rs").write_text(
            "mod hidden { pub use sqlparser::ast::Statement; }\n"
            "pub use crate::hidden::Statement;\n", encoding="utf-8")
        code, out = self.cargo_check(ws, target_boundaries=True)
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION target-boundary:public-export:trixdb-engine->sqlparser", out)
        self.assertIn("through hidden", out)

    def test_target_boundary_engine_forbidden_frontend_support_dependency(self):
        ws = self.copy_ws()
        support = ws / "crates" / "trixdb-frontend-support"
        (support / "src").mkdir(parents=True)
        (support / "src" / "lib.rs").write_text("pub fn f() {}\n", encoding="utf-8")
        (support / "Cargo.toml").write_text(
            '[package]\nname = "trixdb-frontend-support"\nversion.workspace = true\n'
            'edition.workspace = true\n[dependencies]\ntrixdb-core = { path = "../trixdb-core" }\n',
            encoding="utf-8")
        m = ws / "crates" / "trixdb-engine" / "Cargo.toml"
        m.write_text(m.read_text().replace(
            "[features]",
            'trixdb-frontend-support = { path = "../trixdb-frontend-support" }\n\n[features]',
        ))
        code, out = self.cargo_check(ws, target_boundaries=True)
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION target-boundary:trixdb-engine->trixdb-frontend-support", out)

    def test_target_boundary_compiler_port_is_allowed_from_engine(self):
        ws = self.copy_ws()
        port = ws / "crates" / "trixdb-compiler-port"
        (port / "src").mkdir(parents=True)
        (port / "src" / "lib.rs").write_text("pub fn port() {}\n", encoding="utf-8")
        (port / "Cargo.toml").write_text(
            '[package]\nname = "trixdb-compiler-port"\nversion.workspace = true\n'
            'edition.workspace = true\n[dependencies]\ntrixdb-core = { path = "../trixdb-core" }\n',
            encoding="utf-8")
        m = ws / "crates" / "trixdb-engine" / "Cargo.toml"
        m.write_text(m.read_text().replace(
            "[features]",
            'trixdb-compiler-port = { path = "../trixdb-compiler-port" }\n\n[features]',
        ))
        code, out = self.cargo_check(ws, target_boundaries=True)
        self.assertEqual(code, 0, out)

    def test_target_boundary_listener_cannot_parse_sql_state(self):
        ws = self.copy_ws()
        (ws / "crates" / "trixdb-server-tns" / "src" / "lib.rs").write_text(
            "pub fn classify(sql: &str) -> bool { trixdb_sql::is_plsql_block(sql) }\n",
            encoding="utf-8")
        code, out = self.cargo_check(ws, target_boundaries=True)
        self.assertEqual(code, 1, out)
        self.assertIn(
            "VIOLATION target-boundary:listener:trixdb-server-tns->trixdb_sql::is_plsql_block",
            out,
        )

    def test_runtime_entering_memory_only_closure_fails_with_empty_exceptions(self):
        ws = self.copy_ws()
        m = ws / "crates" / "trixdb-core" / "Cargo.toml"
        m.write_text(m.read_text() + 'tokio = { path = "../../../stubs/tokio" }\n')
        code, out = self.cargo_check(ws)  # default empty exception file
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION runtime-ownership:default->tokio", out)
        self.assertIn("VIOLATION runtime-ownership:trixdb-core->tokio", out)
        self.assertIn("0 covered by exceptions", out)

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


class SpecTests(unittest.TestCase):
    """Check allowed edges against the component contract and named extras."""

    G08 = {
        "core": [], "storage": ["core"], "catalog": ["core", "storage"], "ir": ["core"],
        "rowstore": ["core", "storage", "catalog", "ir"], "planner": ["core", "ir", "catalog"],
        "executor": ["core", "ir", "rowstore", "catalog", "storage"],
        "dialect-oracle": ["core", "ir", "catalog"], "dialect-mysql": ["core", "ir", "catalog"],
        "engine": ["core", "storage", "catalog", "ir", "rowstore", "planner", "executor"],
        "sql-frontend": ["engine", "core", "storage", "catalog", "ir", "rowstore", "planner", "executor", "frontend-support", "dialect-oracle", "dialect-mysql"],
        "server": ["engine", "core", "sql-frontend"], "facade": ["engine", "core", "server", "sql-frontend"],
    }
    EXTRA_COMPONENTS = {"syntax", "frontend-support", "compiler-port", "sql-monolith", "observer", "wire-codec"}
    EXTRA_EDGES = {("dialect-oracle", "frontend-support"), ("dialect-mysql", "frontend-support"),
                   ("dialect-oracle", "compiler-port"), ("dialect-mysql", "compiler-port"),
                   ("dialect-oracle", "executor"), ("dialect-mysql", "executor"),
                   ("dialect-oracle", "rowstore"), ("dialect-mysql", "rowstore"),
                   ("frontend-support", "compiler-port"),
                   ("frontend-support", "executor"), ("frontend-support", "rowstore"),
                   ("engine", "compiler-port"),
                   ("sql-frontend", "compiler-port"), ("server", "wire-codec"),
                   ("dialect-oracle", "syntax"), ("dialect-mysql", "syntax"), ("frontend-support", "syntax"),
                   ("sql-frontend", "syntax"), ("server", "syntax"), ("facade", "syntax")}

    def test_rules_equal_g08_table(self):
        comps = REAL_RULES["components"]
        self.assertEqual(set(comps), set(self.G08) | self.EXTRA_COMPONENTS)
        for name, want in self.G08.items():
            got = set(comps[name]["allow"]) - {b for a, b in self.EXTRA_EDGES if a == name}
            self.assertEqual(got, set(want), name)
        self.assertEqual(
            comps["frontend-support"]["allow"],
            ["syntax", "core", "ir", "catalog", "compiler-port", "executor", "rowstore"],
        )
        self.assertEqual(
            comps["compiler-port"]["allow"],
            ["core", "storage", "catalog", "ir", "executor", "rowstore"],
        )
        self.assertEqual(comps["syntax"]["allow"], ["core"])
        self.assertEqual(comps["observer"]["allow"], ["*"])
        self.assertNotIn("sql-monolith", [c for v in comps.values() for c in v["allow"]])
        self.assertIn("server", REAL_RULES["no_peer_edges"])


class IncorrectBaselineTests(Tmp):
    """Mandatory identity ratchet through the real CLI, with a real git history."""

    def git(self, repo, *a):
        import subprocess
        subprocess.run(["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@t", *a], check=True,
                       capture_output=True)

    def make_repo(self):
        repo = self.tmp / "gr"
        repo.mkdir()
        self.git(repo, "init", "-q")
        mod = ModuleFixtureTests(methodName="test_unmapped_module_fails")
        mod.tmp = self.tmp
        shutil.copytree(FIX / "fx_module" / "src", repo / "src")
        rules = json.loads(json.dumps(REAL_RULES))
        rules["module_check"].update({"src": "src", "units": ModuleFixtureTests.UNITS, "ignore_units": ["<root>"]})
        rules["facade"]["crate_dir"] = "src"
        (repo / "rules.json").write_text(json.dumps(rules), encoding="utf-8")
        rep = modules.analyze(repo / "src", rules["module_check"], rules, rel_to=repo)
        doc = enforce.new_exceptions_doc(enforce.module_violations(rep), enforce.Rules(rules))
        (repo / "exc.json").write_text(json.dumps(doc, indent=1), encoding="utf-8")
        self.git(repo, "add", "-A")
        self.git(repo, "commit", "-q", "-m", "genesis")
        return repo, doc

    def check(self, repo, *extra):
        return run_cli("check", "--repo", str(repo), "--rules", str(repo / "rules.json"), "--no-cargo",
                       "--no-facade", "--exceptions", str(repo / "exc.json"), *extra)

    def test_baseline_is_mandatory_and_identity_based(self):
        repo, doc = self.make_repo()
        code, out = self.check(repo)
        self.assertEqual(code, 0, out)
        # equal-count swap: replace one real exception by a fake id and swap the code to match
        swapped = json.loads(json.dumps(doc))
        victim = next(e for e in swapped["exceptions"] if e["id"] == "module-edge:mid->high")
        victim.update({"id": "module-edge:noise->mid", "from": "noise", "to": "mid", "sites": 1,
                       "files": ["src/noise.rs"]})
        (repo / "exc.json").write_text(json.dumps(swapped), encoding="utf-8")
        (repo / "src" / "mid.rs").write_text("pub struct Ok1;\npub struct Ok2;\n", encoding="utf-8")
        noise = repo / "src" / "noise.rs"
        noise.write_text(noise.read_text(encoding="utf-8") + "pub fn g() { let _ = crate::mid::Ok1; }\n",
                         encoding="utf-8")
        code, out = self.check(repo)
        self.assertEqual(code, 1, out)
        self.assertIn("EXCEPTION ADDED relative to baseline: module-edge:noise->mid", out)
        # committing the swap does not launder it: history is compared pairwise
        self.git(repo, "add", "-A")
        self.git(repo, "commit", "-q", "-m", "swap")
        code, out = self.check(repo)
        self.assertEqual(code, 1, out)
        self.assertIn("EXCEPTION ADDED relative to baseline", out)

    def test_raised_max_and_invalid_baselines(self):
        repo, doc = self.make_repo()
        raised = json.loads(json.dumps(doc))
        raised["max"]["module-edge"] += 1
        (repo / "exc.json").write_text(json.dumps(raised), encoding="utf-8")
        code, out = self.check(repo)
        self.assertEqual(code, 1, out)
        self.assertIn("COUNT INCREASE", out)
        (repo / "exc.json").write_text(json.dumps(doc), encoding="utf-8")
        code, out = self.check(repo, "--baseline-ref", "no-such-ref")
        self.assertEqual(code, 2, out)
        self.assertIn("BASELINE ERROR", out)
        # a repository with no committed exceptions history has no baseline
        fresh = self.tmp / "fresh"
        shutil.copytree(repo, fresh, ignore=shutil.ignore_patterns(".git"))
        self.git(fresh, "init", "-q")
        code, out = self.check(fresh)
        self.assertEqual(code, 2, out)
        self.assertIn("BASELINE ERROR", out)

    def test_epoch_above_permitted_constant_fails(self):
        from depgraph import baseline
        repo, doc = self.make_repo()
        bumped = json.loads(json.dumps(doc))
        bumped["epoch"] = baseline.PERMITTED_EPOCH + 1
        bumped["resets"] = [{"epoch": bumped["epoch"], "reason": "a perfectly good free-text reason"}]
        (repo / "exc.json").write_text(json.dumps(bumped), encoding="utf-8")
        code, out = self.check(repo)
        self.assertEqual(code, 1, out)
        self.assertIn("exceeds the permitted epoch", out)
        self.assertIn("reviewed code change", out)

    def test_baseline_file_is_additional_to_history(self):
        repo, doc = self.make_repo()
        smaller = json.loads(json.dumps(doc))
        smaller["exceptions"] = smaller["exceptions"][1:]
        smaller["max"]["module-edge"] -= 1
        (repo / "smaller.json").write_text(json.dumps(smaller), encoding="utf-8")
        self.assertEqual(self.check(repo)[0], 0)
        code, out = self.check(repo, "--baseline-file", str(repo / "smaller.json"))
        self.assertEqual(code, 1, out)
        self.assertIn("EXCEPTION ADDED relative to baseline", out)
        # and a baseline file cannot stand in for missing history
        fresh = self.tmp / "fresh2"
        shutil.copytree(repo, fresh, ignore=shutil.ignore_patterns(".git"))
        self.git(fresh, "init", "-q")
        self.assertEqual(self.check(fresh, "--baseline-file", str(repo / "exc.json"))[0], 2)

    def test_reset_needs_reason(self):
        repo, doc = self.make_repo()
        reset = json.loads(json.dumps(doc))
        reset["epoch"] = 2
        (repo / "exc.json").write_text(json.dumps(reset), encoding="utf-8")
        code, out = self.check(repo)
        self.assertEqual(code, 1, out)
        self.assertIn("has no reason", out)

    def test_site_growth_per_exception(self):
        repo, doc = self.make_repo()
        low = repo / "src" / "low.rs"
        low.write_text(low.read_text(encoding="utf-8") + "pub fn more() { let _ = crate::high::Other; }\n", encoding="utf-8")
        code, out = self.check(repo)
        self.assertEqual(code, 1, out)
        self.assertIn("SITE GROWTH module-edge:low->high", out)


class ScannerHoleTests(Tmp):
    def test_fail_closed_gaps_leading_colons_and_extern_crate_alias(self):
        src = self.tmp / "src"
        src.mkdir()
        (src / "lib.rs").write_text("mod low;\nmod ghost;\n#[path = \"x.rs\"]\nmod other;\n"
                                    "extern crate sqlparser as sp;\n", encoding="utf-8")
        (src / "low.rs").write_text("include!(\"gen.rs\");\npub fn a() { let _ = ::sqlparser::ast::A; }\n"
                                    "pub fn b() { let _ = sp::ast::B; }\n", encoding="utf-8")
        rules = json.loads(json.dumps(REAL_RULES))
        mcfg = rules["module_check"]
        mcfg["units"] = {"low": "core", "ghost": "core", "other": "core", "<root>": "engine"}
        rep = modules.analyze(src, mcfg, rules, rel_to=self.tmp)
        got = sorted((v["category"], v["from"], v["to"], v["sites"]) for v in rep["violations"])
        self.assertIn(("module-external", "low", "sqlparser", 2), got)  # ::sqlparser and aliased sp
        kinds = sorted(v["from"] for v in rep["violations"] if v["category"] == "scan-gap")
        self.assertEqual(kinds, ["include", "path-attr", "unresolved-mod"])


class UnmappedPackageTests(Tmp):
    def test_unmapped_crate_is_a_violation_and_closure_traverses_it(self):
        ws = self.copy_ws()
        new = ws / "crates" / "trixdb-newcrate"
        (new / "src").mkdir(parents=True)
        (new / "src" / "lib.rs").write_text("")
        (new / "Cargo.toml").write_text(
            '[package]\nname = "trixdb-newcrate"\nversion.workspace = true\nedition.workspace = true\n'
            '[dependencies]\ntrixdb-storage = { path = "../trixdb-storage" }\n'
            'tokio = { path = "../../../stubs/tokio" }\nsqlparser = { path = "../../../stubs/sqlparser" }\n')
        m = ws / "crates" / "trixdb-ir" / "Cargo.toml"
        m.write_text(m.read_text() + 'trixdb-newcrate = { path = "../trixdb-newcrate" }\n')
        code, out = CargoFixtureTests.cargo_check(self, ws)
        self.assertEqual(code, 1, out)
        self.assertIn("VIOLATION unmapped-package:trixdb-newcrate->", out)
        self.assertIn("VIOLATION external-dependency:trixdb-newcrate->tokio", out)
        self.assertIn("VIOLATION external-dependency:trixdb-newcrate->sqlparser", out)
        self.assertIn("VIOLATION package-edge:trixdb-ir->trixdb-storage", out)  # ir -> newcrate -> storage
        self.assertIn("VIOLATION closure-forbidden:trixdb-ir->tokio", out)

    def test_server_peer_edge_and_cargo_failure(self):
        ws = self.copy_ws()
        m = ws / "crates" / "trixdb-server-mysql" / "Cargo.toml"
        m.write_text(m.read_text() + 'trixdb-server-tns = { path = "../trixdb-server-tns" }\n')
        code, out = CargoFixtureTests.cargo_check(self, ws)
        self.assertEqual(code, 1, out)
        self.assertIn("package-edge:trixdb-server-mysql->trixdb-server-tns", out)
        code, out = run_cli("check", "--manifest-path", str(self.tmp / "nowhere" / "Cargo.toml"), "--offline",
                            "--no-modules", "--no-facade", "--only-configs", "default")
        self.assertEqual(code, 2, out)
        self.assertIn("CARGO ERROR", out)
        self.assertNotIn("Traceback", out)


if __name__ == "__main__":
    unittest.main()
