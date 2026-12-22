# datalab-cli

A command-line interface to the Datalab document API that converts PDFs, images and office documents to Markdown, HTML or JSON, extracts structured data, and fills forms, with JSON output for AI agents and scripts.

Unofficial. Not affiliated with or endorsed by Datalab.

[![crates.io](https://img.shields.io/crates/v/datalab-cli.svg)](https://crates.io/crates/datalab-cli)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

## Why

- **Document commands**: `convert`, `extract`, `extract-score`, `segment`, `fill`, `track-changes`, `create-document`, plus `files`, `workflows` and `cache`.
- **Structured extraction**: pull fields defined by a JSON schema, optionally with confidence scores.
- **Local cache**: results are cached on disk, so repeating a request does not call the API again.
- **Agent-friendly**: results as JSON on stdout, progress events as JSON on stderr.

## Install

```bash
# From crates.io (installs the `datalab` binary)
cargo install datalab-cli

# Latest from GitHub
cargo install --git https://github.com/dipankar/datalab-cli
```

Build from source:

```bash
git clone https://github.com/dipankar/datalab-cli
cd datalab-cli
cargo build --release
# binary: target/release/datalab
```

## Quick start

```bash
# API key from https://www.datalab.to/app/keys
export DATALAB_API_KEY="your-api-key"

# Convert a document; the result is printed as JSON
datalab convert document.pdf
```

## Usage

### Convert documents

```bash
# Convert to markdown (default)
datalab convert document.pdf

# Convert to HTML
datalab convert document.pdf --output-format html

# High-quality mode for complex documents
datalab convert report.pdf --mode accurate

# Convert specific pages
datalab convert book.pdf --page-range "0-10"

# Save to file
datalab convert document.pdf --output result.json
```

### Extract structured data

```bash
# Extract with inline schema
datalab extract invoice.pdf --schema '{
  "fields": [
    {"name": "total", "type": "number"},
    {"name": "date", "type": "string"}
  ]
}'

# Extract with schema file
datalab extract invoice.pdf --schema schema.json

# Include confidence scores
datalab extract invoice.pdf --schema schema.json --include-scores
```

### Fill forms

```bash
# Fill a form
datalab fill application.pdf \
  --fields '{"name": "John Doe", "email": "john@example.com"}' \
  --output filled.pdf
```

### File management

```bash
# Upload a file
datalab files upload document.pdf

# List files
datalab files list

# Download a file
datalab files download file_abc123 --output downloaded.pdf
```

### Cache management

```bash
# View cache stats
datalab cache stats

# Clear old entries
datalab cache clear --older-than 7
```

### Output format

All commands output JSON to **stdout** for easy piping:

```bash
# Pipe to jq
datalab convert document.pdf | jq '.content'

# Save to file
datalab convert document.pdf > result.json
```

Progress events stream to **stderr** as JSON:

```json
{"type":"start","operation":"convert","file":"document.pdf"}
{"type":"poll","status":"processing","elapsed_secs":1.2}
{"type":"complete","elapsed_secs":3.4}
```

Use `--quiet` to suppress progress, `--verbose` to force it.

Processing commands submit a job and poll it until it completes; `--timeout`
(default 300 s) bounds the whole command. Transient failures (HTTP 429,
502/503/504 on safe requests, connection errors) are retried with backoff, and
files are streamed rather than loaded into memory.

### Errors and exit codes

When stderr is not a terminal, errors are a single JSON object:

```json
{"error":"File not found: doc.pdf","code":"FILE_NOT_FOUND","message":"File not found: doc.pdf","hint":"...","exit_code":4}
```

| Exit code | Meaning |
|-----------|---------|
| 0 | Success |
| 1 | API or processing error |
| 2 | Usage error or invalid input |
| 3 | Missing/invalid API key (HTTP 401/403) |
| 4 | Not found (local file or HTTP 404) |
| 5 | Rate limited after retries |
| 6 | Network error or timeout |

### Environment variables

| Variable | Required | Description |
|----------|----------|-------------|
| `DATALAB_API_KEY` | Yes | Your API key |
| `DATALAB_BASE_URL` | No | Custom API endpoint (for on-prem) |
| `DATALAB_MAX_RETRIES` | No | Retries for transient failures (default 3, `0` disables) |
| `NO_COLOR` | No | Disable colored output |

### Caching

Results are cached locally in `~/.cache/datalab/`:

```bash
# First run: calls API
datalab convert document.pdf

# Second run: served from the cache
datalab convert document.pdf

# Bypass cache
datalab convert document.pdf --skip-cache
```

## Documentation

Full documentation (commands, concepts, tutorials, reference) is in [`documentation/docs/`](documentation/docs/). Preview it locally:

```bash
cd documentation
pip install -r requirements.txt
mkdocs serve
```

Datalab's own API documentation is at [documentation.datalab.to](https://documentation.datalab.to/).

To contribute, see [CONTRIBUTING.md](CONTRIBUTING.md).

## Releasing

1. Move the `[Unreleased]` entries in `CHANGELOG.md` into a new `## [X.Y.Z] - YYYY-MM-DD` section.
2. Tag the release and push the tag: `git tag vX.Y.Z && git push origin vX.Y.Z`.
3. The release workflow builds the binaries and uses that CHANGELOG section as the GitHub Release notes. If the section is missing, the release job fails and the crates.io publish does not run.

## License

MIT. See [LICENSE](LICENSE).
