# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.1] - 2026-12-14

### Changed

- Exit codes are now distinct per failure class: 1 API/processing error,
  2 usage or invalid input, 3 auth/config, 4 not found, 5 rate limited,
  6 network or timeout. Previously every failure exited with 1.
- `--timeout` on processing commands now bounds the whole command
  (submission and polling) as a deadline; a 30 s connect timeout applies.
- Completed job results include the API's `status` and `success` fields.
- I/O errors are reported as "I/O error" (code still `CACHE_ERROR`).

### Added

- Automatic retries with exponential backoff and jitter for HTTP 429
  (honouring `Retry-After`), 502/503/504 and timeouts on idempotent requests,
  and connection errors; job polling rides out transient failures until the
  deadline. `DATALAB_MAX_RETRIES` controls the retry count.
- `retry` progress event.
- JSON error objects gain `message`, `hint`, `status` and `exit_code`
  (`error` and `code` are unchanged). Usage errors are JSON on a non-TTY
  stderr with code `USAGE_ERROR`.
- `INVALID_RESPONSE` error code for responses the CLI cannot interpret.
- Mocked-HTTP and end-to-end tests.

### Fixed

- Large files are streamed for multipart submissions, presigned uploads,
  downloads and cache hashing instead of being read into memory (submissions
  previously held two copies).
- Non-JSON error bodies (e.g. gateway HTML pages) produced a decode error
  instead of an API error with the HTTP status.
- FastAPI-style `detail` error messages, including validation lists, are shown.
- Failed and timed-out jobs report the Datalab `request_id`.
- A poll response without `status`, or a submit response without
  `success`, no longer fails with an opaque JSON error.
- A blank `DATALAB_API_KEY` is treated as missing.

## [0.1.0] - 2024-01-15

### Added

- Initial release of Datalab CLI
- **Document conversion** (`convert`) - Convert PDFs, images, and documents to Markdown, HTML, JSON, or chunks
- **Structured extraction** (`extract`) - Extract data using JSON schemas with optional confidence scores
- **Document segmentation** (`segment`) - Split multi-document PDFs into logical sections
- **Form filling** (`fill`) - Fill PDF/image forms with smart field matching
- **Track changes** (`track-changes`) - Extract revisions from Word documents
- **Document creation** (`create-document`) - Generate DOCX from Markdown
- **Extraction scoring** (`extract-score`) - Score extraction results using checkpoints
- **File management** (`files`) - Upload, list, download, and delete files
- **Workflow management** (`workflows`) - Create and execute document processing pipelines
- **Cache management** (`cache`) - View stats and clear local response cache
- Local file-based caching to reduce API costs
- JSON output to stdout for piping and agent integration
- Progress streaming to stderr as JSON events
- Colored error output with suggestions on TTY
- Man page generation
- Global `--quiet` and `--verbose` flags

### Technical

- Built with Rust for performance and reliability
- Async HTTP client with reqwest and tokio
- SHA256-based cache key generation
- Automatic TTY detection for output formatting

[Unreleased]: https://github.com/dipankar/datalab-cli/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/dipankar/datalab-cli/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/dipankar/datalab-cli/releases/tag/v0.1.0
