# Baiji release notes

## 0.3.0 (unreleased)

The first candidate is `0.3.0-rc.1`. It targets macOS on Apple Silicon and Linux x86-64 with musl. The Linux executable has been cross-compiled and inspected. Runtime validation on Linux is pending.

### Before upgrading

- Back up the current executable, the private `~/.baiji` directory and any project settings. Stop active runs before changing versions.
- Review each project's `mcporter.json`. Baiji now starts project MCP processes only after explicit trust with `baiji --trust-mcp`. Review the configuration again after changes. Plan mode skips MCP startup.
- Run `baiji --doctor` for local readiness checks. Use `baiji --doctor --json` in scripts. These checks do not contact the model provider.
- Open project-bound sessions from their original project. If another client has written to a session, reopen it before continuing. Older sessions without a project identifier remain readable.

### Changes

- The terminal UI, CLI and desktop protocol share startup, model selection and session handling. Approval decisions apply to a single run.
- Tool output can be paged through `expand`. Session recovery pairs calls and results by ID and flags interrupted actions whose result is uncertain. Check existing side effects before retrying.
- Streaming retries clear abandoned text in the terminal UI and desktop event stream. The CLI keeps streaming to stdout and reports a reset on stderr.
- Reading an empty session list no longer creates files. An unavailable log directory produces a warning, allowing configuration diagnostics to continue.
- Provider debug output omits credentials and gateway URLs. Dependency updates preserve the timestamp format of existing sessions and project memory.

### Integration changes

Rust consumers should check the runtime, event, tool status and TUI interfaces before upgrading. The CLI remains the distribution target. For desktop clients, handle `text_reset` and use the final `completed.answer` when replacing a partial stream.

### Limits and rollback

The macOS candidate is ad hoc signed. Public distribution signing and notarization are pending. Keep both binaries in separate directories. To roll back, stop all writers, save the new data separately and switch to the previous binary. Restore an older data snapshot in isolation first. Old clients may start MCP commands without explicit trust and can remove expired memory records while reading them.
