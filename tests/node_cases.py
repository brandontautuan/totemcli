"""Local Node.js discovery and real verifier entry points. No model calls."""
import json
import os
import shutil
import subprocess
import sys
import unittest
from pathlib import Path


def native_node():
    if sys.platform != "darwin" or not shutil.which("node"):
        return False
    try:
        version = subprocess.check_output(["node", "--version"], text=True, timeout=5)
        return int(version.lstrip("v").split(".")[0]) >= 24
    except (OSError, ValueError, subprocess.SubprocessError):
        return False


class NodeTests:
    def node_project(self):
        (self.root / "src").mkdir()
        (self.root / "tests").mkdir()
        source = self.root / "src" / "pricing.ts"
        source.write_text(
            "import {scale} from './scale.ts';\n"
            "export function pricing(n:number) { return scale(n) - 3; }\n"
            "export const currency = 'EU';\n"
        )
        (source.parent / "scale.ts").write_text("export const scale = (n:number)=> n * 2;\n")
        test = self.root / "tests" / "pricing.test.ts"
        test.write_text(
            "import {test} from 'node:test';\n"
            "import assert from 'node:assert/strict';\n"
            "import {pricing, currency} from '../src/pricing.ts';\n"
            "test('prices', () => assert.equal(pricing(4),11));\n"
            "test('currency', () => assert.equal(currency, 'EUR'));\n"
        )
        subprocess.run(["git", "init", "-q"], cwd=self.root, env=self.env, check=True)
        subprocess.run(["git", "add", "--", "src", "tests"], cwd=self.root, env=self.env, check=True)
        return source, test

    def test_node_plan_and_trace_stay_in_scope(self):
        source, test = self.node_project()
        (self.root / "untracked.ts").write_text("export const value = 12;\n")
        source.write_text(source.read_text() + "import '../untracked.ts';\n")
        plan = json.loads(self.run_cli("--plan", "fix pricing.ts"))
        self.assertEqual(plan["editable"], "src/pricing.ts")
        self.assertEqual(plan["test"], "tests/pricing.test.ts")
        self.assertEqual(plan["supporting"], ["src/scale.ts"])
        self.assertEqual(plan["untracked"], ["untracked.ts"])
        traced = self.run_cli("--trace", "--file", "tests/" + test.name)
        self.assertIn("src/scale.ts", traced)
        self.assertNotIn("untracked.ts", traced)
        self.assertEqual(self.server.calls, [])

    def test_node_commonjs_trace_avoids_false_matches(self):
        (self.root / "entry.cjs").write_text(
            "const a = require('./lib'); const b = require('./util');\n"
            "// require('./other.js')\nconst f = \"require('./other.js')\";\n"
            "require('pkg'); require('./' + name); require('./unseen.js');\n"
        )
        (self.root / "lib").mkdir()
        for path in ("lib/index.js", "util.js", "other.js"):
            (self.root / path).write_text("module.exports = 4;\n")
        traced = self.run_cli("--file", "entry.cjs", "--trace")
        self.assertIn("lib/index.js", traced)
        self.assertIn("util.js", traced)
        self.assertNotIn("other.js", traced)
        self.assertFalse(self.server.calls)

    def test_node_plan_follows_dotted_module_names(self):
        (self.root / "price.utils.js").write_text("exports.total = n => n - 1;\n")
        (self.root / "price.js").write_text("exports.total = () => 0;\n")
        (self.root / "price.test.js").write_text(
            "const {test} = require('node:test');\n"
            "const assert = require('node:assert/strict');\n"
            "const {total} = require('./price.utils');\n"
            "test('total', () => assert.equal(total(2), 3));\n"
        )
        subprocess.run(["git", "init", "-q"], cwd=self.root, env=self.env, check=True)
        subprocess.run(["git", "add", "--", "*.js"], cwd=self.root, env=self.env, check=True)
        plan = json.loads(self.run_cli("--plan", "fix total"))
        self.assertEqual(plan["editable"], "price.utils.js")
        self.assertEqual(plan["test"], "price.test.js")
        self.assertEqual(plan["supporting"], [])
        self.assertFalse(self.server.calls)

    def test_node_trace_jsx_and_extensionless_imports_requires_unique_source(self):
        (self.root / "Card.tsx").write_text(
            "import {Title} from './Title';\n"
            "import {Badge} from './ui';\n"
            "import {choose} from './ambiguous';\n"
            "export function Card() { return <Title><Badge/></Title> }\n"
        )
        (self.root / "ui").mkdir()
        for name in ("Title.jsx", "ui/index.tsx", "ambiguous.js", "ambiguous.ts"):
            (self.root / name).write_text("export const demo=1;\n")
        trace = self.run_cli("--file", "Card.tsx", "--trace")
        self.assertIn("Title.jsx", trace)
        self.assertIn("ui/index.tsx", trace)
        self.assertNotIn("ambiguous.js", trace)
        self.assertNotIn("ambiguous.ts", trace)
        self.run_cli("--solve", "--file", "Title.jsx", "--test", "Card.tsx", "fix", success=False)
        self.assertFalse(self.server.calls)

    @unittest.skipUnless(native_node(), "macOS with Node.js 24+")
    def test_node_fix_rechecks_multiple_spans_and_private_guard(self):
        source, test = self.node_project()
        initial = source.read_text()
        guard = self.root / "private.test.ts"
        guard.write_text(
            "import {test} from 'node:test'; import assert from 'node:assert/strict';\n"
            "import {pricing} from './src/pricing.ts';\n"
            "test('private value', () => assert.equal(pricing(802),1607));\n"
        )
        self.server.edits = [[
            {"before": "'EU'", "after": "'EUR'"},
            {"before": "scale(n) - 3", "after": "scale(n) + 3"},
        ]]
        self.run_cli("--check", "--project", "--test", "tests/" + test.name, success=False)
        diff = self.run_cli("--fix", "fix pricing.ts", "--guard", guard.name)
        self.assertIn("scale(n) + 3", diff)
        self.assertIn("'EUR'", diff)
        self.assertEqual(source.read_text(), initial)
        self.assertEqual(len(self.server.calls), 1)
        self.assertNotIn("1607", str(self.server.calls))
        self.assertNotIn("private.test", str(self.server.calls))
        subprocess.run(["git", "apply", "-"], input=diff, text=True, cwd=self.root, check=True)
        result = self.run_cli("--check", "--project", "--test", "tests/" + test.name, "--guard", guard.name)
        self.assertIn("Node.js tests 2", result)
        self.assertIn("guard 1 passed", result)
        guard.write_text(guard.read_text().replace("1607", "1234"))
        self.run_cli("--check", "--project", "--test", "tests/" + test.name, "--guard", guard.name, success=False)
        self.assertEqual(len(self.server.calls), 1)

    @unittest.skipUnless(native_node(), "macOS with Node.js 24+")
    def test_node_checks_require_completed_real_cases(self):
        (self.root / "value.cjs").write_text("module.exports = 7;\n")
        check = self.root / "value.spec.cjs"
        flags = ("--file", "value.cjs", "--test", check.name)
        for invalid in [
            "process.exit(0)", "console.log('ok 1')", "require('./missing.cjs')",
            "require('node:test').skip('later', () => {})",
            "require('node:test').todo('later')",
        ]:
            check.write_text(invalid + "\n")
            self.run_cli("--check", *flags, success=False)
            self.run_cli("--solve", *flags, "repair", success=False)
        self.assertFalse(self.server.calls)
        check.write_text(
            "const test=require('node:test');const assert=require('node:assert/strict');\n"
            "test('value', async () => {assert.equal(require('./value.cjs'),7)});\n"
        )
        self.assertIn("Node.js tests 1", self.run_cli("--check", *flags))

    def test_container_check_requires_explicit_pinned_image(self):
        self.env["TOTEMCLI_VERIFY_IMAGE"] = "node:latest"
        (self.root / "demo.py").write_text("v = 2\n")
        (self.root / "checks.py").write_text("from demo import v\nassert v == 2\n")
        self.run_cli("--check", "--file", "demo.py", "--test", "checks.py", success=False)
        self.assertFalse(self.server.calls)

    @unittest.skipUnless(os.environ.get("TC_TEST_IMAGE"), "opt-in local Docker verifier")
    def test_container_check_end_to_end(self):
        self.env["HOME"] = str(Path.home())
        self.env["TOTEMCLI_VERIFY_IMAGE"] = os.environ["TC_TEST_IMAGE"]
        self.env["DOCKER_HOST"] = "tcp://invalid.invalid"
        for file, test, body, checks in [
            ("calc.py", "checks.py", "def f(n):return n+2\n", "from calc import f\nassert f(3)==5\n"),
            ("calc.mts", "test.mts", "export const f = (n:number) => n+2;\n",
             "import {test} from 'node:test';import {strictEqual} from 'node:assert';"
             "import {f} from './calc.mts';test('f',()=>strictEqual(f(3),5));\n"),
        ]:
            (self.root / test).write_text(checks)
            (self.root / file).write_text(body.replace("+2", "-2"))
            flags = ("--file", file, "--test", test)
            self.run_cli("--check", *flags, success=False)
            self.server.answers = [json.dumps({"before": "-2", "after": "+2"})]
            diff = self.run_cli("--solve", *flags, "repair")
            self.assertIn("n+2", diff)
            self.assertNotIn("n+2", (self.root / file).read_text())
            (self.root / file).write_text(body)
            self.assertIn("Passed", self.run_cli("--check", *flags))
