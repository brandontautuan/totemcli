"""Compare two patches that passed the same Python checks. Verifier sandbox only.

The check records which functions it calls and with what. Those calls and small
variations of them then run against both versions, and the clearest difference
is reported. This is a hint for the person choosing. It never decides whether a
patch passes and is not sent to a model.

Both versions share this process, so either one could disturb the comparison.
Only calls with plain data are compared: no methods, objects or generators.
"""


def _main():
    import ast
    import contextlib
    import copy
    import functools
    import importlib
    import importlib.machinery
    import io
    import json
    import math
    import os
    import random
    import signal
    import sys
    import time
    import types
    import unittest

    LIMIT, CALLS, BUDGET, PER_CALL = 200, 8, 3.0, 0.25
    marker = os.read(0, 32).decode("ascii")
    names = json.loads(sys.argv[1])
    roots = [os.path.realpath(path) for path in sys.argv[2:4]]
    entry_name = sys.argv[4]
    changed = {os.path.join(root, *name.split("/")): (root, name) for root in roots for name in names}
    plain = (bool, int, float, str, bytes, type(None))

    class Slow(BaseException):
        pass

    def ring(*_):
        raise Slow

    timed = hasattr(signal, "setitimer")
    if timed:
        signal.signal(signal.SIGALRM, ring)

    # ---- Load both versions and record the calls made by the check --------
    found = {root: {} for root in roots}
    recorded = {}
    source_loader = importlib.machinery.SourceFileLoader
    load = source_loader.exec_module

    def record(key, function, entry):
        @functools.wraps(function)
        def call(*args, **kwargs):
            if sys._getframe(1).f_code.co_filename == entry:
                calls = recorded.setdefault(key, [])
                if len(calls) < CALLS and known((args, kwargs)):
                    calls.append(copy.deepcopy((args, kwargs)))
            return function(*args, **kwargs)

        return call

    def exec_module(self, module):
        load(self, module)
        root, name = changed.get(os.path.realpath(self.path), (None, None))
        if root is None:
            return
        entry = os.path.join(root, *entry_name.split("/"))
        for label, value in list(vars(module).items()):
            if (
                callable(value)
                and not isinstance(value, type)
                and getattr(value, "__module__", None) == module.__name__
            ):
                found[root][(name, label)] = value
                setattr(module, label, record((name, label), value, entry))

    source_loader.exec_module = exec_module
    baseline = set(sys.modules)
    loaded = {}

    def run_check(root):
        entry = os.path.join(root, *entry_name.split("/"))
        os.chdir(root)
        sys.path[:0] = [root, os.path.dirname(entry)]
        sys.argv = [entry]
        module = types.ModuleType("__main__")
        module.__file__ = entry
        sys.modules["__main__"] = module
        unittest.main = lambda *args, **kwargs: None
        with open(entry, "rb") as file:
            tree = ast.parse(file.read(), filename=entry)
        exec(compile(tree, entry, "exec"), vars(module))
        for node in tree.body:
            if isinstance(node, ast.FunctionDef) and node.name.startswith("test_"):
                vars(module)[node.name]()
        unittest.defaultTestLoader.loadTestsFromModule(module).run(unittest.TestResult())
        loaded[root] = {k: v for k, v in sys.modules.items() if k not in baseline}
        for name in loaded[root]:
            del sys.modules[name]
        del sys.path[:2]

    def known(value, depth=0):
        """Plain data that can be copied, varied, compared and printed."""
        kind = type(value)
        if kind in plain:
            return kind not in (str, bytes) or len(value) <= 2000
        if depth > 5 or kind not in (list, tuple, set, frozenset, dict) or len(value) > 200:
            return False
        if kind is dict:
            return all(known(k, depth + 1) and known(v, depth + 1) for k, v in value.items())
        return all(known(item, depth + 1) for item in value)

    # ---- Inputs near the ones in the check --------------------------------
    def near(value, depth=0):
        kind = type(value)
        if kind is bool:
            return [not value]
        if kind is int:
            return [value + 1, value - 1, 0, 1, -value, value * 2]
        if kind is float:
            return [value + 0.5, value - 1.0, 0.0, -value, value * 2]
        if kind in (str, bytes):
            return [
                value[1:],
                value[:-1],
                value[::-1],
                value + value[:1],
                value + value,
                value.upper(),
                value.lower(),
                value[:1],
                value[:0],
            ]
        if kind in (list, tuple):
            out = [value[1:], value[:-1], value[::-1], value + value[:1], value + value]
            if depth < 2:
                for i in range(min(len(value), 3)):
                    for item in near(value[i], depth + 1)[:4]:
                        out.append(value[:i] + kind([item]) + value[i + 1 :])
            return out + [value[:1], value[:0]]
        if kind in (set, frozenset):
            items = sorted(value, key=repr)
            return [kind(items[1:]), kind(items[:-1]), kind()]
        if kind is dict:
            out = [{k: v for k, v in value.items() if k != key} for key in list(value)[:3]]
            if depth < 2:
                for key in list(value)[:3]:
                    out.extend({**value, key: item} for item in near(value[key], depth + 1)[:3])
            return out + [{}]
        return []

    def vary(call):
        args, kwargs = call
        for i, value in enumerate(args):
            for item in near(value):
                yield args[:i] + (item,) + args[i + 1 :], kwargs
        for key, value in kwargs.items():
            for item in near(value):
                yield args, {**kwargs, key: item}

    def probes(calls):
        seen, queue = set(), []

        def add(call):
            key = repr(call)
            if key not in seen and len(key) <= 2000:
                seen.add(key)
                queue.append(call)

        for call in calls:
            add(call)
        for call in calls:
            for item in vary(call):
                add(item)
        # A second change on top of the first reaches combinations. Fixed seed.
        chance = random.Random(0)
        for _ in range(LIMIT * 2):
            if len(queue) >= LIMIT or not queue:
                break
            again = list(vary(chance.choice(queue)))
            if again:
                add(chance.choice(again))
        return queue[:LIMIT]

    def traits(value):
        """Zero, negative or empty values, which a check often leaves undefined."""
        kind = type(value)
        if kind in (int, float):
            return {"zero"} if value == 0 else {"negative"} if value < 0 else set()
        if kind in plain:
            return {"empty"} if value in ("", b"") else set()
        items = [*value, *value.values()] if kind is dict else value
        return set().union(*map(traits, items)) if value else {"empty"}

    def unusual(call, calls):
        args, kwargs = call
        usual = set().union(*(traits(a) for c in calls for a in [*c[0], *c[1].values()]))
        return any(traits(a) - usual for a in [*args, *kwargs.values()])

    # ---- Run one call and compare two outcomes ----------------------------
    def outcome(root, key, call):
        """("value", result), ("raises", name) or None when not comparable."""
        args, kwargs = copy.deepcopy(call)
        sys.modules.update(loaded[root])
        sys.path.insert(0, root)
        os.chdir(root)
        if timed:
            signal.setitimer(signal.ITIMER_REAL, PER_CALL)
        try:
            result = found[root][key](*args, **kwargs)
        except Slow:
            return None
        except (MemoryError, KeyboardInterrupt):
            return None
        except BaseException as error:
            return "raises", type(error).__name__
        finally:
            if timed:
                signal.setitimer(signal.ITIMER_REAL, 0)
            sys.path.remove(root)
            for name in loaded[root]:
                sys.modules.pop(name, None)
        if result is None and repr((args, kwargs)) != repr(call):
            # An in-place function reports through its arguments.
            result = args
        return ("value", result) if known(result) else None

    def equal(left, right):
        if isinstance(left, float) or isinstance(right, float):
            try:
                return left == right or math.isclose(left, right, rel_tol=1e-9, abs_tol=1e-12) or (
                    left != left and right != right
                )
            except TypeError:
                return False
        if type(left) is type(right) and isinstance(left, (list, tuple)):
            return len(left) == len(right) and all(map(equal, left, right))
        if type(left) is type(right) and isinstance(left, dict):
            return left.keys() == right.keys() and all(equal(left[k], right[k]) for k in left)
        return left == right

    def show(result):
        text = f"raises {result[1]}" if result[0] == "raises" else f"returns {result[1]!r}"
        return text if len(text) <= 120 else text[:117] + "..."

    def written(name, call):
        args, kwargs = call
        parts = [repr(a) for a in args] + [f"{k}={v!r}" for k, v in kwargs.items()]
        return f"{name}({', '.join(parts)})"

    tried, differing, ordinary, best = 0, 0, 0, None
    quiet = io.StringIO()
    with contextlib.redirect_stdout(quiet), contextlib.redirect_stderr(quiet):
        for root in roots:
            run_check(root)
        end = time.monotonic() + BUDGET
        for key, calls in recorded.items():
            if any(key not in found[root] for root in roots):
                continue
            for call in probes(calls):
                if time.monotonic() > end:
                    break
                left, right = (outcome(root, key, call) for root in roots)
                if left is None or right is None:
                    continue
                if left[0] == right[0] == "raises":
                    continue
                # Unstable results, such as random or time, are not a difference.
                if left[0] == right[0] and equal(left[1], right[1]):
                    tried += 1
                    continue
                if any(
                    again is None or again[0] != first[0] or not equal(again[1], first[1])
                    for root, first in zip(roots, (left, right))
                    for again in [outcome(root, key, call)]
                ):
                    continue
                tried += 1
                differing += 1
                text = written(key[1], call)
                # Prefer an ordinary input, then two different answers over one
                # crash, then the shortest call.
                odd = unusual(call, calls)
                ordinary += not odd
                rank = (odd, "raises" in (left[0], right[0]), len(text))
                if len(text) <= 160 and (best is None or rank < best[0]):
                    best = rank, dict(call=text, left=show(left), right=show(right))

    example = best and dict(best[1], unusual=not ordinary)
    report = dict(tried=tried, differing=differing, example=example)
    os.write(1, (marker + json.dumps(report)).encode())
    os._exit(0)


_main()
