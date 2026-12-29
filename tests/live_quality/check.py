"""Check a restricted expression grammar without importing or executing the submitted files."""
import ast
from pathlib import Path
import sys


def returned(file, header, count):
    text = Path(file).read_text()
    assert len(text) < 4096 and text.startswith(header)
    module = ast.parse(text)
    assert len(module.body) == count and isinstance(module.body[-1], ast.FunctionDef)
    fn = module.body[-1]
    assert len(fn.body) == 1 and isinstance(fn.body[0], ast.Return)
    return fn.body[0].value


def value(node, args):
    if isinstance(node, ast.Name):
        return args[node.id]
    if isinstance(node, ast.Constant) and type(node.value) is int:
        assert abs(node.value) < 10000
        return node.value
    if isinstance(node, ast.BinOp):
        a, b = value(node.left, args), value(node.right, args)
        assert type(a) is int and type(b) is int and max(abs(a), abs(b)) < 10**9
        return {ast.Add: a + b, ast.Sub: a - b, ast.Mult: a * b}[type(node.op)]
    if isinstance(node, ast.Compare) and len(node.ops) == 1:
        a, b = value(node.left, args), value(node.comparators[0], args)
        return {ast.Lt: a < b, ast.LtE: a <= b, ast.Gt: a > b, ast.GtE: a >= b}[type(node.ops[0])]
    raise ValueError("unsupported expression")


def check():
    if sys.argv[1] == "capacity":
        fn, params = "fits", ["used", "limit", "requested"]
        cases = [(0, 1, 1), (2, 4, 3), (1, 4, 2), (4, 4, 0), (4, 4, 1), (75, 100, 25)]
    else:
        fn, params = "subtotal", ["units", "price", "discount"]
        cases = [(1, 1, 0), (4, 6, 3), (5, 1, 5), (0, 15, 0), (21, 10, 7), (2, 10, 4)]
    core = returned("core.py", f"def {fn}({', '.join(params)}):\n", 1)
    api = returned("api.py", f"from core import {fn}\n\ndef handle({', '.join(params)}):\n", 2)
    assert isinstance(api, ast.Call) and isinstance(api.func, ast.Name) and api.func.id == fn
    assert not api.keywords and [a.id for a in api.args] == params
    for a, b, c in cases:
        case = (a, b, c)
        supplied = dict(zip(params, case))
        want = a + c <= b if fn == "fits" else a * b - c
        direct = value(core, supplied)
        assert type(direct) is type(want) and direct == want
        actual = value(core, dict(zip(params, (value(arg, supplied) for arg in api.args))))
        assert type(actual) is type(want) and actual == want


if __name__ == "__main__":
    if not __debug__:
        sys.exit(1)
    try:
        check()
    except Exception:
        sys.exit(1)
