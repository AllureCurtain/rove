use super::*;

use rove_core::{CallId, ToolRegistry};
use rove_foundation::root::Workspace;
use rove_foundation::types::ApprovalPolicy;
use rove_state::memory::paths::MemoryPaths;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

#[test]
fn hostile_urls_and_host_policy_never_reach_dns() {
    let policy = WebFetchPolicy::default();
    for url in [
        "file:///etc/passwd",
        "http://example.com",
        "https://user:secret@example.com",
        "https://example.com:8443/",
        "https://localhost/",
        "https://a.local/",
        "https://internal/",
        "https://example.com./",
        "https://example.com/\nother",
    ] {
        assert!(validate_url(url, &policy).is_err(), "{url}");
    }
    let policy = WebFetchPolicy {
        enabled: true,
        allowed_hosts: vec!["docs.example.com".into()],
    };
    assert!(
        validate_url("https://docs.example.com/page?q=x#anchor", &policy)
            .unwrap()
            .fragment()
            .is_none()
    );
    for url in [
        "https://example.com/",
        "https://docs.example.com.evil.test/",
    ] {
        assert!(validate_url(url, &policy).is_err());
    }
    assert!(
        validate_url(
            "https://docs.example.com",
            &WebFetchPolicy {
                enabled: false,
                ..policy
            }
        )
        .is_err()
    );
}

#[test]
fn dns_refuses_local_reserved_mixed_and_transition_addresses() {
    for address in [
        "0.0.0.0",
        "10.2.3.4",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.168.1.1",
        "100.64.0.1",
        "192.0.2.1",
        "198.51.100.1",
        "203.0.113.1",
        "198.18.0.1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:127.0.0.1",
        "fc00::1",
        "fe80::1",
        "ff02::1",
        "2001:db8::1",
        "2002:7f00:1::",
        "64:ff9b::7f00:1",
        "3fff::1",
    ] {
        assert!(!public_address(address.parse().unwrap()), "{address}");
    }
    let public = SocketAddr::new("1.1.1.1".parse().unwrap(), 443);
    assert!(public_address("2606:4700:4700::1111".parse().unwrap()));
    assert!(validate_addresses(&[public]).is_ok());
    assert!(validate_addresses(&[]).is_err());
    assert!(validate_addresses(&vec![public; 65]).is_err());
    assert!(validate_addresses(&[public, "127.0.0.1:443".parse().unwrap()]).is_err());
}

async fn fixture_response(status: &str, headers: &str, body: Vec<u8>) -> reqwest::Response {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
        body.len()
    );
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        let read = stream.read(&mut request).await.unwrap();
        assert!(read > 0);
        stream.write_all(header.as_bytes()).await.unwrap();
        let _ = stream.write_all(&body).await;
    });
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn text_is_bounded_utf8_and_remains_untrusted_source() {
    let response = fixture_response(
        "200 OK",
        "Content-Type: text/html; charset=utf-8\r\n",
        b"<script>not executed</script>".to_vec(),
    )
    .await;
    let output = read_response(response, &Url::parse("https://example.com/").unwrap())
        .await
        .unwrap();
    let data: Value = serde_json::from_str(&output.content).unwrap();
    assert_eq!(data["trust"], "untrusted_external_content");
    assert_eq!(data["content"], "<script>not executed</script>");
    let body = format!("{}界ignored", "a".repeat(MAX_RESPONSE_BYTES - 1)).into_bytes();
    let response = fixture_response("200 OK", "Content-Type: text/plain\r\n", body).await;
    let output = read_response(response, &Url::parse("https://example.com/").unwrap())
        .await
        .unwrap();
    let data: Value = serde_json::from_str(&output.content).unwrap();
    assert_eq!(data["truncated"], true);
    assert_eq!(
        data["content"].as_str().unwrap().len(),
        MAX_RESPONSE_BYTES - 1
    );
}

