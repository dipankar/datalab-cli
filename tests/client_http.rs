//! Client behaviour against a mocked Datalab API (no live calls).

use datalab_cli::client::{input_form, PollPolicy, RetryPolicy};
use datalab_cli::{DatalabClient, DatalabError, Progress};
use reqwest::multipart::Form;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer, timeout_secs: u64, max_retries: u32) -> DatalabClient {
    DatalabClient::with_config("test-key", server.uri(), Some(timeout_secs))
        .unwrap()
        .with_retry_policy(RetryPolicy {
            max_retries,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
        })
        .with_poll_policy(PollPolicy {
            initial_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(50),
            multiplier: 1.5,
        })
}

fn quiet() -> Progress {
    Progress::new(true, false)
}

fn empty_form() -> datalab_cli::Result<Form> {
    Ok(Form::new().text("mode", "fast"))
}

async fn mount_submit(server: &MockServer, endpoint: &str, request_id: &str) {
    Mock::given(method("POST"))
        .and(path(format!("/{endpoint}")))
        .and(header_exists("x-api-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true,
            "error": null,
            "request_id": request_id,
            "request_check_url": format!("{}/{endpoint}/{request_id}", server.uri()),
        })))
        .mount(server)
        .await;
}

async fn requests_to(server: &MockServer, method_name: &str, p: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == method_name && r.url.path() == p)
        .count()
}

#[tokio::test]
async fn polls_until_complete_and_returns_full_result() {
    let server = MockServer::start().await;
    mount_submit(&server, "convert", "req1").await;
    Mock::given(method("GET"))
        .and(path("/convert/req1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "processing"})))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/convert/req1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "complete", "success": true, "markdown": "# Hi"
        })))
        .with_priority(2)
        .mount(&server)
        .await;

    let result = client(&server, 10, 0)
        .submit_and_poll("convert", empty_form, &quiet())
        .await
        .unwrap();

    assert_eq!(result["markdown"], "# Hi");
    assert_eq!(result["status"], "complete");
    assert_eq!(requests_to(&server, "GET", "/convert/req1").await, 3);
}

#[tokio::test]
async fn failed_job_is_reported_with_request_id() {
    let server = MockServer::start().await;
    mount_submit(&server, "convert", "req2").await;
    Mock::given(method("GET"))
        .and(path("/convert/req2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "failed", "error": "Could not parse PDF"
        })))
        .mount(&server)
        .await;

    let err = client(&server, 10, 0)
        .submit_and_poll("convert", empty_form, &quiet())
        .await
        .unwrap_err();

    match &err {
        DatalabError::ProcessingFailed(msg) => {
            assert!(msg.contains("Could not parse PDF"), "{msg}");
            assert!(msg.contains("req2"), "{msg}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(err.exit_code(), 1);
}

#[tokio::test]
async fn complete_with_success_false_is_a_failure() {
    let server = MockServer::start().await;
    mount_submit(&server, "extract", "req3").await;
    Mock::given(method("GET"))
        .and(path("/extract/req3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "complete", "success": false, "error": "Schema invalid"
        })))
        .mount(&server)
        .await;

    let err = client(&server, 10, 0)
        .submit_and_poll("extract", empty_form, &quiet())
        .await
        .unwrap_err();
    assert!(matches!(err, DatalabError::ProcessingFailed(ref m) if m.contains("Schema invalid")));
}

#[tokio::test]
async fn submit_success_false_is_a_failure() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/convert"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"success": false, "error": "Unsupported file type"})),
        )
        .mount(&server)
        .await;

    let err = client(&server, 10, 0)
        .submit_and_poll("convert", empty_form, &quiet())
        .await
        .unwrap_err();
    assert!(matches!(err, DatalabError::ProcessingFailed(ref m) if m.contains("Unsupported")));
}

#[tokio::test]
async fn poll_stops_at_deadline_with_timeout_error() {
    let server = MockServer::start().await;
    mount_submit(&server, "convert", "slow").await;
    Mock::given(method("GET"))
        .and(path("/convert/slow"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "processing"})))
        .mount(&server)
        .await;

    let started = std::time::Instant::now();
    let err = client(&server, 1, 0)
        .submit_and_poll("convert", empty_form, &quiet())
        .await
        .unwrap_err();

    assert!(started.elapsed() < Duration::from_secs(3));
    match &err {
        DatalabError::Timeout {
            seconds,
            request_id,
        } => {
            assert_eq!(*seconds, 1);
            assert_eq!(request_id.as_deref(), Some("slow"));
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(err.exit_code(), 6);
}

#[tokio::test]
async fn transient_poll_errors_are_retried() {
    let server = MockServer::start().await;
    mount_submit(&server, "convert", "flaky").await;
    Mock::given(method("GET"))
        .and(path("/convert/flaky"))
        .respond_with(ResponseTemplate::new(502).set_body_string("<html>Bad gateway</html>"))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/convert/flaky"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status": "complete", "success": true})),
        )
        .with_priority(2)
        .mount(&server)
        .await;

    // max_retries = 0 still lets polling ride out transient errors until the deadline.
    let result = client(&server, 10, 0)
        .submit_and_poll("convert", empty_form, &quiet())
        .await
        .unwrap();
    assert_eq!(result["success"], true);
}

#[tokio::test]
async fn submit_retries_429_honouring_retry_after() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/convert"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    mount_submit(&server, "convert", "rl").await;
    Mock::given(method("GET"))
        .and(path("/convert/rl"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status": "complete", "success": true})),
        )
        .mount(&server)
        .await;

    client(&server, 10, 2)
        .submit_and_poll("convert", empty_form, &quiet())
        .await
        .unwrap();
    assert_eq!(requests_to(&server, "POST", "/convert").await, 2);
}

