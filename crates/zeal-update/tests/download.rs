mod support;

use std::collections::BTreeSet;
use std::env::consts::EXE_SUFFIX;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use semver::Version;
use support::{TestKeyPair, sample_manifest_bytes, sha256_hex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use zeal_update::{Artifact, ReleaseKey, TARGET, UpdateError, check, download, http_source};

#[derive(Clone)]
struct ServerRoute {
    status: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    stall: bool,
}

async fn spawn_test_server(
    handler: impl Fn(String, Vec<(String, String)>) -> ServerRoute + Send + Sync + 'static,
) -> (reqwest::Url, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let count = Arc::new(AtomicUsize::new(0));
    let count_clone = Arc::clone(&count);
    let handler = Arc::new(handler);

    let handle = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let count_clone = Arc::clone(&count_clone);
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                count_clone.fetch_add(1, Ordering::SeqCst);
                let mut req_buf = vec![0u8; 8192];
                let mut total = 0usize;
                loop {
                    match socket.read(&mut req_buf[total..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            total += n;
                            if req_buf[..total].windows(4).any(|w| w == b"\r\n\r\n")
                                || total == req_buf.len()
                            {
                                break;
                            }
                        }
                    }
                }
                let text = String::from_utf8_lossy(&req_buf[..total]);
                let mut lines = text.lines();
                let first = lines.next().unwrap_or("");
                let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                let mut req_headers = Vec::new();
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        req_headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                    }
                }

                let route = handler(path, req_headers);
                if route.stall {
                    // Hold the socket open without sending a response.
                    let _ = tokio::time::sleep(Duration::from_secs(3600)).await;
                    return;
                }
                let mut resp = format!("HTTP/1.1 {}\r\n", route.status);
                for (k, v) in &route.headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                if !route
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                {
                    resp.push_str(&format!("Content-Length: {}\r\n", route.body.len()));
                }
                resp.push_str("Connection: close\r\n\r\n");
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(&route.body).await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let url = reqwest::Url::parse(&format!("http://{addr}")).expect("url");
    (url, count, handle)
}

#[tokio::test]
async fn not_found_means_no_release() {
    let kp = TestKeyPair::generate();
    let (url, _count, handle) = spawn_test_server(|_path, _hdrs| ServerRoute {
        status: "404 Not Found",
        headers: vec![],
        body: b"not found".to_vec(),
        stall: false,
    })
    .await;

    let source = http_source(url);
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        check(&source, &kp.release_key(), &Version::new(0, 1, 0)),
    )
    .await
    .expect("timeout")
    .unwrap_err();
    handle.abort();

    assert!(matches!(err, UpdateError::NoRelease), "got {err:?}");
}

