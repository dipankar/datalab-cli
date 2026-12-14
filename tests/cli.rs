//! End-to-end tests of the `datalab` binary: output and exit-code contract.
//! A mocked API is used; no live calls are made.

use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Command, Output};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("datalab-cli-e2e-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the binary with an isolated cache dir and no inherited Datalab settings.
fn run(args: &[&str], env: &[(&str, &str)], name: &str) -> Output {
    let dir = scratch_dir(name);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_datalab"));
    cmd.args(args)
        .env_remove("DATALAB_API_KEY")
        .env_remove("DATALAB_BASE_URL")
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("HOME", &dir)
        .current_dir(&dir);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn stderr_json(out: &Output) -> Value {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let last = stderr.lines().last().unwrap_or_default();
    serde_json::from_str(last).unwrap_or_else(|e| panic!("stderr not JSON ({e}): {stderr}"))
}

#[test]
fn missing_api_key_exits_3_with_json_error() {
    let out = run(&["convert", "doc.pdf"], &[], "nokey");
    assert_eq!(out.status.code(), Some(3));
    assert!(out.stdout.is_empty());
    let err = stderr_json(&out);
    assert_eq!(err["code"], "MISSING_API_KEY");
    assert_eq!(err["exit_code"], 3);
    assert!(err["error"].is_string());
    assert!(err["hint"].as_str().unwrap().contains("DATALAB_API_KEY"));
}

#[test]
fn missing_input_file_exits_4() {
    let out = run(
        &["convert", "does-not-exist.pdf"],
        &[("DATALAB_API_KEY", "k")],
        "nofile",
    );
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(stderr_json(&out)["code"], "FILE_NOT_FOUND");
}

#[test]
fn invalid_schema_exits_2() {
    let out = run(
        &["extract", "x.pdf", "--schema", "{not json"],
        &[("DATALAB_API_KEY", "k")],
        "schema",
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(stderr_json(&out)["code"], "INVALID_INPUT");
}

#[test]
fn usage_error_exits_2_with_json_error() {
    let out = run(&["convert", "--no-such-flag"], &[], "usage");
    assert_eq!(out.status.code(), Some(2));
    let err = stderr_json(&out);
    assert_eq!(err["code"], "USAGE_ERROR");
    assert!(err["error"].as_str().unwrap().contains("--no-such-flag"));
}

#[test]
fn help_and_version_exit_0() {
    assert_eq!(run(&["--help"], &[], "help").status.code(), Some(0));
    let v = run(&["--version"], &[], "version");
    assert_eq!(v.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&v.stdout).contains(env!("CARGO_PKG_VERSION")));
}

#[tokio::test(flavor = "multi_thread")]
async fn convert_end_to_end_prints_only_json_on_stdout() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/convert"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "request_id": "e2e",
            "request_check_url": format!("{}/convert/e2e", server.uri()),
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/convert/e2e"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "complete", "success": true, "markdown": "# Done", "page_count": 1
        })))
        .mount(&server)
        .await;

    let dir = scratch_dir("e2e");
    std::fs::write(dir.join("doc.pdf"), b"%PDF-1.4 test").unwrap();
    let uri = server.uri();
    let out = tokio::task::spawn_blocking(move || {
        run(
            &["--verbose", "convert", "doc.pdf"],
            &[("DATALAB_API_KEY", "k"), ("DATALAB_BASE_URL", &uri)],
            "e2e",
        )
    })
    .await
    .unwrap();

    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).expect("stdout is one JSON document");
    assert_eq!(result["markdown"], "# Done");
    // Progress events go to stderr as JSON lines.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("\"type\":\"submit\""), "{stderr}");
    for line in stderr.lines() {
        serde_json::from_str::<Value>(line).expect("progress line is JSON");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_job_exits_1_with_json_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/convert"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "request_id": "bad",
            "request_check_url": format!("{}/convert/bad", server.uri()),
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/convert/bad"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status": "failed", "error": "corrupt"})),
        )
        .mount(&server)
        .await;

    let dir = scratch_dir("fail");
    std::fs::write(dir.join("doc.pdf"), b"%PDF-1.4 test").unwrap();
    let uri = server.uri();
    let out = tokio::task::spawn_blocking(move || {
        run(
            &["-q", "convert", "doc.pdf"],
            &[("DATALAB_API_KEY", "k"), ("DATALAB_BASE_URL", &uri)],
            "fail",
        )
    })
    .await
    .unwrap();

    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let err = stderr_json(&out);
    assert_eq!(err["code"], "PROCESSING_FAILED");
    assert!(err["error"].as_str().unwrap().contains("corrupt"));
    assert!(err["error"].as_str().unwrap().contains("bad"));
}
