"""Opt-in end-to-end verification with real, isolated projects and a loopback model.

Run python3 -B scripts/verify_projects.py after building the release binary.
Maven dependencies and pytest must already be available locally.
"""
import argparse
import asyncio
import json
import os
from pathlib import Path
import shlex
import subprocess
import tempfile

from stability import BINARY, Fixture, delta, frame, response


def put(root, path, text):
    file = root / path
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(text, encoding="utf-8")


def rust(root):
    put(root, "Cargo.toml", '[workspace]\nmembers = ["modules/core", "other"]\nresolver = "2"\n')
    for name in ("modules/core", "other"):
        put(root, name + "/Cargo.toml",
            f'[package]\nname = "fixture_{Path(name).name}"\nversion = "0.1.0"\nedition = "2021"\n')
        put(root, name + "/src/lib.rs", 'compile_error!("unselected module");\n')
    return "modules/core/src/lib.rs", """pub fn answer() -> i32 {
    42
}

#[test]
fn checks_answer() {
    assert_eq!(answer(), 42);
    std::fs::write("passed", "ok").unwrap();
}
""", ["cargo fmt", "cargo check", "cargo clippy", "cargo test"]


def node(root):
    put(root, "package.json", '{"private":true,"workspaces":["modules/*"]}')
    put(root, "modules/core/package.json",
        '{"name":"core","scripts":{"build":"node --check calc.js","test":"node --test"}}')
    put(root, "modules/other/package.json",
        '{"name":"other","scripts":{"test":"node nonexistent.js"}}')
    put(root, "modules/core/test/calc.test.js", """
const assert = require('node:assert/strict');
require('node:test')('answer', () => {
  assert.equal(require('../calc'), 42);
  require('node:fs').writeFileSync('passed', 'ok');
});
""")
    return "modules/core/calc.js", "module.exports = 42;\n", ["npm run build", "npm run test"]


def python(root):
    for name in ("core", "other"):
        put(root, f"modules/{name}/pyproject.toml", "[tool.pytest.ini_options]\n")
    put(root, "modules/other/test_other.py", "def test_other(): assert False\n")
    put(root, "modules/core/test_calc.py", """
from pathlib import Path
from calc import answer

def test_answer():
    assert answer() == 42
    Path('passed').write_text('ok')
""")
    return "modules/core/calc.py", "def answer():\n    return 42\n", ["python3 -m pytest"]


def java(root):
    header = """<project xmlns="http://maven.apache.org/POM/4.0.0">
<modelVersion>4.0.0</modelVersion><groupId>local.fixture</groupId><version>1</version>"""
    put(root, "pom.xml", header + """<artifactId>root</artifactId><packaging>pom</packaging>
<modules><module>modules/core</module><module>modules/other</module></modules></project>""")
    put(root, "modules/other/pom.xml", header + "<artifactId>other</artifactId></project>")
    put(root, "modules/other/src/main/java/Other.java", "invalid if selected")
    put(root, "modules/core/pom.xml", header + """
<artifactId>core</artifactId><properties><maven.compiler.release>17</maven.compiler.release></properties>
<dependencies><dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId>
<version>5.12.2</version><scope>test</scope></dependency></dependencies>
<build><plugins>
<plugin><artifactId>maven-resources-plugin</artifactId><version>3.3.1</version></plugin>
<plugin><artifactId>maven-compiler-plugin</artifactId><version>3.13.0</version></plugin>
<plugin><artifactId>maven-surefire-plugin</artifactId><version>3.5.4</version></plugin>
</plugins></build></project>""")
    put(root, "modules/core/src/test/java/CalcTest.java", """
import java.nio.file.*;
import org.junit.jupiter.api.*;
class CalcTest {
    @Test void answer() throws Exception {
        Assertions.assertEquals(42, Calc.answer());
        Files.writeString(Path.of("passed"), "ok");
    }
}
""")
    return "modules/core/src/main/java/Calc.java", \
        "class Calc { static int answer() { return 42; } }\n", ["mvn -B -pl"]


def gradle(root):
    # The distribution supplies JUnit 4 and Hamcrest. No repositories,
    # wrapper download, user init scripts or resident daemon are needed.
    put(root, "settings.gradle", "include 'modules:core', 'modules:other'\n")
    put(root, "build.gradle", "")
    put(root, "modules/other/build.gradle", "plugins { id 'java' }\n")
    put(root, "modules/other/src/main/java/Other.java", "invalid if selected")
    put(root, "modules/core/build.gradle", """
plugins { id 'java' }
dependencies {
    testImplementation fileTree(dir: new File(gradle.gradleHomeDir, 'lib'),
        includes: ['junit-4*.jar', 'hamcrest-core-*.jar'])
}
""")
    put(root, "modules/core/src/test/java/CalcTest.java", """
import java.nio.file.*;
import org.junit.Test;
import static org.junit.Assert.assertEquals;
public class CalcTest {
    @Test public void answer() throws Exception {
        assertEquals(42, Calc.answer());
        Files.writeString(Path.of("passed"), "ok");
    }
}
""")
    return ("modules/core/src/main/java/Calc.java",
            "class Calc { static int answer() { return 42; } }\n", ["./gradlew ':modules:core:test'"])