#[tokio::test]
async fn without_a_key_nothing_is_requested() {
    let (url, count, handle) = spawn_test_server(|_path, _hdrs| ServerRoute {
        status: "200 OK",
        headers: vec![],
        body: b"{}".to_vec(),
        stall: false,
    })
    .await;

    let source = http_source(url);
    let result = match ReleaseKey::from_base64("") {
        Ok(key) => check(&source, &key, &Version::new(0, 1, 0)).await,
        Err(e) => Err(e),
    };
    handle.abort();

    assert!(matches!(result, Err(UpdateError::NoKey)));
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn wrong_size_or_hash_leaves_no_file() {
    let payload = b"good binary bytes".to_vec();
    let good_hash = sha256_hex(&payload);
    let wrong_hash = sha256_hex(b"different bytes");
    let file = format!("zeal-0.2.0-{TARGET}{EXE_SUFFIX}");
    let version = Version::new(0, 2, 0);

    let payload_clone = payload.clone();
    let (url, _count, handle) = spawn_test_server(move |_path, _hdrs| ServerRoute {
        status: "200 OK",
        headers: vec![],
        body: payload_clone.clone(),
        stall: false,
    })
    .await;
    let source = http_source(url);

    // 1. Wrong hash
    let dir1 = tempfile::tempdir().expect("tempdir");
    let bad_hash_artifact = Artifact {
        target: TARGET.to_string(),
        file: file.clone(),
        size: payload.len() as u64,
        sha256: wrong_hash,
    };
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        download(&source, &version, &bad_hash_artifact, dir1.path()),
    )
    .await
    .expect("timeout")
    .unwrap_err();
    assert!(matches!(err, UpdateError::BadDownload(_)), "got {err:?}");
    assert_eq!(std::fs::read_dir(dir1.path()).unwrap().count(), 0);

    // 2. Wrong size (smaller than announced)
    let dir2 = tempfile::tempdir().expect("tempdir");
    let bad_size_artifact = Artifact {
        target: TARGET.to_string(),
        file,
        size: (payload.len() + 10) as u64,
        sha256: good_hash,
    };
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        download(&source, &version, &bad_size_artifact, dir2.path()),
    )
    .await
    .expect("timeout")
    .unwrap_err();
    handle.abort();
    assert!(matches!(err, UpdateError::BadDownload(_)), "got {err:?}");
    assert_eq!(std::fs::read_dir(dir2.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn more_bytes_than_announced_stops_early() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let bytes_sent = Arc::new(AtomicUsize::new(0));
    let bytes_sent_clone = Arc::clone(&bytes_sent);

    let handle = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut req_buf = [0u8; 4096];
            let _ = socket.read(&mut req_buf).await;
            let header = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
            if socket.write_all(header.as_bytes()).await.is_err() {
                return;
            }
            let chunk_data = vec![b'A'; 16 * 1024];
            let chunk_hdr = format!("{:x}\r\n", chunk_data.len());
            for _ in 0..500 {
                if socket.write_all(chunk_hdr.as_bytes()).await.is_err()
                    || socket.write_all(&chunk_data).await.is_err()
                    || socket.write_all(b"\r\n").await.is_err()
                {
                    break;
                }
                bytes_sent_clone.fetch_add(chunk_data.len(), Ordering::SeqCst);
            }
        }
    });

    let url = reqwest::Url::parse(&format!("http://{addr}")).expect("url");
    let source = http_source(url);
    let dir = tempfile::tempdir().expect("tempdir");
    let artifact = Artifact {
        target: TARGET.to_string(),
        file: format!("zeal-0.2.0-{TARGET}{EXE_SUFFIX}"),
        size: 1024,
        sha256: sha256_hex(&[b'A'; 1024]),
    };

    let err = tokio::time::timeout(
        Duration::from_secs(5),
        download(&source, &Version::new(0, 2, 0), &artifact, dir.path()),
    )
    .await
    .expect("timeout")
    .unwrap_err();
    handle.abort();

    assert!(matches!(err, UpdateError::BadDownload(_)), "got {err:?}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    // Should have stopped long before the 8 MiB the server tried to stream.
    assert!(bytes_sent.load(Ordering::SeqCst) < 2 * 1024 * 1024);
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_ends_with_an_error() {
    let kp = TestKeyPair::generate();
    let (url, _count, handle) = spawn_test_server(|_path, _hdrs| ServerRoute {
        status: "200 OK",
        headers: vec![],
        body: vec![],
        stall: true,
    })
    .await;

    let source = http_source(url);
    let key = kp.release_key();
    let current = Version::new(0, 1, 0);
    let check_fut = check(&source, &key, &current);
    tokio::pin!(check_fut);

    let err = tokio::select! {
        res = &mut check_fut => res.unwrap_err(),
        _ = async {
            tokio::time::sleep(Duration::from_secs(60)).await;
        } => panic!("silent server did not time out within 60s of paused time"),
    };
    handle.abort();

    assert!(matches!(err, UpdateError::Network(_)), "got {err:?}");
}

#[tokio::test]
async fn a_redirect_to_http_is_refused() {
    let kp = TestKeyPair::generate();
    let (url, _count, handle) = spawn_test_server(|_path, _hdrs| ServerRoute {
        status: "302 Found",
        headers: vec![("Location".into(), "http://127.0.0.1:9/evil".into())],
        body: vec![],
        stall: false,
    })
    .await;

    let source = http_source(url);
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        check(&source, &kp.release_key(), &Version::new(0, 1, 0)),
    )
    .await
    .expect("timeout")
    .unwrap_err();
    handle.abort();

    assert!(matches!(err, UpdateError::Network(_)), "got {err:?}");
}

