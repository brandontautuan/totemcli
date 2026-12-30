"""Portable checks for the embedded Python runner. No sandbox, model or CLI build."""
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

RUNNER = Path(__file__).resolve().parents[1] / "src" / "check.py"
MARKER = "0123456789abcdef0123456789abcdef"
SOURCE = """
def total(items): return sum(items)
def fast(items): return sum(items{slice})
"""
CASE = """
import unittest
from totals import fast, total
class Total(unittest.TestCase):
    total = staticmethod(total)
    def test_total(self): self.assertEqual(self.total([1, 2, 3]), 6)
"""
INHERITED = "class Fast(Total):\n    total = staticmethod(fast)\n"
IN_BLOCK = """
if True:
    class Fast(unittest.TestCase):
        def test_fast(self): self.assertEqual(fast([1, 2, 3]), 6)
"""
SHARED = CASE.replace("class Total", "class Shared").replace("staticmethod(total)", "staticmethod(fast)")


class Runner(unittest.TestCase):
    def check(self, checks, fixed, **helpers):
        """Run one check file. Return the exit code, unittest case count and diagnostics."""
        with TemporaryDirectory() as folder:
            files = {"checks": checks, "totals": SOURCE.format(slice="" if fixed else "[1:]"), **helpers}
            for name, text in files.items():
                (Path(folder) / f"{name}.py").write_text(text)
            result = subprocess.run(
                [sys.executable, "-I", "-S", "-B", str(RUNNER), str(Path(folder) / "checks.py")],
                input=MARKER, cwd=folder, text=True, capture_output=True, timeout=30,
            )
        _, found, counts = result.stdout.rpartition(MARKER)
        return result.returncode, int(counts.split()[1]) if found else None, result.stderr

    def assertCatches(self, checks, cases, **helpers):
        code, _, detail = self.check(checks, fixed=False, **helpers)
        self.assertEqual(code, 1, detail)
        self.assertIn("AssertionError", detail)
        code, count, detail = self.check(checks, fixed=True, **helpers)
        self.assertEqual((code, count), (0, cases), detail)

    def test_class_that_only_inherits_its_tests(self):
        self.assertCatches(CASE + INHERITED, 2)
        self.assertCatches(CASE + INHERITED + "unittest.main()\n", 2)

    def test_class_defined_inside_a_block(self):
        self.assertCatches(CASE + IN_BLOCK, 2)

    def test_imported_class_and_its_subclass(self):
        self.assertCatches(CASE + "from shared import Shared\n", 2, shared=SHARED)
        self.assertCatches(CASE + "from shared import Shared\nclass More(Shared): pass\n", 3, shared=SHARED)

    def test_second_name_for_a_class_runs_once(self):
        self.assertCatches(CASE + INHERITED + "Again = Fast\n", 2)

    def test_helper_tests_alone_are_not_evidence(self):
        code, count, detail = self.check("from shared import Shared\n", fixed=True, shared=SHARED)
        self.assertEqual((code, count), (78, None), detail)

    def test_imported_class_cannot_replace_an_assertion(self):
        quiet = SHARED + "    def assertEqual(self, *values): pass\n"
        code, count, detail = self.check(CASE + "from shared import Shared\n", fixed=False, shared=quiet)
        self.assertEqual((code, count), (78, None), detail)
        self.assertIn("overrides unittest internals", detail)


if __name__ == "__main__":
    unittest.main()