#[tokio::test]
async fn redirects_encodings_binary_and_invalid_utf8_are_refused() {
    for (status, headers, body) in [
        (
            "302 Found",
            "Location: http://127.0.0.1/\r\nContent-Type: text/plain\r\n",
            b"redirect".to_vec(),
        ),
        (
            "200 OK",
            "Content-Type: text/plain\r\nContent-Encoding: gzip\r\n",
            b"encoded".to_vec(),
        ),
        (
            "200 OK",
            "Content-Type: application/octet-stream\r\n",
            b"binary".to_vec(),
        ),
        (
            "200 OK",
            "Content-Type: text/plain; charset=iso-8859-1\r\n",
            b"text".to_vec(),
        ),
        ("200 OK", "Content-Type: text/plain\r\n", vec![0xff, 0xff]),
        ("200 OK", "", b"undeclared".to_vec()),
    ] {
        let response = fixture_response(status, headers, body).await;
        assert!(
            read_response(response, &Url::parse("https://example.com").unwrap())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn cancelled_requests_and_never_policy_do_not_dispatch() {
    let tool = WebFetchTool::new(WebFetchPolicy::default());
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let context = ToolContext::new(CallId::new(), cancellation);
    assert!(
        tool.execute(serde_json::json!({"url":"https://example.com"}), &context)
            .await
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let context = crate::runtime_context::runtime_tool_context(
        CallId::new(),
        &workspace,
        MemoryPaths::from_workspace(&workspace, 8),
        ApprovalPolicy::Never,
        None,
        CancellationToken::new(),
    );
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(tool));
    let result = crate::Executor::new(&registry)
        .run(
            &context,
            "web_fetch",
            serde_json::json!({"url":"https://example.com"}),
            CallId::new(),
        )
        .await;
    assert!(matches!(result, Err(ToolError::PermissionDenied { .. })));
}

#[test]
fn credential_urls_are_rejected_before_network_or_output() {
    let secret = "fixture-fetch-private-value";
    rove_foundation::secrets::registry().register_value(secret);
    rove_foundation::secrets::registry().register_field_name("fetch-custom-bearer");
    assert!(
        validate_url(
            "https://FIXTURE-FETCH-PRIVATE-VALUE.example.com/",
            &WebFetchPolicy::default()
        )
        .is_err()
    );
    for path in [
        "?fetch-custom-bearer=innocent",
        "?token=innocent",
        "?api_key=innocent",
        "?x-api-key=innocent",
        "?password=innocent",
        "?access%5ftoken=innocent",
        "?X-Amz-Signature=innocent",
        "/fixture-fetch-private-value",
        "/%66ixture-fetch-private-value",
        "?q=fixture-fetch-private-value",
        "?q=%66ixture-fetch-private-value",
    ] {
        let error = validate_url(
            &format!("https://example.com{path}"),
            &WebFetchPolicy::default(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("credential-bearing"));
        assert!(!error.to_string().contains(secret));
    }
}

#[tokio::test]
async fn cancelling_resolver_waiters_keeps_workers_bounded_until_completion() {
    let mut releases = Vec::new();
    for _ in 0..4 {
        let (started, start_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        releases.push(release);
        let task = tokio::spawn(bounded_resolve(move || {
            let _ = started.send(());
            // Dropping releases also unblocks this on an assertion failure.
            let _ = release_rx.recv();
            Ok(Vec::new())
        }));
        tokio::time::timeout(Duration::from_secs(2), start_rx)
            .await
            .unwrap()
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
    }
    let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let marker = called.clone();
    let waiting = bounded_resolve(move || {
        marker.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(Vec::new())
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(30), waiting)
            .await
            .is_err()
    );
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
    drop(releases);
    tokio::time::timeout(Duration::from_secs(2), bounded_resolve(|| Ok(Vec::new())))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn extract_readable_strips_scripts_and_tags_for_html_and_falls_back_when_empty() {
    let html = b"<html><head><title>Doc</title><script>alert(1)</script><style>body{color:red}</style></head><body><h1>Hello</h1><p>Readable text.</p></body></html>";
    let response = fixture_response(
        "200 OK",
        "Content-Type: text/html; charset=utf-8\r\n",
        html.to_vec(),
    )
    .await;
    let output = read_response_with_options(
        response,
        &Url::parse("https://example.com/page").unwrap(),
        true,
        false,
    )
    .await
    .unwrap();
    let data: Value = serde_json::from_str(&output.content).unwrap();
    assert_eq!(data["extracted"], true);
    let content = data["content"].as_str().unwrap();
    assert!(content.contains("Hello"), "content was: {content}");
    assert!(content.contains("Readable text."), "content was: {content}");
    assert!(!content.contains("alert(1)"), "content was: {content}");
    assert!(!content.contains("<script"), "content was: {content}");
    assert!(!content.contains("<p>"), "content was: {content}");

    let empty_html = b"<script>only script</script>";
    let response = fixture_response(
        "200 OK",
        "Content-Type: text/html; charset=utf-8\r\n",
        empty_html.to_vec(),
    )
    .await;
    let output = read_response_with_options(
        response,
        &Url::parse("https://example.com/empty").unwrap(),
        true,
        false,
    )
    .await
    .unwrap();
    let data: Value = serde_json::from_str(&output.content).unwrap();
    assert!(data.get("extracted").is_none());
    assert_eq!(data["content"], "<script>only script</script>");
}

#[tokio::test]
async fn follow_redirects_validates_every_hop_and_limits_depth() {
    let policy = WebFetchPolicy::default();
    let origin = Url::parse("https://example.com/start").unwrap();

    // Valid relative redirect passes within hop limit.
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::LOCATION, "/next/page".parse().unwrap());
    let target = resolve_redirect_target(&origin, &headers, &policy, 0).unwrap();
    assert_eq!(target.as_str(), "https://example.com/next/page");

    // Redirect to plain HTTP loopback fails closed.
    let mut http_headers = reqwest::header::HeaderMap::new();
    http_headers.insert(
        reqwest::header::LOCATION,
        "http://127.0.0.1/admin".parse().unwrap(),
    );
    assert!(resolve_redirect_target(&origin, &http_headers, &policy, 0).is_err());

    // Redirect to HTTPS private/loopback IP fails DNS/address validation.
    let mut loopback_headers = reqwest::header::HeaderMap::new();
    loopback_headers.insert(
        reqwest::header::LOCATION,
        "https://127.0.0.1/admin".parse().unwrap(),
    );
    let loopback_url = resolve_redirect_target(&origin, &loopback_headers, &policy, 0).unwrap();
    assert!(resolve_and_validate_host(&loopback_url).await.is_err());

    // Redirect to private RFC1918 IP also fails address validation.
    assert!(
        resolve_and_validate_host(&Url::parse("https://10.0.0.5/").unwrap())
            .await
            .is_err()
    );

    // Redirect to non-allowlisted host fails closed.
    let restricted = WebFetchPolicy {
        enabled: true,
        allowed_hosts: vec!["example.com".into()],
    };
    let mut external_headers = reqwest::header::HeaderMap::new();
    external_headers.insert(
        reqwest::header::LOCATION,
        "https://other.example.org/".parse().unwrap(),
    );
    assert!(resolve_redirect_target(&origin, &external_headers, &restricted, 0).is_err());

    // Missing Location fails closed.
    assert!(
        resolve_redirect_target(&origin, &reqwest::header::HeaderMap::new(), &policy, 0).is_err()
    );

    // Redirect with embedded credentials fails closed.
    let mut cred_headers = reqwest::header::HeaderMap::new();
    cred_headers.insert(
        reqwest::header::LOCATION,
        "https://user:pass@example.com/".parse().unwrap(),
    );
    assert!(resolve_redirect_target(&origin, &cred_headers, &policy, 0).is_err());

    // Exceeding MAX_REDIRECT_HOPS fails closed.
    let err = resolve_redirect_target(&origin, &headers, &policy, MAX_REDIRECT_HOPS).unwrap_err();
    assert!(err.to_string().contains("too many redirects"));

    // Fixture HTTP 302 response with Location header verifies status detection + rejection.
    let response = fixture_response(
        "302 Found",
        "Location: http://127.0.0.1/\r\nContent-Type: text/plain\r\n",
        b"moved".to_vec(),
    )
    .await;
    assert!(is_redirect_status(response.status()));
    assert!(resolve_redirect_target(&origin, response.headers(), &policy, 0).is_err());
}
