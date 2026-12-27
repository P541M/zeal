mod support;

use serde_json::json;
use std::time::Duration;
use support::fake_cdp::{read_cdp_message, write_cdp_message};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::time::timeout;
use zeal_browser::BrowserError;
use zeal_browser::cdp::CdpClient;

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn replies_are_matched_by_id_in_any_order() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, mut server_w) = tokio::io::split(server_io);
    let mut server_r = BufReader::new(server_r);

    let (client, _events) = CdpClient::start(client_r, client_w);

    let server = tokio::spawn(async move {
        let first = read_cdp_message(&mut server_r).await.expect("first msg");
        let second = read_cdp_message(&mut server_r).await.expect("second msg");
        let id1 = first["id"].as_u64().expect("id1");
        let id2 = second["id"].as_u64().expect("id2");
        // Reply out of order: second before first.
        write_cdp_message(&mut server_w, &json!({ "id": id2, "result": { "n": 2 } }))
            .await
            .expect("write second");
        write_cdp_message(&mut server_w, &json!({ "id": id1, "result": { "n": 1 } }))
            .await
            .expect("write first");
    });

    let c1 = client.clone();
    let c2 = client.clone();
    let (r1, r2) = timeout(TEST_TIMEOUT, async move {
        let f1 = tokio::spawn(async move { c1.call(None, "Test.one", json!({})).await });
        let f2 = tokio::spawn(async move { c2.call(Some("s1"), "Test.two", json!({})).await });
        (f1.await.expect("join1"), f2.await.expect("join2"))
    })
    .await
    .expect("timeout");

    server.await.expect("server");
    assert_eq!(r1.expect("r1")["n"], 1);
    assert_eq!(r2.expect("r2")["n"], 2);
}

#[tokio::test]
async fn an_error_reply_is_an_error() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, mut server_w) = tokio::io::split(server_io);
    let mut server_r = BufReader::new(server_r);

    let (client, _events) = CdpClient::start(client_r, client_w);

    let server = tokio::spawn(async move {
        let req = read_cdp_message(&mut server_r).await.expect("req");
        let id = req["id"].as_u64().expect("id");
        write_cdp_message(
            &mut server_w,
            &json!({ "id": id, "error": { "code": -32000, "message": "not found" } }),
        )
        .await
        .expect("write err");
    });

    let err = timeout(TEST_TIMEOUT, client.call(None, "DOM.focus", json!({})))
        .await
        .expect("timeout")
        .expect_err("expected error");
    server.await.expect("server");
    assert!(matches!(err, BrowserError::Cdp(msg) if msg.contains("not found")));
}

#[tokio::test]
async fn end_of_stream_fails_open_calls() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, server_w) = tokio::io::split(server_io);
    let mut server_r = BufReader::new(server_r);

    let (client, _events) = CdpClient::start(client_r, client_w);

    let server = tokio::spawn(async move {
        let _ = read_cdp_message(&mut server_r).await;
        drop(server_w);
        drop(server_r);
    });

    let err = timeout(TEST_TIMEOUT, client.call(None, "Page.navigate", json!({})))
        .await
        .expect("timeout")
        .expect_err("expected closed");
    server.await.expect("server");
    assert!(matches!(err, BrowserError::Closed));
    assert!(client.is_closed());
}

#[tokio::test(start_paused = true)]
async fn a_silent_peer_times_out() {
    let (client_io, _server_io) = tokio::io::duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);

    let (client, _events) = CdpClient::start(client_r, client_w);

    let err = client
        .call(None, "Browser.getVersion", json!({}))
        .await
        .expect_err("expected timeout");
    assert!(matches!(err, BrowserError::Timeout));
}

#[tokio::test]
async fn an_oversized_message_without_an_end_closes_the_client() {
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, mut server_w) = tokio::io::split(server_io);
    let mut server_r = BufReader::new(server_r);

    let (client, _events) = CdpClient::start(client_r, client_w);

    let server = tokio::spawn(async move {
        let _ = read_cdp_message(&mut server_r).await;
        // Write > 16 MiB without a NUL byte.
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..260 {
            if server_w.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = server_w.flush().await;
    });

    let err = timeout(TEST_TIMEOUT, client.call(None, "Page.capture", json!({})))
        .await
        .expect("timeout")
        .expect_err("expected closed");
    let _ = server.await;
    assert!(matches!(err, BrowserError::Closed));
    assert!(client.is_closed());
}

#[tokio::test]
async fn a_console_flood_does_not_block_replies() {
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, mut server_w) = tokio::io::split(server_io);
    let mut server_r = BufReader::new(server_r);

    // Keep `_events` alive without reading it so the channel fills up.
    let (client, _events) = CdpClient::start(client_r, client_w);

    let server = tokio::spawn(async move {
        let req = read_cdp_message(&mut server_r).await.expect("req");
        let id = req["id"].as_u64().expect("id");
        let event = json!({
            "method": "Runtime.consoleAPICalled",
            "params": { "type": "log", "args": [{ "value": "spam" }] }
        });
        for _ in 0..10_000 {
            write_cdp_message(&mut server_w, &event)
                .await
                .expect("write event");
        }
        write_cdp_message(
            &mut server_w,
            &json!({ "id": id, "result": { "ok": true } }),
        )
        .await
        .expect("write reply");
    });

    let reply = timeout(
        TEST_TIMEOUT,
        client.call(None, "Browser.getVersion", json!({})),
    )
    .await
    .expect("timeout")
    .expect("reply should arrive despite console flood");
    server.await.expect("server");
    assert_eq!(reply["ok"], true);
}

#[tokio::test]
async fn an_oversized_message_is_skipped_and_fails_only_its_own_call() {
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, mut server_w) = tokio::io::split(server_io);
    let mut server_r = BufReader::new(server_r);

    let (client, mut events) = CdpClient::start(client_r, client_w);

    let server = tokio::spawn(async move {
        let large = "x".repeat(17 * 1024 * 1024);
        let id = read_cdp_message(&mut server_r).await.expect("req")["id"]
            .as_u64()
            .expect("id");
        // As Chromium writes them: the id of a reply comes first.
        for message in [
            format!(r#"{{"method":"Runtime.consoleAPICalled","params":{{"a":"{large}"}}}}"#),
            format!(r#"{{"id":{id},"result":{{"data":"{large}"}}}}"#),
            r#"{"method":"Page.loadEventFired","params":{}}"#.to_string(),
        ] {
            server_w.write_all(message.as_bytes()).await.expect("write");
            server_w.write_all(&[0]).await.expect("end");
        }
        let id = read_cdp_message(&mut server_r).await.expect("next")["id"]
            .as_u64()
            .expect("id");
        write_cdp_message(
            &mut server_w,
            &json!({ "id": id, "result": { "ok": true } }),
        )
        .await
        .expect("write");
        // Keeps the pipes open until the client has read.
        let _ = read_cdp_message(&mut server_r).await;
    });

    let wait = Duration::from_secs(30);
    let err = timeout(wait, client.call(None, "Page.captureScreenshot", json!({})))
        .await
        .expect("timeout")
        .expect_err("too large");
    assert!(matches!(err, BrowserError::Cdp(_)), "{err}");
    let event = timeout(wait, events.recv()).await.expect("timeout");
    assert_eq!(event.expect("event").method, "Page.loadEventFired");
    let reply = timeout(wait, client.call(None, "Browser.getVersion", json!({})))
        .await
        .expect("timeout")
        .expect("the client goes on");
    assert_eq!(reply["ok"], true);
    assert!(!client.is_closed());
    server.abort();
}
