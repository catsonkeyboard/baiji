#!/usr/bin/env python3
"""Build an offline, local-only Baiji CLI release candidate from a source snapshot."""
import argparse
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target"
TOOLS = TARGET / "release-tools"
MACOS = "aarch64-apple-darwin"
LINUX = "x86_64-unknown-linux-musl"
CARGO_HOME = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
COMMON = ["--offline", "--locked"]


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def output(*args, cwd=ROOT, env=None):
    return subprocess.check_output(args, cwd=cwd, env=env, text=True).strip()


def encode(obj):
    return (json.dumps(obj, indent=2, sort_keys=True, ensure_ascii=False) + "\n").encode()


def snapshot(src, version):
    # Copy only build inputs. Cargo.lock can change only in the local workspace versions.
    files = output("git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
                   "--", "src", "crates", "tests", "benches").strip("\0").split("\0")
    inputs = [f for f in files if f.endswith((".rs", ".html")) or Path(f).name == "Cargo.toml"]
    inputs += ["Cargo.toml", "Cargo.lock", "config.sample.json", "LICENSE"]
    for name in inputs:
        path = ROOT / name
        require(path.resolve() == path and path.is_file(), f"Unexpected build input: {name}")
        (src / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, src / name)
    manifest = src / "Cargo.toml"
    old = tomllib.loads(manifest.read_text())["workspace"]["package"]["version"]
    line = f'version = "{old}"'
    require(manifest.read_text().count(line) == 1, "Check the workspace version declaration")
    manifest.write_text(manifest.read_text().replace(line, f'version = "{version}"'))
    lock = src / "Cargo.lock"
    expected = tomllib.loads(lock.read_text())
    for dep in expected["package"]:
        if "source" not in dep:
            require(dep["version"] == old, "Unexpected workspace version")
            dep["version"] = version
    subprocess.run(["cargo", "update", "--workspace", "--offline", "-q"], cwd=src, check=True)
    require(tomllib.loads(lock.read_text()) == expected, "Dependency drift in staged lockfile")
    return sha(encode({f: sha((src / f).read_bytes()) for f in sorted(inputs)}))


def audit(src, db):
    binary = TOOLS / "bin/cargo-audit"
    if not binary.is_file():
        binary = shutil.which("cargo-audit")
    require(binary and db.is_dir(), "Prepare cargo-audit and the RustSec database first")
    report = json.loads(output(binary, "audit", "--db", db, "--no-fetch", "--json",
                               "--deny", "warnings", "--file", src / "Cargo.lock", cwd=src))
    require(not report["settings"]["ignore"] and not report["vulnerabilities"]["found"]
            and not report["warnings"], "Unresolved RustSec findings")
    require(not output("git", "status", "--porcelain", cwd=db), "Modified RustSec database")
    return {"database": output("git", "rev-parse", "HEAD", cwd=db),
            "tool": output(binary, "audit", "--version"), "result": report}


def build(src, target):
    # Separate the candidate cache from normal cargo builds and remap local source paths.
    env = dict(os.environ, CARGO_TARGET_DIR=str(TARGET / "rc-build"))
    env.pop("CARGO_BUILD_TARGET", None)
    target_args = []
    if target == LINUX:
        target_args = ["--target", LINUX]
        # Native sources (notably Tree-sitter's __FILE__) do not use rustc's path maps.
        for key in ("CFLAGS_x86_64_unknown_linux_musl", "CXXFLAGS_x86_64_unknown_linux_musl"):
            flags = env.get(key, env.get(key.split("_")[0], ""))
            env[key] = (f"{flags} -ffile-prefix-map={Path.home()}=/home/builder"
                        f" -ffile-prefix-map={CARGO_HOME}=/cargo -ffile-prefix-map={ROOT}=/baiji")
        for key, tool in {
            "CC_x86_64_unknown_linux_musl": "x86_64-linux-musl-gcc",
            "CXX_x86_64_unknown_linux_musl": "x86_64-linux-musl-g++",
            "AR_x86_64_unknown_linux_musl": "x86_64-linux-musl-ar",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER": "x86_64-linux-musl-gcc",
        }.items():
            env.setdefault(key, tool)
            require(shutil.which(env[key]), f"Missing cross tool for {key}")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(
        f"--remap-path-prefix={path}={label}" for path, label in
        [(Path.home(), "/home/builder"), (CARGO_HOME, "/cargo"), (ROOT, "/baiji"), (src, "/baiji/src")])
    meta = json.loads(output("cargo", "metadata", *COMMON, "--format-version", "1",
                             "--filter-platform", target, cwd=src, env=env))
    packages = {p["id"]: p for p in meta["packages"]}
    raw = output("cargo", "build", *COMMON, *target_args, "--release", "-p", "baiji", "--bin", "baiji",
                 "--message-format=json-render-diagnostics", cwd=src, env=env)
    artifacts = [ev for ev in map(json.loads, raw.splitlines()) if ev["reason"] == "compiler-artifact"]
    binary, = [Path(ev["executable"]) for ev in artifacts
               if ev["target"]["name"] == "baiji" and ev["executable"]]
    test = ["cargo", "test", *COMMON, *target_args, "--release", "-p", "baiji",
            "--test", "preflight", "--test", "doctor", "--quiet"]
    if target == LINUX:
        test.append("--no-run")
    subprocess.run(test, cwd=src, env=env, check=True)
    ids = {e["package_id"] for e in artifacts} - set(meta["workspace_members"])
    return binary, sorted((packages[i] for i in ids), key=lambda p: (p["name"], p["version"]))


