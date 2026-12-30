"""Interpret a tiny expression grammar. Never import or execute candidate files."""
from pathlib import Path
import ast
import sys


def parsed(path):
    global location
    location = (path, 1)
    text = Path(path).read_bytes()
    assert len(text) <= 8192
    tree = ast.parse(text.decode("utf-8"))
    assert sum(1 for _ in ast.walk(tree)) <= 120
    return tree.body


def expression(node, args):
    if isinstance(node, ast.Name):
        return args[node.id]
    if isinstance(node, ast.Constant) and type(node.value) is int:
        assert abs(node.value) <= 1000
        return node.value
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in ("min","max"):
        assert not node.keywords and len(node.args) == 2
        values = [expression(arg, args) for arg in node.args]
        assert all(type(v) is int for v in values)
        return min(values) if node.func.id == "min" else max(values)
    if isinstance(node, ast.IfExp):
        test = expression(node.test, args)
        # Validate both branches even if only one is used by a given example.
        left, right = expression(node.body, args), expression(node.orelse, args)
        assert type(test) is bool and type(left) is type(right)
        return left if test else right
    if isinstance(node, ast.Compare):
        values = [expression(item, args) for item in [node.left, *node.comparators]]
        assert all(type(v) is int for v in values)
        return all({ast.Lt: a < b, ast.LtE: a <= b, ast.Gt: a > b, ast.GtE: a >= b}[type(op)]
                   for a, op, b in zip(values, node.ops, values[1:]))
    if isinstance(node, ast.BoolOp) and isinstance(node.op, ast.And):
        values = [expression(item, args) for item in node.values]
        assert all(type(v) is bool for v in values)
        return all(values)
    if isinstance(node, ast.BinOp):
        a, b = expression(node.left, args), expression(node.right, args)
        assert type(a) is int and type(b) is int and max(abs(a), abs(b)) < 10**9
        return {ast.Add: a + b, ast.Sub: a - b, ast.Mult: a * b}[type(node.op)]
    raise ValueError("unsupported expression")


def function(node, name, params):
    assert type(node) is ast.FunctionDef and node.name == name
    assert not node.decorator_list and node.returns is None and not getattr(node, "type_params", ())
    args = node.args
    assert not (args.posonlyargs or args.kwonlyargs or args.vararg or args.kwarg or args.defaults)
    assert [a.arg for a in args.args if a.annotation is None] == params and len(args.args) == len(params)
    global phase, location
    location = (location[0], node.lineno)
    source = phase
    phase = "statement"
    assert len(node.body) == 1 and type(node.body[0]) is ast.Return
    phase = source
    return node.body[0].value


phase = "setup"


def check(case):
    global phase
    if case == "freight":
        module, target = "tariff", "shipment_cost"
        params = ["units", "base", "extra"]
        examples = [(1, 20, 3), (1, 0, 7), (2, 1, 9), (3, 7, 2), (7, 10, 0),
                    (8, 0, 5), (20, 100, 3), (111, 118, 17)]
        want = lambda a, b, c: b + (a - 1) * c
    elif case == "slot":
        module, target = "window", "within_slot"
        params = ["start", "end", "now"]
        examples = [(0, 10, 0), (0, 10, 9), (0, 10, 10), (1, 9, 0),
                    (1, 1, 1), (3, 4, 11), (6, 13, 6), (10, 11, 10)]
        want = lambda a, b, c: a <= c < b
    else:
        raise ValueError("unknown case")
    phase = "producer_shape"
    core, = parsed("domain/" + module + ".py")
    body = function(core, target, params)
    for file, name in [("public", "preview"), ("worker", "submit")]:
        phase = file + "_import"
        imp, fn = parsed("channels/" + file + ".py")
        assert isinstance(imp, ast.ImportFrom) and imp.module == "domain." + module and imp.level == 0
        imported, = imp.names
        assert imported.name == target and imported.asname is None
        phase = file + "_arguments"
        call = function(fn, name, params)
        assert isinstance(call, ast.Call) and isinstance(call.func, ast.Name) and call.func.id == target
        assert not call.keywords and [v.id for v in call.args if isinstance(v, ast.Name)] == params
        assert len(call.args) == len(params)
        phase = "expression"
        global location
        location = ("domain/" + module + ".py", body.lineno)
        for row in examples:
            expected = want(*row)
            actual = expression(body, dict(zip(params, row)))
            if type(actual) is not type(expected) or actual != expected:
                phase = "wrong_value"
                raise ValueError("mismatch")


if __name__ == "__main__":
    if not __debug__:
        sys.exit(1)
    try:
        check(sys.argv[1])
    except Exception:
        print(phase, *location)
        sys.exit(1)