class Project(Fixture):
    async def reply(self, key, reader, writer):
        assert key == "work"
        item = dict(index=0, id="write1", type="function",
                    function=dict(name="write", arguments=json.dumps(self.change)))
        writer.write(response(frame({"tool_calls": [item]}) + frame({}, "tool_calls") +
                              b"data: [DONE]\n\n"))

    def tool_step(self, message):
        assert message["tool_call_id"] == "write1"
        return response(delta("finished") + b"data: [DONE]\n\n")

    async def check(self, kind, gradle_binary=None):
        path, text, commands = kind(self.work)
        if kind is gradle:
            put(self.work, "gradlew", "#!/bin/sh\nexec " + shlex.quote(str(gradle_binary)) +
                ' --offline --no-daemon --no-watch-fs --max-workers=2 "$@"\n')
            (self.work / "gradlew").chmod(0o700)
        self.change = dict(path=path, content=text)
        put(self.work, path, "original\n")
        cfg = self.data / "config.json"
        config = json.loads(cfg.read_text())
        config["policy"].update(require_confirmation_tools=["bash", "write"], bash_timeout_secs=120)
        cfg.write_text(json.dumps(config))
        env = dict(HOME=str(self.home), PATH=os.environ["PATH"], NO_PROXY="*", no_proxy="*",
                   BAIJI_AGENTS_MD="off", BAIJI_SKILLS="off", BAIJI_WEB="off", BAIJI_HOOKS="off",
                   npm_config_offline="true", CARGO_NET_OFFLINE="true")
        if kind is rust:
            sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
            env["PATH"] = str(Path(sysroot) / "bin") + os.pathsep + env["PATH"]
        elif kind is python and subprocess.call(
                ["python3", "-c", "import pytest"], stderr=subprocess.DEVNULL):
            venv = self.home / "test-env"
            subprocess.run(["uv", "--offline", "venv", "--quiet", str(venv)], check=True)
            subprocess.run(["uv", "--offline", "pip", "install", "--quiet", "--python",
                            str(venv / "bin/python"), "pytest"], check=True)
            env["PATH"] = str(venv / "bin") + os.pathsep + env["PATH"]
        elif kind is gradle:
            env["GRADLE_USER_HOME"] = str(self.home / ".gradle")
            if "JAVA_HOME" in os.environ:
                env["JAVA_HOME"] = os.environ["JAVA_HOME"]
        elif kind is java:
            put(self.home, "settings.xml", "<settings><offline>true</offline></settings>")
            if "JAVA_HOME" in os.environ:
                env["JAVA_HOME"] = os.environ["JAVA_HOME"]
            env["MAVEN_ARGS"] = f"-o -s {self.home}/settings.xml -Dmaven.repo.local={Path.home()}/.m2/repository"
        proc = await asyncio.create_subprocess_exec(
            self.binary, "-e", "work", "--verify", "--yes", cwd=self.work, env=env,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        try:
            out, err = await asyncio.wait_for(proc.communicate(), 180)
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()
        log = err.decode(errors="replace")
        assert proc.returncode == 0 and b"finished" in out, log[-2400:]
        steps = [s for s in log.splitlines() if s.startswith("[verify]")]
        assert len(steps) == len(commands), steps
        target = ":modules:core:test" if kind is gradle else "modules/core"
        for expected, step in zip(commands, steps):
            assert expected in step and target in step and "other" not in step, step
        assert (self.work / "modules/core/passed").read_text() == "ok"
        assert not (self.work / "modules/other/target").exists()
        assert not (self.work / "modules/other/build").exists()
        if kind is gradle:
            assert (self.work / "modules/core/build/test-results/test/TEST-CalcTest.xml").is_file()
        print(kind.__name__, "passed", *steps, sep="\n  ")


async def main():
    if not __debug__ or not BINARY.is_file() or os.name != "posix":
        raise SystemExit("Requires unoptimized Python on Unix and a release build")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gradle", type=Path, help="also test with this local Gradle executable (8.13 with JUnit 4)")
    args = parser.parse_args()
    kinds = [rust, node, python, java]
    if args.gradle:
        args.gradle = args.gradle.resolve()
        if not args.gradle.is_file() or not os.access(args.gradle, os.X_OK):
            parser.error("provide a local Gradle executable")
        kinds.append(gradle)
    for kind in kinds:
        with tempfile.TemporaryDirectory(prefix="baiji-project-") as folder:
            fx = Project(Path(folder))
            async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
                fx.configure(server.sockets[0].getsockname()[1])
                await fx.check(kind, args.gradle)


if __name__ == "__main__":
    asyncio.run(main())