def verify_binary(binary, target, version):
    if target == MACOS:
        require(output("lipo", "-archs", binary) == "arm64", "Unexpected Mach-O architecture")
        subprocess.run(["codesign", "--verify", "--strict", binary], check=True)
        require(output(binary, "--version") == f"baiji {version}", "Binary version mismatch")
        return "macOS CLI smoke tests and local signature verification"

    # Inspect the cross-built artifact without executing it, including via binfmt.
    reader = shutil.which("x86_64-linux-musl-readelf") or shutil.which("llvm-readelf")
    require(reader, "Install the musl or LLVM readelf tool to inspect Linux artifacts")
    info = output(reader, "-W", "-h", "-l", "-d", binary, env=dict(os.environ, LC_ALL="C"))
    require(re.search(r"Machine:.*X86-64", info, re.I) and "ELF64" in info
            and re.search(r"Type:\s+(DYN|EXEC)\b", info), "Expected an x86-64 ELF executable")
    require("INTERP" not in info and "(NEEDED)" not in info, "Linux CLI needs a dynamic loader")
    require(re.search(r"GNU_STACK\s+.*\sRW\s+", info), "Check the Linux stack permissions")
    return "cross-compiled tests and static ELF checks only"


def musl_notice():
    # musl is linked from the target sysroot and does not appear in Cargo.lock.
    libdir = Path(output("rustc", "--print", "target-libdir", "--target", LINUX))
    archive = (libdir / "self-contained/libc.a").read_bytes()
    versions = set(re.findall(rb"\x00(1\.\d+\.\d+)\x00", archive))
    require(versions == {b"1.2.5"}, "Review the bundled musl version and update its copyright notice")
    notice = (ROOT / "licenses/musl-1.2.5-COPYRIGHT").read_bytes()
    require(sha(notice) == "f9bc4423732350eb0b3f7ed7e91d530298476f8fec0c6c427a1c04ade22655af",
            "Unexpected musl 1.2.5 copyright text")
    return notice


# Count Cargo compiler artifacts (including proc macros and build dependencies), not
# everything in the platform-independent lockfile. Copy notices from the verified .crate.
def notices(src, packages, files):
    locked = {(p["name"], p["version"]): p["checksum"]
              for p in tomllib.loads((src / "Cargo.lock").read_text())["package"] if "source" in p}
    inventory = []
    trees = (ROOT / "licenses/tree-sitter.txt").read_text()
    files["licenses/tree-sitter.txt"] = trees.encode()
    for pkg in packages:
        name, version = pkg["name"], pkg["version"]
        label = f"{name}-{version}"
        require(pkg["license"], f"Review license for {label}")
        registry = Path(pkg["manifest_path"]).parents[1].name
        archive = CARGO_HOME / "registry/cache" / registry / (label + ".crate")
        blob = archive.read_bytes()
        require(sha(blob) == locked[(name, version)], f"Registry archive mismatch: {label}")
        paths = []
        with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as crate:
            for entry in crate:
                rel = Path(entry.name).relative_to(label)
                if not entry.isfile() or not re.fullmatch(
                    r"(?:licen[cs]e|copying|copyright|notice[s]?|unlicense|third[-_]party)(?:[._-].*)?",
                    rel.name, re.I
                ):
                    continue
                require(".." not in rel.parts, "Invalid notice path")
                dest = f"licenses/{label}/{rel.as_posix()}"
                files[dest] = crate.extractfile(entry).read()
                paths.append(dest)
            if not any(len(Path(path).parts) == 3 for path in paths):
                # These six crates omit the root MIT license, even when a nested
                # Unicode notice is present. Check the crates.io source commit too.
                vcs = json.load(crate.extractfile(f"{label}/.cargo_vcs_info.json"))
                commit = vcs["git"]["sha1"]
                source = f"https://github.com/tree-sitter/{name}/blob/{commit}/LICENSE"
                require(f"\n{name} {version}\n{source}\n" in trees and pkg["license"] == "MIT",
                        f"Missing upstream license for {label}")
                paths.append("licenses/tree-sitter.txt")
        item = dict(name=name, version=version, license=pkg["license"], sha256=sha(blob),
                    notices=sorted(paths), source=f"https://crates.io/crates/{name}/{version}")
        if "MPL-2.0" in pkg["license"]:
            item["source_archive"] = f"sources/{label}.crate"
            files[item["source_archive"]] = blob
        inventory.append(item)
    files["dependencies.json"] = encode(inventory)
    rust = Path(output("rustc", "--print", "sysroot")) / "share/doc/rust"
    files["rust/COPYRIGHT-library.html"] = (rust / "COPYRIGHT-library.html").read_bytes()
    for license_path in (rust / "licenses").glob("*.txt"):
        files["rust/licenses/" + license_path.name] = license_path.read_bytes()