#[tokio::test]
async fn only_the_generic_user_agent_is_sent() {
    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"bin");
    let file = format!("zeal-0.2.0-{TARGET}{EXE_SUFFIX}");
    let manifest_bytes = sample_manifest_bytes("0.2.0", TARGET, &file, 3, &hash);
    let sig = kp.sign_base64(&manifest_bytes);

    type HeaderList = Vec<(String, String)>;
    let seen_headers: Arc<Mutex<Vec<HeaderList>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_headers);

    let (url, _count, handle) = spawn_test_server(move |path, hdrs| {
        if let Ok(mut guard) = seen_clone.try_lock() {
            guard.push(hdrs);
        }
        if path.ends_with(".sig") {
            ServerRoute {
                status: "200 OK",
                headers: vec![],
                body: sig.as_bytes().to_vec(),
                stall: false,
            }
        } else {
            ServerRoute {
                status: "200 OK",
                headers: vec![],
                body: manifest_bytes.clone(),
                stall: false,
            }
        }
    })
    .await;

    let source = http_source(url);
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        check(&source, &kp.release_key(), &Version::new(0, 1, 0)),
    )
    .await
    .expect("timeout")
    .expect("check succeeded");
    handle.abort();

    let recorded = seen_headers.lock().await;
    assert!(!recorded.is_empty());
    let allowed: BTreeSet<&str> = ["host", "accept", "user-agent", "accept-encoding"]
        .into_iter()
        .collect();
    for hdrs in recorded.iter() {
        let mut ua = None;
        for (k, v) in hdrs {
            assert!(
                allowed.contains(k.as_str()),
                "unexpected header sent: {k}: {v}"
            );
            if k == "user-agent" {
                ua = Some(v.as_str());
            }
        }
        assert_eq!(ua, Some("zeal-updater"));
    }
}

#[tokio::test]
async fn missing_files_of_a_published_release_are_not_reported_as_no_release() {
    // The manifest exists, but its signature does not.
    let (url, _count, handle) = spawn_test_server(|path, _hdrs| {
        let found = path.ends_with("/release.json");
        ServerRoute {
            status: if found { "200 OK" } else { "404 Not Found" },
            headers: vec![],
            body: b"{}".to_vec(),
            stall: false,
        }
    })
    .await;
    let kp = TestKeyPair::generate();
    let source = http_source(url);

    let err = tokio::time::timeout(
        Duration::from_secs(5),
        check(&source, &kp.release_key(), &Version::new(0, 1, 0)),
    )
    .await
    .expect("timeout")
    .unwrap_err();
    assert!(matches!(err, UpdateError::BadSignature), "got {err:?}");

    // The program itself is missing.
    let dir = tempfile::tempdir().expect("tempdir");
    let version = Version::new(0, 2, 0);
    let artifact = Artifact {
        target: TARGET.to_string(),
        file: format!("zeal-0.2.0-{TARGET}{}", std::env::consts::EXE_SUFFIX),
        size: 3,
        sha256: sha256_hex(b"abc"),
    };
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        download(&source, &version, &artifact, dir.path()),
    )
    .await
    .expect("timeout")
    .unwrap_err();
    handle.abort();
    assert!(matches!(err, UpdateError::BadDownload(_)), "got {err:?}");
    assert_eq!(std::fs::read_dir(dir.path()).expect("read_dir").count(), 0);
}
