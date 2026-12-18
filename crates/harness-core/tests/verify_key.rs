//! Checking a provider's API key against a fake Models API.

use harness_core::settings::ProviderSettings;
use harness_core::{Harness, ProviderRegistry};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers `GET /v1/models` with 200 for the key "good" and 401 otherwise.
async fn fake_models_api() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while !String::from_utf8_lossy(&buf).contains("\r\n\r\n") {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let req = String::from_utf8_lossy(&buf).to_ascii_lowercase();
                assert!(req.starts_with("get /v1/models"), "{req}");
                let (status, body) = if req.contains("x-api-key: good\r\n") {
                    ("200 OK", r#"{"data":[],"has_more":false}"#)
                } else {
                    (
                        "401 Unauthorized",
                        r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.shutdown().await.ok();
            });
        }
    });
    format!("http://{addr}")
}

fn with_key(key: &str, base_url: &str) -> Option<ProviderSettings> {
    Some(ProviderSettings {
        api_key: Some(key.into()),
        base_url: Some(base_url.into()),
    })
}

#[tokio::test]
async fn verify_key_calls_the_provider() {
    let base = fake_models_api().await;
    let dir = tempfile::tempdir().unwrap();
    let h = Harness::open(dir.path(), ProviderRegistry::with_defaults()).unwrap();

    assert_eq!(
        h.verify_provider_key("anthropic", with_key("good", &base))
            .await
            .unwrap(),
        None
    );

    let bad = h
        .verify_provider_key("anthropic", with_key("bad", &base))
        .await
        .unwrap();
    let bad = bad.expect("a bad key is reported");
    assert!(
        bad.contains("rejected") && bad.contains("invalid x-api-key"),
        "{bad}"
    );

    // Nothing listening: not a working key either.
    let down = h
        .verify_provider_key("anthropic", with_key("good", "http://127.0.0.1:9"))
        .await
        .unwrap();
    assert!(down.unwrap().contains("couldn't reach"));
}
