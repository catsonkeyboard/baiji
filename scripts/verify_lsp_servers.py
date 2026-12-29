#!/usr/bin/env python3
"""Opt-in acceptance with four locally installed servers on synthetic projects."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

CASES = {
    "rust": (
        "src/lib.rs",
        "pub fn double(x: i32) -> i32 { x * 2 }\npub fn test() -> i32 { double(7) }\n",
        'pub fn bad() -> i32 { "wrong" }\n',
        {"Cargo.toml": '[package]\nname="demo"\nversion="0.1.0"\nedition="2021"\n'},
    ),
    "java": (
        "Demo.java",
        "class Demo { static int twice(int x) { return x * 2; }\nint test() { return twice(7); } }\n",
        'class Demo { int bad() { return "wrong"; } }\n',
        {},
    ),
    "typescript": (
        "demo.ts",
        "function twice(x: number) { return x * 2; }\nconst answer = twice(7);\n",
        'const bad: number = "wrong";\n',
        {"tsconfig.json": '{"compilerOptions":{"strict":true,"noEmit":true}}'},
    ),
    "python": (
        "demo.py",
        "def twice(x):\n    return x * 2\nanswer = twice(7)\n",
        "def bad(:\n    pass\n",
        {},
    ),
}


def check(binary, lang):
    name, source, broken, files = CASES[lang]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        home, project = root / "home", root / "project"
        (home / ".baiji").mkdir(parents=True)
        project.mkdir()
        env = dict(
            HOME=str(home),
            TMPDIR=str(root),
            PATH=os.environ["PATH"],
            RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
            CARGO_HOME=str(home / ".cargo"),
            CARGO_NET_OFFLINE="true",
            LANG="en_US.UTF-8",
        )
        (home / ".baiji/config.json").write_text(
            json.dumps({"lsp": {"diagnostics_wait_ms": 12000, "timeout_secs": 60}})
        )
        for path, content in files.items():
            (project / path).write_text(content)
        path = project / name
        path.parent.mkdir(exist_ok=True)
        path.write_text(source)

        def run(*args):
            result = subprocess.run(
                [binary, "lsp", *args, "--json"],
                cwd=project,
                env=env,
                capture_output=True,
                timeout=135,
            )
            assert result.returncode == 0, (
                lang,
                args,
                result.stdout[:300],
                result.stderr[:200],
            )
            return json.loads(result.stdout)

        status = next(row for row in run("status") if row["language"] == lang)
        assert status["installed"], status
        row = source.splitlines()[-1]
        column = row.index("double" if lang == "rust" else "twice") + 1
        target = f"{name}:{len(source.splitlines())}:{column}"
        definition = run("definition", target)
        print(
            lang,
            status["server"],
            "definition",
            definition["locations"][:1],
            flush=True,
        )
        if lang == "typescript":
            (project / "types.ts").write_text("export class Receipt { total = 1; }\n")
            path.write_text(
                'import { Receipt } from "./types";\n'
                "function read(r: Receipt) { return r.total; }\n"
                "const item = new Receipt();\n"
                "const result = read(item);\n"
            )

            def lookup(action, line, symbol):
                text = path.read_text().splitlines()[line - 1]
                return run(action, f"{name}:{line}:{text.index(symbol) + 1}")

            for action, symbol in [("definition", "Receipt"), ("type", "item")]:
                rows = lookup(action, 3, symbol)["locations"]
                assert any(r["path"] == "types.ts" and r["line"] == 1 for r in rows), (
                    action,
                    rows,
                )
            refs = lookup("references", 4, "item")["locations"]
            assert {r["line"] for r in refs} == {3, 4}, refs
            assert "Receipt" in lookup("hover", 4, "item")["text"]
            assert "Receipt" in lookup("signature", 4, "item")["text"]
            print(
                "TypeScript cross-file definition, type, references, hover and signature passed",
                flush=True,
            )
        path.write_text(broken)
        report = run("diagnostics", name)
        messages = [
            d["message"][:125]
            for d in report["diagnostics"]
            if d["severity"] == "error"
        ]
        print(
            lang,
            "pending",
            report["pending"],
            "errors",
            messages[:2],
            "source",
            [d["source"] for d in report["diagnostics"][:2]],
            flush=True,
        )
        assert any(
            loc["line"] == 1 and loc["path"] == name for loc in definition["locations"]
        ), lang
        assert messages and not report["pending"], lang


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/baiji"))
    parser.add_argument("--language", choices=CASES)
    args = parser.parse_args()
    failures = []
    for language in ([args.language] if args.language else CASES):
        try:
            check(args.binary.resolve(), language)
        except AssertionError as e:
            print("Failed", language, e)
            failures.append(language)
    if failures:
        raise SystemExit(f"Failed servers: {failures}")
