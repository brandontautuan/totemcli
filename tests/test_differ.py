"""Fixtures for src/differ.py. They run the script directly, without a sandbox."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = (Path(__file__).parents[1] / "src/differ.py").read_text(encoding="utf-8")
MARKER = "0123456789abcdef" * 2


def compare(left, right, check, name="calc.py", entry="checks.py", extra=None):
    with tempfile.TemporaryDirectory() as folder:
        # Windows cannot remove a working directory that is still in use.
        root = Path(folder).resolve()
        for side, source in (("left", left), ("right", right)):
            for path, text in {name: source, entry: check, **(extra or {})}.items():
                file = root / side / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text(text, encoding="utf-8")
        result = subprocess.run(
            [sys.executable, "-I", "-S", "-B", "-c", SCRIPT, json.dumps([name]),
             str(root / "left"), str(root / "right"), entry],
            input=MARKER, capture_output=True, text=True, timeout=30, cwd=root,
        )
    text, found, report = result.stdout.rpartition(MARKER)
    if not found:
        raise AssertionError(result.stderr)
    assert not text, "Project output must not reach the report"
    return json.loads(report)


class Differ(unittest.TestCase):
    def test_shows_an_input_the_check_missed(self):
        report = compare(
            "def gap(x, y): return y - x\n",
            "def gap(x, y): return abs(x - y)\n",
            "from calc import gap\nassert gap(6, 9) == 3\n",
        )
        self.assertEqual(
            report["example"], dict(call="gap(6, 1)", left="returns -5", right="returns 5", unusual=False)
        )
        self.assertGreater(report["tried"], report["differing"])

    def test_equal_behaviour_is_not_a_difference(self):
        report = compare(
            "def total(xs): return sum(xs)\n",
            "def total(xs):\n    out = 0\n    for x in xs: out += x\n    return out\n",
            "import unittest\nfrom calc import total\nclass T(unittest.TestCase):\n"
            "    def test_total(self): self.assertEqual(total([1, 2.5, 3]), 6.5)\nunittest.main()\n",
        )
        self.assertEqual((report["differing"], report["example"]), (0, None))
        self.assertGreater(report["tried"], 20)

    def test_an_ordinary_input_is_preferred_over_an_edge_case(self):
        # Both the empty list and [3, 3, 2] differ. The second needs no debate.
        report = compare(
            "def top(xs): return max(xs) if xs.count(max(xs)) == 1 else None\n",
            "def top(xs): return max(xs) if xs else 0\n",
            "from calc import top\nassert top([3, 9, 2]) == 9\n",
        )
        self.assertFalse(report["example"]["unusual"])
        self.assertNotIn("[]", report["example"]["call"])

    def test_two_answers_are_preferred_over_a_crash(self):
        report = compare(
            "def largest(xs):\n    best = 0\n    for x in xs: best = max(best, x)\n    return best\n",
            "def largest(xs): return max(xs)\n",
            "from calc import largest\ndef test_largest(): assert largest([3, 9, 2]) == 9\n",
        )
        self.assertEqual(
            report["example"], dict(call="largest([-1])", left="returns 0", right="returns -1", unusual=True)
        )

    def test_a_crash_is_shown_when_nothing_else_differs(self):
        report = compare(
            "def first(s): return s[0]\n",
            "def first(s): return s[0] if s else ''\n",
            "from calc import first\nassert first('ab') == 'a'\n",
        )
        self.assertEqual(
            report["example"],
            dict(call="first('')", left="raises IndexError", right="returns ''", unusual=True),
        )

    def test_in_place_changes_are_compared(self):
        report = compare(
            "def tidy(xs): xs.sort()\n",
            "def tidy(xs): xs.sort(key=abs)\n",
            "from calc import tidy\nxs = [3, 1, 2]\ntidy(xs)\nassert xs == [1, 2, 3]\n",
        )
        self.assertIsNotNone(report["example"])

    def test_random_results_and_objects_are_left_out(self):
        for body in ("import random\ndef pick(n): return n and random.random()\n",
                     "class Box: pass\ndef pick(n): return Box()\n"):
            with self.subTest(body):
                report = compare(
                    body, body + "# changed\n", "from calc import pick\nassert pick(5)\n"
                )
                self.assertEqual(report["differing"], 0)

    def test_each_version_keeps_its_own_helper_and_state(self):
        # The helper is imported inside the call, after both versions have loaded.
        report = compare(
            "def price(n):\n    from rates import RATE\n    return n * RATE\n",
            "SEEN = []\ndef price(n):\n    from rates import RATE\n    return RATE * n\n",
            "from pkg.calc import price\nassert price(2) == 6\nprint('noise')\n",
            name="pkg/calc.py", extra={"rates.py": "RATE = 3\n"},
        )
        self.assertEqual(report["differing"], 0)
        self.assertGreater(report["tried"], 3)

    def test_only_calls_from_the_check_are_varied(self):
        # _half is never called with an odd number by the public function.
        source = "def _half(n): return n {0} 2\ndef halves(n): return _half(n * 2)\n"
        report = compare(
            source.format("//"), source.format("/"),
            "from calc import halves\nassert halves(4) == 4\n",
        )
        self.assertEqual(report["differing"], 0)

    @unittest.skipUnless(hasattr(__import__("signal"), "setitimer"), "interval timer")
    def test_an_endless_loop_does_not_stop_the_comparison(self):
        report = compare(
            "def down(n):\n    while n != 0: n -= 1\n    return 'done'\n",
            "def down(n): return 'done' if n >= 0 else 'below'\n",
            "from calc import down\nassert down(3) == 'done'\n",
        )
        self.assertGreater(report["tried"], 0)
        self.assertEqual(report["differing"], 0)


if __name__ == "__main__":
    os.environ.pop("PYTHONPATH", None)
    unittest.main()
