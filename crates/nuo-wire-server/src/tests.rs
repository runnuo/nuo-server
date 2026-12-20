use super::{
    ServeExpose,
    auth::*,
    tcp::{TcpTransport, classify_head},
};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::handshake::server::Request;
#[test]
fn generate_token_is_nonempty_hex() {
    let t = generate_token();
    // Two UUIDv4 simple encodings: 2 × 32 hex chars.
    assert_eq!(t.len(), 64);
    assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
}
#[test]
fn generate_token_never_repeats() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..1024 {
        let t = generate_token();
        assert_eq!(t.len(), 64);
        assert!(seen.insert(t), "token collision");
    }
}
#[test]
fn constant_time_eq_matches_only_exact_equality() {
    assert!(constant_time_eq(b"", b""));
    assert!(constant_time_eq(b"sekret", b"sekret"));
    // Same length, one byte off.
    assert!(!constant_time_eq(b"sekret", b"sekreT"));
    // Prefix / extension / empty must not match (no length leak via an
    // early return: the fold covers length too).
    assert!(!constant_time_eq(b"sek", b"sekret"));
    assert!(!constant_time_eq(b"sekrets", b"sekret"));
    assert!(!constant_time_eq(b"", b"sekret"));
}
#[test]
fn check_bearer_accepts_only_the_exact_token() {
    fn req(auth: Option<&str>) -> Request {
        let mut builder = tungstenite::http::Request::builder();
        if let Some(value) = auth {
            builder = builder.header("Authorization", value);
        }
        builder.body(()).unwrap()
    }
    let expected = "0123456789abcdef";
    assert!(check_bearer(
        &req(Some(&format!("Bearer {expected}"))),
        expected
    ));
    // Surrounding whitespace on the header value is tolerated.
    assert!(check_bearer(
        &req(Some(&format!("Bearer  {expected} "))),
        expected
    ));
    assert!(!check_bearer(
        &req(Some("Bearer 0123456789abcde")),
        expected
    ));
    assert!(!check_bearer(
        &req(Some("Bearer 0123456789abcdef0")),
        expected
    ));
    assert!(!check_bearer(
        &req(Some("Basic 0123456789abcdef")),
        expected
    ));
    assert!(!check_bearer(&req(None), expected));
}
fn handshake_req(headers: &[(&str, &str)]) -> Request {
    let mut builder = tungstenite::http::Request::builder();
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(()).unwrap()
}

#[test]
fn loopback_host_detection() {
    assert!(is_loopback_host("127.0.0.1"));
    assert!(is_loopback_host("localhost"));
    assert!(is_loopback_host("foo.localhost"));
    assert!(is_loopback_host("::1"));
    assert!(!is_loopback_host("example.com"));
    assert!(!is_loopback_host("127.0.0.1.evil.com"));
    assert_eq!(host_part("127.0.0.1:9800"), "127.0.0.1");
    assert_eq!(host_part("[::1]:9800"), "::1");
    assert_eq!(host_part("Example.COM:443"), "example.com");
}

#[test]
fn origin_policy_refuses_foreign_browser_pages_on_loopback() {
    // A page served from an external site: rejected.
    let foreign = handshake_req(&[("Origin", "https://evil.example")]);
    assert!(validate_origin(&foreign, ServeExpose::Local).is_err());
    // The panel served by this server (or a local dev server): allowed.
    let local = handshake_req(&[("Origin", "http://127.0.0.1:9800")]);
    assert!(validate_origin(&local, ServeExpose::Local).is_ok());
    let localhost = handshake_req(&[("Origin", "http://localhost:5173")]);
    assert!(validate_origin(&localhost, ServeExpose::Local).is_ok());
    // Non-browser clients send no Origin: governed by the token instead.
    let none = handshake_req(&[]);
    assert!(validate_origin(&none, ServeExpose::Local).is_ok());
    // A sandboxed/file page ("null" origin) is foreign.
    let null = handshake_req(&[("Origin", "null")]);
    assert!(validate_origin(&null, ServeExpose::Local).is_err());
    // Public listeners skip the origin policy (token is the boundary).
    assert!(validate_origin(&foreign, ServeExpose::Public).is_ok());
}

#[test]
fn credentials_accept_bearer_or_subprotocol() {
    let expected = "0123456789abcdef";
    // Authorization header wins.
    let bearer = handshake_req(&[("Authorization", &format!("Bearer {expected}"))]);
    assert_eq!(check_credentials(&bearer, expected).unwrap(), None);
    // The browser channel: bearer.<token> subprotocol offer is accepted
    // and must be echoed (Ok(Some(..))).
    let sub = handshake_req(&[("Sec-WebSocket-Protocol", &format!("bearer.{expected}"))]);
    assert_eq!(
        check_credentials(&sub, expected).unwrap(),
        Some(format!("bearer.{expected}"))
    );
    // Among several offers, the matching one is picked.
    let multi = handshake_req(&[(
        "Sec-WebSocket-Protocol",
        &format!("chat, bearer.{expected}, other"),
    )]);
    assert!(check_credentials(&multi, expected).unwrap().is_some());
    // Wrong token / no credentials: rejected.
    let wrong = handshake_req(&[("Sec-WebSocket-Protocol", "bearer.nope")]);
    assert!(check_credentials(&wrong, expected).is_err());
    let none = handshake_req(&[]);
    assert!(check_credentials(&none, expected).is_err());
}

#[test]
fn classify_splits_websocket_from_plain_http() {
    let ws = b"GET / HTTP/1.1\r\nHost: 127.0.0.1:9800\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
    assert_eq!(classify_head(ws), TcpTransport::WebSocket);
    let ws_lower = b"GET / HTTP/1.1\r\nupgrade: WebSocket\r\n\r\n";
    assert_eq!(classify_head(ws_lower), TcpTransport::WebSocket);
    let http = b"GET /index.html HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    assert_eq!(classify_head(http), TcpTransport::Http);
    let head = b"HEAD /healthz HTTP/1.0\r\n\r\n";
    assert_eq!(classify_head(head), TcpTransport::Http);
    // Not HTTP at all: handed to the WS path to reject properly.
    let garbage = b"nonsense\r\n\r\n";
    assert_eq!(classify_head(garbage), TcpTransport::WebSocket);
}

#[tokio::test]
async fn fragmented_upgrade_stays_on_the_websocket_path() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (mut socket, _) = listener.accept().await.unwrap();
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap();
    let (result, ()) = tokio::join!(super::tcp::classify(&socket), async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        client
            .write_all(b"Upgrade: websocket\r\n\r\n")
            .await
            .unwrap();
    });
    assert_eq!(result.unwrap(), TcpTransport::WebSocket);
    let mut start = [0; 3];
    socket.read_exact(&mut start).await.unwrap();
    assert_eq!(&start, b"GET");
}