#[tokio::test]
async fn submit_is_not_retried_on_503() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/convert"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({"detail": "Overloaded"})))
        .mount(&server)
        .await;

    let err = client(&server, 10, 3)
        .submit_and_poll("convert", empty_form, &quiet())
        .await
        .unwrap_err();
    assert!(
        matches!(err, DatalabError::ApiError { status: 503, ref message } if message == "Overloaded")
    );
    assert_eq!(requests_to(&server, "POST", "/convert").await, 1);
}

#[tokio::test]
async fn get_retries_503_then_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/files"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
        .with_priority(2)
        .mount(&server)
        .await;

    let body = client(&server, 10, 3).get("files").await.unwrap();
    assert_eq!(body, json!({"files": []}));
    assert_eq!(requests_to(&server, "GET", "/files").await, 3);
}

#[tokio::test]
async fn rate_limit_exhausted_maps_to_exit_5() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/files"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .mount(&server)
        .await;

    let err = client(&server, 10, 1).get("files").await.unwrap_err();
    assert!(matches!(
        err,
        DatalabError::RateLimited {
            retry_after: Some(0)
        }
    ));
    assert_eq!(err.exit_code(), 5);
    assert_eq!(requests_to(&server, "GET", "/files").await, 2);
}

#[tokio::test]
async fn http_errors_map_to_exit_codes_and_messages() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/files/nope"))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"detail": "File not found"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/workflows/workflows"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"detail": "Not authenticated"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/html"))
        .respond_with(ResponseTemplate::new(500).set_body_string("<html>oops</html>"))
        .mount(&server)
        .await;

    let c = client(&server, 10, 0);
    let not_found = c.get("files/nope").await.unwrap_err();
    assert_eq!(not_found.exit_code(), 4);
    assert!(not_found.to_string().contains("File not found"));

    let unauthorized = c.get("workflows/workflows").await.unwrap_err();
    assert_eq!(unauthorized.exit_code(), 3);
    let json: serde_json::Value = serde_json::from_str(&unauthorized.to_json()).unwrap();
    assert_eq!(json["code"], "API_ERROR");
    assert_eq!(json["status"], 401);
    assert_eq!(json["exit_code"], 3);
    assert!(json["hint"].is_string());

    let html = c.get("html").await.unwrap_err();
    assert!(
        matches!(html, DatalabError::ApiError { status: 500, ref message } if message.contains("oops"))
    );
}

#[tokio::test]
async fn connection_refused_is_a_network_error() {
    // Bind then drop a listener to get a port with nothing behind it.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let c = DatalabClient::with_config("k", format!("http://127.0.0.1:{port}"), Some(5))
        .unwrap()
        .with_retry_policy(RetryPolicy {
            max_retries: 1,
            base_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(5),
        });
    let err = c.get("files").await.unwrap_err();
    assert!(matches!(err, DatalabError::NetworkError(_)), "{err:?}");
    assert_eq!(err.exit_code(), 6);
}

fn temp_file(name: &str, bytes: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("datalab-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

#[tokio::test]
async fn file_is_streamed_in_multipart_and_resent_on_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/convert"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    mount_submit(&server, "convert", "big").await;
    Mock::given(method("GET"))
        .and(path("/convert/big"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"status": "complete", "success": true})),
        )
        .mount(&server)
        .await;

    let mut content = vec![b'x'; 2 * 1024 * 1024];
    content.extend_from_slice(b"END-MARKER");
    let file = temp_file("big.pdf", &content);

    let make_form = || input_form(Some(file.as_path()), "unused");
    client(&server, 10, 1)
        .submit_and_poll("convert", make_form, &quiet())
        .await
        .unwrap();

    let posts: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "POST")
        .collect();
    assert_eq!(posts.len(), 2);
    for req in posts {
        assert!(req.body.len() > content.len());
        let tail = String::from_utf8_lossy(&req.body[req.body.len() - 200..]).to_string();
        assert!(tail.contains("END-MARKER"));
        let head = String::from_utf8_lossy(&req.body[..300]).to_string();
        assert!(head.contains("filename=\"big.pdf\""), "{head}");
        assert!(head.contains("application/pdf"), "{head}");
    }
}

#[tokio::test]
async fn presigned_upload_and_download_stream_without_api_key() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path("/upload/abc"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/download/abc"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![7u8; 100_000]))
        .mount(&server)
        .await;

    let file = temp_file("up.bin", &[1u8; 50_000]);
    let c = client(&server, 10, 0);
    c.upload_file_to_presigned_url(
        &format!("{}/upload/abc", server.uri()),
        &file,
        "application/octet-stream",
        &quiet(),
    )
    .await
    .unwrap();

    let reqs = server.received_requests().await.unwrap();
    let put = reqs.iter().find(|r| r.method.as_str() == "PUT").unwrap();
    assert_eq!(put.body.len(), 50_000);
    assert_eq!(put.headers.get("content-length").unwrap(), "50000");
    assert!(put.headers.get("x-api-key").is_none());

    let out = file.with_file_name("down.bin");
    let n = c
        .download_to_file(&format!("{}/download/abc", server.uri()), &out)
        .await
        .unwrap();
    assert_eq!(n, 100_000);
    assert_eq!(std::fs::read(&out).unwrap().len(), 100_000);
    let get = reqs.iter().find(|r| r.method.as_str() == "GET");
    assert!(get.is_none() || get.unwrap().headers.get("x-api-key").is_none());
}
