# Baiji CLI release candidate

Check the `target` and `verification` fields in `build.json`. The Apple Silicon macOS executable has an ad hoc signature. Developer ID signing and notarization are pending. The Linux x86-64 musl candidate has passed cross-compilation and static checks only.

## Verify and try the candidate

Verify the companion SHA-256 file from its own directory with `shasum -a 256 -c <archive>.sha256` on macOS or `sha256sum -c <archive>.sha256` on Linux. Extract the archive into a new directory. On the matching target system, verify the contents from that directory.

```sh
case "$(uname -s)" in
  Darwin) shasum -a 256 -c SHA256SUMS && codesign --verify --strict bin/baiji ;;
  Linux) sha256sum -c SHA256SUMS ;;
esac
```

After verification succeeds, check the CLI.

```sh
bin/baiji --version
bin/baiji --help
bin/baiji --doctor
```

The doctor reads local settings. It returns 1 when a required setting is missing. Run `bin/baiji init` in a terminal to configure language, provider, endpoint, credentials and model without starting a chat. Press M for manual model entry, Shift+Tab to go back, S on the review screen to save, or Esc to cancel. A regular interactive launch also offers first-time setup. The sample uses the ChatGPT subscription. Install the Codex CLI and use `codex login` with ChatGPT before starting. Keep credentials in your environment or private global settings. Never include them in bug reports.

## Upgrade and rollback

1. Stop interactive sessions and desktop clients that can still write to Baiji. Back up your existing binary, private `~/.baiji` directory and any project-specific `.baiji` directories to a private location. Record the previous binary's hash.
2. Keep both versions in separate directories. Test the new binary by absolute path before changing your PATH or your desktop client's binary setting. Check `--doctor` and `--sessions` in the original project directory. A project-bound session must be resumed from that project.
3. Review each project's MCP commands and arguments before explicitly trusting them with `--trust-mcp`. Trust belongs to that project and configuration. A changed configuration requires review again.
4. To roll back, stop the new clients and preserve a separate snapshot of the new data. Point the CLI and desktop client back to the old executable and verify its hash. If a data restore is necessary, try the older snapshot in isolation first. Reconcile later messages and tool side effects before resuming work. Older versions can start project MCP commands without the newer explicit trust check.

## Contents

- `build.json` identifies the source snapshot, toolchain, architecture and executable digest. A dirty build includes local changes on top of the recorded Git commit.
- `Cargo.lock` and `audit.json` record the staged resolution and RustSec scan. An audit covers known advisories in its database at the time of the check.
- `dependencies.json` lists crates used by the CLI build, including host tools such as procedural macros. Each entry links to the license files in `licenses/`.
- Unmodified MPL-2.0 component sources are included as Cargo source archives under `sources/`. The accompanying licenses are under `licenses/`. Rust standard library notices are under `rust/`.
- The Linux archive also includes the copyright notice for the musl C library under `licenses/`.
- `LICENSE` covers Baiji itself. `config.sample.json` is an example, separate from your live configuration.