def package(files, name, folder):
    files["SHA256SUMS"] = "".join(
        f"{sha(content)}  {path}\n" for path, content in sorted(files.items())
    ).encode()
    archive = folder / f"{name}.tar.gz"
    with archive.open("xb") as stream, gzip.GzipFile(filename="", fileobj=stream, mode="wb", mtime=0) as gz:
        with tarfile.open(mode="w", fileobj=gz) as tar:
            for path, content in sorted(files.items()):
                require(str(Path.home()).encode() not in content, f"Local home path in {path}")
                info = tarfile.TarInfo(f"{name}/{path}")
                info.mode = 0o755 if path == "bin/baiji" else 0o644
                info.size = len(content)
                tar.addfile(info, io.BytesIO(content))
    # Read back the packaged bytes, with no extraction of unknown file names.
    with tarfile.open(archive, "r:gz") as tar:
        require(tar.getnames() == [f"{name}/{path}" for path in sorted(files)], "Unexpected archive members")
        for path, content in files.items():
            require(tar.extractfile(f"{name}/{path}").read() == content, f"Archive mismatch: {path}")
    return archive


def main(version, db, target, require_clean):
    require(re.fullmatch(r"\d+\.\d+\.\d+-rc\.[1-9]\d*", version), "Expected a release candidate version")
    require(f"host: {MACOS}" in output("rustc", "-vV"), "Build on Apple Silicon macOS")
    commit = output("git", "rev-parse", "HEAD")
    dirty = bool(output("git", "status", "--porcelain"))
    require(not require_clean or not dirty, "A clean checkout is required for this build")
    name = f"baiji-{version}-{target}"
    dist = TARGET / "dist"
    dist.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=TARGET, prefix="rc-") as tmp:
        folder = Path(tmp)
        src = folder / "workspace"
        inputs = snapshot(src, version)
        report = audit(src, db)
        binary, packages = build(src, target)
        verification = verify_binary(binary, target, version)
        sample = json.loads((src / "config.sample.json").read_bytes())
        require(sample.get("vendor") == "chatgpt" and sample.get("api_key") is None
                and "model_profiles" not in sample, "Check the keyless subscription example")
        files = {
            "bin/baiji": binary.read_bytes(), "config.sample.json": (src / "config.sample.json").read_bytes(),
            "LICENSE": (src / "LICENSE").read_bytes(), "README.md": (ROOT / "docs/rc-install.md").read_bytes(),
            "CHANGELOG.md": (ROOT / "CHANGELOG.md").read_bytes(),
            "Cargo.lock": (src / "Cargo.lock").read_bytes(), "audit.json": encode(report),
        }
        notices(src, packages, files)
        if target == LINUX:
            files["licenses/musl-1.2.5-COPYRIGHT"] = musl_notice()
        files["build.json"] = encode(dict(
            version=version, target=target, rustc=output("rustc", "--version"),
            base_commit=commit, dirty=dirty, inputs_sha256=inputs, verification=verification,
            external_packages=len(packages), binary_sha256=sha(files["bin/baiji"]),
        ))
        archive = package(files, name, folder)
        require(output("git", "rev-parse", "HEAD") == commit and
                (dirty or not output("git", "status", "--porcelain")), "Checkout changed during packaging")
        digest = sha(archive.read_bytes())
        # Keep each distinct build, including multiple attempts with the same RC version.
        dest = dist / digest[:16]
        dest.mkdir(exist_ok=True)
        final = dest / archive.name
        if final.exists():
            require(sha(final.read_bytes()) == digest, "Refusing to replace an existing archive")
        else:
            archive.rename(final)
        final.with_suffix(".gz.sha256").write_text(f"{digest}  {final.name}\n")
        print(final, digest, f"{len(packages)} external packages", sep="\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("--db", type=Path, default=TOOLS / "advisory-db")
    parser.add_argument("--target", choices=[MACOS, LINUX], default=MACOS)
    parser.add_argument("--require-clean", action="store_true", help="refuse uncommitted inputs")
    args = parser.parse_args()
    main(args.version, args.db.resolve(), args.target, args.require_clean)
