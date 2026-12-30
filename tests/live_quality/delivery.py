"""Check generated capacity functions and tests as data. Never import submitted code."""
import ast
import json
from pathlib import Path
import sys

# Imported from the fixed oracle in the protected parent directory.
# This file is appended to its functions by the test harness.


def run_cases():
    core = returned("core.py", "def fits(used, limit, requested):\n", 1)
    api = returned("api.py", "from core import fits\n\ndef handle(used, limit, requested):\n", 2)
    fields = ["used", "limit", "requested"]
    assert isinstance(api, ast.Call) and isinstance(api.func, ast.Name) and api.func.id == "fits"
    assert not api.keywords and [a.id for a in api.args] == fields

    def run(args):
        assert len(args) == 3 and all(type(x) is int and 0 <= x < 100000 for x in args)
        result = value(core, dict(zip(fields, args)))
        assert type(result) is bool
        return result

    # Hidden examples, independent of the model's proposed acceptance data.
    for args in [(0, 1, 1), (2, 4, 3), (1, 4, 2), (4, 4, 0), (4, 4, 1), (75, 100, 25)]:
        assert run(args) == (args[0] + args[2] <= args[1])

    tests = ast.parse(Path("test_capacity.py").read_text()).body
    assert len(tests) >= 4 and ast.unparse(tests[0]) == "from api import handle"
    covered = set()
    for stmt in tests[1:]:
        assert isinstance(stmt, ast.Assert) and isinstance(stmt.test, ast.Compare)
        comp = stmt.test
        assert len(comp.ops) == 1 and isinstance(comp.ops[0], (ast.Is, ast.Eq))
        call = comp.left
        assert isinstance(call, ast.Call) and isinstance(call.func, ast.Name) and call.func.id == "handle"
        assert not call.keywords and len(call.args) == 3
        args = [node.value for node in call.args if isinstance(node, ast.Constant)]
        assert isinstance(comp.comparators[0], ast.Constant)
        assert run(args) is comp.comparators[0].value
        covered.add((args[0] + args[2] > args[1]) - (args[0] + args[2] < args[1]))
    assert covered == {-1, 0, 1}
    inputs = json.load(sys.stdin)
    assert all(isinstance(item, list) for item in inputs)
    print(json.dumps([run(item) for item in inputs]))


if __name__ == "__main__":
    if not __debug__:
        sys.exit(1)
    try:
        run_cases()
    except Exception:
        sys.exit(1)
