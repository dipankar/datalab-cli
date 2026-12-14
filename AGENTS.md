# AGENTS.md

Guidance for coding agents (and people) working in this repository. Read [CONTRIBUTING.md](CONTRIBUTING.md) too.

datalab-cli is an unofficial Rust CLI (binary `datalab`) for the Datalab document API: convert, extract, segment, fill, track changes, create documents, plus `files`, `workflows` and a local response cache.

## Commands

These match `.github/workflows/ci.yml`:

```sh
cargo build
cargo test                          # unit tests + tests/cli.rs and tests/client_http.rs (wiremock, no network)
cargo fmt --check                   # rustfmt.toml: max_width = 100
cargo clippy -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
```

CI runs the tests on Linux, macOS and Windows. `Cargo.lock` is not committed yet (#7).

Docs site: `cd documentation && pip install -r requirements.txt && mkdocs serve`.

## Layout

- `src/main.rs`: clap `Cli`, the `Commands` enum, help text, usage-error handling.
- `src/lib.rs`: library exports (the binary is a thin wrapper).
- `src/commands/`: one module per command (`convert`, `extract` incl. `extract-score`, `segment`, `fill`, `track_changes`, `create_document`, `files`, `workflows`, `cache`).
- `src/client.rs`: HTTP client: retries with backoff, submit-then-poll, presigned uploads/downloads.
- `src/error.rs`: `DatalabError`, exit codes, the JSON error object.
- `src/output.rs`: progress events (JSON lines on stderr) and error printing.
- `src/cache.rs`: response cache under the user cache directory.
- `build.rs`: generates man pages from a separate, simplified copy of the CLI (see #6).
- `tests/`: end-to-end and HTTP tests against `wiremock`.
- `documentation/`: MkDocs site.

## Conventions

- Results are JSON on stdout. Progress events are JSON lines on stderr (TTY only unless `--verbose`).
- Exit codes: `0` ok, `1` API/processing error, `2` usage, `3` auth/config, `4` not found, `5` rate limited, `6` network/timeout. They are documented in `documentation/docs/reference/exit-codes.md`; keep them in step.
- Known deviation from the shared CLI contract: errors on stderr use a flat shape, `{"error", "code", "message", "hint", "status", "exit_code"}`, not the nested `{"error": {"code", "message", "hint"}}`. Errors are coloured text when stderr is a terminal. Don't change the shape in passing; it's being decided in https://github.com/dipankar/.github/discussions/3 (#3).
- Non-idempotent requests (job submissions) are not retried after a 502/503/504 or a timeout, so a document is never processed twice; only 429 and connection failures are retried for them (`send` in `src/client.rs`). Keep that property.
- Auth is `DATALAB_API_KEY` only for now (#2). Never commit keys. Tests must not call the real API.
- User-facing changes get a CHANGELOG.md entry.

## What not to touch

- The version in `Cargo.toml`, released sections of `CHANGELOG.md` and `.github/workflows/release.yml`: releases are done by the maintainer.
- The error JSON field names (`error`, `code` are documented as stable) until the RFC above is settled.

## Picking work

Open issues labelled [`agent-ready`](https://github.com/dipankar/datalab-cli/issues?q=is%3Aissue+is%3Aopen+label%3Aagent-ready) name the files involved and say what "done" means. All work is on the roadmap board: https://github.com/users/dipankar/projects/4. Comment on the issue to claim it before starting. The shared guide is https://github.com/dipankar/.github/blob/main/CONTRIBUTING.md.
