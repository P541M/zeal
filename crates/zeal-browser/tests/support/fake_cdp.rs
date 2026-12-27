//! In-memory fake CDP peer over `tokio::io::duplex` for tests.

// Each test binary uses a part of these helpers.
#![allow(dead_code)]

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

/// Reads one NUL-delimited JSON message from `reader`.
pub async fn read_cdp_message(
    reader: &mut BufReader<tokio::io::ReadHalf<DuplexStream>>,
) -> Option<Value> {
    let mut buf = Vec::new();
    match reader.read_until(0, &mut buf).await {
        Ok(0) | Err(_) => None,
        Ok(_) => {
            if buf.last() == Some(&0) {
                buf.pop();
            }
            serde_json::from_slice(&buf).ok()
        }
    }
}

/// Writes one NUL-delimited JSON message to `writer`.
pub async fn write_cdp_message(
    writer: &mut tokio::io::WriteHalf<DuplexStream>,
    value: &Value,
) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    bytes.push(0);
    writer.write_all(&bytes).await?;
    writer.flush().await
}

// ---- A scripted browser behind an in-memory [`Launcher`], for `tests/manager.rs`. ----

use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use zeal_browser::BrowserError;
use zeal_browser::cdp::CdpClient;
use zeal_browser::launch::LaunchSpec;
use zeal_browser::manager::{BoxFuture, Launched, Launcher};

/// One command that a fake browser received.
#[derive(Debug, Clone)]
pub struct Call {
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
    pub at: Instant,
    /// Whether the proxy let a local address through when a paused request was continued.
    pub gate_open: Option<bool>,
}

#[derive(Default)]
struct Target {
    session: String,
    url: String,
    history: Vec<String>,
    /// Counts the documents; each has its own execution context.
    document: u32,
}

#[derive(Default)]
struct Script {
    /// Redirect hops that follow a navigation to the key.
    redirects: HashMap<String, Vec<String>>,
    no_load_event: bool,
    /// A closed page confirms the command, but is not gone yet.
    slow_close: bool,
    silent: bool,
    /// Events sent right before the reply to the named command, once.
    before_reply: HashMap<String, Vec<Value>>,
    /// Commands that are not answered until [`FakeBrowser::release`].
    held: HashSet<String>,
    waiting: Vec<(String, Value)>,
    ax_tree: Option<Value>,
    frame_bytes: Option<usize>,
    /// A local server that the proxy is asked to reach, to see the gate.
    probe_port: Option<u16>,
    /// Commands that fail.
    failing: HashSet<String>,
    /// The page moves once the answer to the named command is decided, once.
    moves: HashMap<String, (String, String)>,
}

#[derive(Default)]
struct State {
    /// Addresses of the documents in which a script ran.
    evaluated: Vec<String>,
    script: Script,
    calls: Vec<Call>,
    targets: HashMap<String, Target>,
    next_target: u32,
    /// Paused navigations: request id to (cdp session, id of the navigate command, hops left).
    paused: HashMap<String, (String, u64, String, VecDeque<String>)>,
    next_request: u32,
    casting: HashMap<String, u32>,
}

/// One fake browser process.
pub struct FakeBrowser {
    pub spec: LaunchSpec,
    pub client: CdpClient,
    out: mpsc::UnboundedSender<Value>,
    state: Mutex<State>,
    changed: tokio::sync::watch::Sender<u64>,
    kill: tokio_util::sync::CancellationToken,
}

/// Starts fake browsers. A configured script applies to all of them.
#[derive(Default)]
pub struct FakeLauncher {
    pub browsers: Mutex<Vec<Arc<FakeBrowser>>>,
    pub silent: std::sync::atomic::AtomicBool,
    pub probe_port: Mutex<Option<u16>>,
}

impl FakeLauncher {
    pub fn browser(&self, index: usize) -> Arc<FakeBrowser> {
        Arc::clone(&self.browsers.lock().expect("browsers")[index])
    }

    pub fn launches(&self) -> usize {
        self.browsers.lock().expect("browsers").len()
    }
}

impl Launcher for FakeLauncher {
    fn launch<'a>(&'a self, spec: LaunchSpec) -> BoxFuture<'a, Result<Launched, BrowserError>> {
        Box::pin(async move {
            let (client_io, server_io) = tokio::io::duplex(4 * 1024 * 1024);
            let (client_r, client_w) = tokio::io::split(client_io);
            let (server_r, mut server_w) = tokio::io::split(server_io);
            let (client, events) = CdpClient::start(client_r, client_w);
            let (out, mut out_rx) = mpsc::unbounded_channel::<Value>();
            let kill = tokio_util::sync::CancellationToken::new();
            let browser = Arc::new(FakeBrowser {
                spec,
                client: client.clone(),
                out,
                state: Mutex::new(State::default()),
                changed: tokio::sync::watch::Sender::new(0),
                kill: kill.clone(),
            });
            {
                let mut state = browser.state.lock().expect("state");
                state.script.silent = self.silent.load(std::sync::atomic::Ordering::SeqCst);
                state.script.probe_port = *self.probe_port.lock().expect("probe");
            }
            self.browsers
                .lock()
                .expect("browsers")
                .push(Arc::clone(&browser));

            let stop = kill.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        () = stop.cancelled() => return,
                        message = out_rx.recv() => {
                            let Some(message) = message else { return };
                            // An array is written as one block, as a busy browser does.
                            let written = match message {
                                Value::Array(messages) => {
                                    let mut bytes = Vec::new();
                                    for message in messages {
                                        bytes.extend(message.to_string().into_bytes());
                                        bytes.push(0);
                                    }
                                    server_w.write_all(&bytes).await
                                }
                                message => write_cdp_message(&mut server_w, &message).await,
                            };
                            if written.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
            let serving = Arc::clone(&browser);
            tokio::spawn(async move {
                let mut reader = BufReader::new(server_r);
                loop {
                    let message = tokio::select! {
                        () = kill.cancelled() => return,
                        message = read_cdp_message(&mut reader) => message,
                    };
                    let Some(message) = message else { return };
                    serving.handle(message).await;
                }
            });
            Ok(Launched {
                client,
                events,
                process: None,
            })
        })
    }
}

impl FakeBrowser {
    /// Ends the browser: its pipes close.
    pub fn die(&self) {
        self.kill.cancel();
    }

    pub fn redirect(&self, from: &str, to: &[&str]) {
        let to = to.iter().map(|hop| (*hop).to_string()).collect();
        self.script(|script| {
            script.redirects.insert(from.to_string(), to);
        });
    }

    pub fn fail(&self, method: &str) {
        self.script(|script| {
            script.failing.insert(method.to_string());
        });
    }

    /// The page of `session` shows `url` right after the answer to `method` was decided.
    pub fn move_after(&self, method: &str, session: &str, url: &str) {
        self.script(|script| {
            let to = (session.to_string(), url.to_string());
            script.moves.insert(method.to_string(), to);
        });
    }

    /// Addresses of the documents in which a script ran.
    pub fn evaluated(&self) -> Vec<String> {
        self.state.lock().expect("state").evaluated.clone()
    }

    pub fn slow_close(&self) {
        self.script(|script| script.slow_close = true);
    }

    pub fn no_load_event(&self) {
        self.script(|script| script.no_load_event = true);
    }

    pub fn ax_tree(&self, tree: Value) {
        self.script(|script| script.ax_tree = Some(tree));
    }

    pub fn frame_bytes(&self, bytes: usize) {
        self.script(|script| script.frame_bytes = Some(bytes));
    }

    pub fn before_reply(&self, method: &str, events: Vec<Value>) {
        self.script(|script| {
            script.before_reply.insert(method.to_string(), events);
        });
    }

    pub fn hold(&self, method: &str) {
        self.script(|script| {
            script.held.insert(method.to_string());
        });
    }

    /// Answers the held commands called `method`, and holds no more of them.
    pub fn release(&self, method: &str) {
        let replies: Vec<Value> = {
            let mut state = self.state.lock().expect("state");
            state.script.held.remove(method);
            let (now, later) = std::mem::take(&mut state.script.waiting)
                .into_iter()
                .partition(|(held, _)| held == method);
            state.script.waiting = later;
            Vec::from_iter(now.into_iter().map(|(_, reply): (String, Value)| reply))
        };
        for reply in replies {
            self.send(reply);
        }
    }

    fn script(&self, change: impl FnOnce(&mut Script)) {
        change(&mut self.state.lock().expect("state").script);
    }

    pub fn send(&self, message: Value) {
        let _ = self.out.send(message);
    }

    pub fn event(&self, session: Option<&str>, method: &str, params: Value) {
        self.send(event(session, method, params));
    }

    /// Sends `count` frames at once, more than a client can queue.
    pub fn flood(&self, session: &str, count: usize) {
        let frames = (0..count).map(|_| frame(session, None)).collect();
        self.send(Value::Array(frames));
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().expect("state").calls.clone()
    }

    pub fn count(&self, method: &str) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.method == method)
            .count()
    }

    pub fn methods(&self) -> Vec<String> {
        self.calls().into_iter().map(|call| call.method).collect()
    }

    /// Waits until the commands satisfy `wanted`.
    pub async fn wait_for(&self, what: &str, wanted: impl Fn(&[Call]) -> bool) {
        let mut changed = self.changed.subscribe();
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if wanted(&self.state.lock().expect("state").calls) {
                    return;
                }
                changed.changed().await.expect("fake browser");
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}: {:?}", self.methods()));
    }

    pub async fn wait_count(&self, method: &str, count: usize) {
        self.wait_for(method, |calls| {
            calls.iter().filter(|call| call.method == method).count() >= count
        })
        .await;
    }

    /// The cdp session of the n-th page that was created.
    pub fn page_session(&self, index: usize) -> String {
        format!("session-{}", index + 1)
    }

    /// The page shows `url` without any request, as after a move in its history.
    pub fn commit(&self, session: &str, url: &str) {
        let messages = commit_in(&mut self.state.lock().expect("state"), session, url);
        self.send(Value::Array(messages));
    }

    async fn handle(&self, message: Value) {
        let id = message["id"].as_u64().expect("id");
        let method = message["method"].as_str().expect("method").to_string();
        let params = message["params"].clone();
        let session = message["sessionId"].as_str().map(str::to_string);
        let probe = self.state.lock().expect("state").script.probe_port;
        let gate_open = match probe {
            Some(port) if method == "Fetch.continueRequest" || method == "Page.navigate" => {
                Some(probe_gate(self.spec.proxy_port, port).await)
            }
            _ => None,
        };

        let mut out = Vec::new();
        let mut state = self.state.lock().expect("state");
        state.calls.push(Call {
            session: session.clone(),
            method: method.clone(),
            params: params.clone(),
            at: Instant::now(),
            gate_open,
        });
        if state.script.silent {
            drop(state);
            self.changed.send_modify(|count| *count += 1);
            return;
        }
        let session_id = session.clone().unwrap_or_default();
        let current = state
            .targets
            .values()
            .find(|target| target.session == session_id)
            .map(|target| target.url.clone())
            .unwrap_or_default();
        let mut reply = Some(json!({}));
        let mut error = None;
        match method.as_str() {
            "Target.createTarget" => {
                state.next_target += 1;
                let number = state.next_target;
                let target = format!("target-{number}");
                state.targets.insert(
                    target.clone(),
                    Target {
                        session: format!("session-{number}"),
                        url: "about:blank".to_string(),
                        history: vec!["about:blank".to_string()],
                        document: 0,
                    },
                );
                out.push(attached(
                    &target,
                    &format!("session-{number}"),
                    "page",
                    None,
                ));
                reply = Some(json!({ "targetId": target }));
            }
            "Target.closeTarget" => {
                let target = params["targetId"].as_str().unwrap_or_default();
                if let Some(target) = state.targets.remove(target)
                    && !state.script.slow_close
                {
                    out.push(event(
                        None,
                        "Target.detachedFromTarget",
                        json!({ "sessionId": target.session }),
                    ));
                }
            }
            "Target.getTargetInfo" => {
                reply = Some(json!({ "targetInfo": { "title": "Fake title", "url": current } }));
            }
            "Page.getFrameTree" => {
                reply = Some(json!({ "frameTree": { "frame": { "id": "main", "url": current } } }));
            }
            "Page.getNavigationHistory" => {
                let history = state
                    .targets
                    .values()
                    .find(|target| target.session == session_id)
                    .map(|target| target.history.clone())
                    .unwrap_or_default();
                let entries: Vec<Value> = history
                    .iter()
                    .enumerate()
                    .map(|(index, url)| json!({ "id": index, "url": url }))
                    .collect();
                reply = Some(json!({
                    "currentIndex": history.len().saturating_sub(1),
                    "entries": entries,
                }));
            }
            "Page.resetNavigationHistory" => {
                for target in state.targets.values_mut() {
                    if target.session == session_id {
                        target.history = vec![target.url.clone()];
                    }
                }
            }
            "Page.navigate" => {
                let url = params["url"].as_str().unwrap_or_default().to_string();
                if url == "about:blank" {
                    out.extend(commit_in(&mut state, &session_id, &url));
                    out.push(event(Some(&session_id), "Page.loadEventFired", json!({})));
                    reply = Some(json!({ "loaderId": "loader" }));
                } else {
                    let hops = state
                        .script
                        .redirects
                        .get(&url)
                        .cloned()
                        .unwrap_or_default();
                    out.push(pause(&mut state, &session_id, id, &url, hops.into(), false));
                    reply = None;
                }
            }
            "Fetch.continueRequest" => {
                let request = params["requestId"].as_str().unwrap_or_default();
                if let Some((session, navigate, url, mut hops)) = state.paused.remove(request) {
                    if let Some(next) = hops.pop_front() {
                        out.push(pause(&mut state, &session, navigate, &next, hops, true));
                    } else {
                        out.extend(commit_in(&mut state, &session, &url));
                        if !state.script.no_load_event {
                            out.push(event(Some(&session), "Page.loadEventFired", json!({})));
                        }
                        out.push(json!({ "id": navigate, "result": { "loaderId": "loader" } }));
                    }
                }
            }
            "Fetch.failRequest" => {
                let request = params["requestId"].as_str().unwrap_or_default();
                if let Some((_, navigate, _, _)) = state.paused.remove(request) {
                    out.push(json!({ "id": navigate, "result": {
                        "loaderId": "loader", "errorText": "net::ERR_BLOCKED_BY_CLIENT"
                    } }));
                }
            }
            "DOM.getBoxModel" => {
                reply = Some(json!({ "model": {
                    "content": [10, 20, 30, 20, 30, 40, 10, 40]
                } }));
            }
            "Accessibility.getFullAXTree" => {
                reply = Some(
                    json!({ "nodes": state.script.ax_tree.clone().unwrap_or_else(|| {
                    json!([{ "nodeId": "1", "role": { "value": "button" },
                             "name": { "value": "Send" }, "backendDOMNodeId": 7 }])
                }) }),
                );
            }
            "Runtime.enable" => {
                out.extend(context_event(&state, &session_id));
            }
            "Runtime.evaluate" => {
                let wanted = params.get("uniqueContextId").and_then(Value::as_str);
                let present = state
                    .targets
                    .values()
                    .find(|target| target.session == session_id)
                    .map(|target| context_id(&session_id, target.document));
                if wanted.is_some() && wanted != present.as_deref() {
                    error = Some("uniqueContextId not found");
                } else {
                    state.evaluated.push(current.clone());
                    reply = Some(json!({ "result": { "type": "number", "value": 42 } }));
                }
            }
            "Page.captureScreenshot" => reply = Some(json!({ "data": "QUJD" })),
            "Page.startScreencast" => {
                state.casting.insert(session_id.clone(), 1);
                out.push(frame(&session_id, state.script.frame_bytes));
            }
            "Page.stopScreencast" => {
                state.casting.remove(&session_id);
            }
            // Like Chromium: the next frame follows the acknowledgement of the last one.
            "Page.screencastFrameAck" if state.casting.contains_key(&session_id) => {
                out.push(frame(&session_id, state.script.frame_bytes));
            }
            _ => {}
        }
        if let Some(events) = state.script.before_reply.remove(&method) {
            out.extend(events);
        }
        if let Some((page, url)) = state.script.moves.remove(&method) {
            out.extend(commit_in(&mut state, &page, &url));
        }
        if state.script.failing.contains(&method) {
            error = Some("it failed");
        }
        if let Some(result) = reply {
            let reply = match error {
                Some(message) => json!({ "id": id, "error": { "message": message } }),
                None => json!({ "id": id, "result": result }),
            };
            if state.script.held.contains(&method) {
                state.script.waiting.push((method.clone(), reply));
            } else {
                out.push(reply);
            }
        }
        drop(state);
        for message in out {
            self.send(message);
        }
        self.changed.send_modify(|count| *count += 1);
    }
}

pub fn event(session: Option<&str>, method: &str, params: Value) -> Value {
    match session {
        Some(session) => json!({ "sessionId": session, "method": method, "params": params }),
        None => json!({ "method": method, "params": params }),
    }
}

pub fn attached(target: &str, session: &str, kind: &str, opener: Option<&str>) -> Value {
    let mut info = json!({ "targetId": target, "type": kind, "url": "" });
    if let Some(opener) = opener {
        info["openerId"] = json!(opener);
    }
    event(
        None,
        "Target.attachedToTarget",
        json!({ "sessionId": session, "targetInfo": info, "waitingForDebugger": true }),
    )
}

fn frame(session: &str, bytes: Option<usize>) -> Value {
    let data = "A".repeat(bytes.map_or(8, |bytes| bytes * 4 / 3));
    event(
        Some(session),
        "Page.screencastFrame",
        json!({ "data": data, "sessionId": 1,
                "metadata": { "deviceWidth": 1280, "deviceHeight": 800 } }),
    )
}

fn pause(
    state: &mut State,
    session: &str,
    navigate: u64,
    url: &str,
    hops: VecDeque<String>,
    redirect: bool,
) -> Value {
    state.next_request += 1;
    let request = format!("request-{}", state.next_request);
    state.paused.insert(
        request.clone(),
        (session.to_string(), navigate, url.to_string(), hops),
    );
    let mut params = json!({
        "requestId": request,
        "frameId": "main",
        "resourceType": "Document",
        "request": { "url": url },
    });
    if redirect {
        params["redirectedRequestId"] = json!("earlier");
    }
    event(Some(session), "Fetch.requestPaused", params)
}

fn context_id(session: &str, document: u32) -> String {
    format!("context-{session}-{document}")
}

/// The event about the execution context of the document that a page shows.
fn context_event(state: &State, session: &str) -> Option<Value> {
    let target = state
        .targets
        .values()
        .find(|target| target.session == session)?;
    // As Chromium: the origin of a document without one is "://".
    let origin = match target.url.split_once("://") {
        Some((scheme, rest)) => {
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            format!("{scheme}://{host}")
        }
        None => "://".to_string(),
    };
    Some(event(
        Some(session),
        "Runtime.executionContextCreated",
        json!({ "context": {
            "id": target.document, "origin": origin, "name": "",
            "uniqueId": context_id(session, target.document),
            "auxData": { "isDefault": true, "type": "default", "frameId": "main" }
        } }),
    ))
}

/// The page shows `url`: the events that tell about it.
fn commit_in(state: &mut State, session: &str, url: &str) -> Vec<Value> {
    for target in state.targets.values_mut() {
        if target.session == session {
            target.url = url.to_string();
            target.history.push(url.to_string());
            target.document += 1;
        }
    }
    let mut events = vec![
        event(Some(session), "Runtime.executionContextsCleared", json!({})),
        event(
            Some(session),
            "Page.frameNavigated",
            json!({ "frame": { "id": "main", "url": url } }),
        ),
    ];
    events.extend(context_event(state, session));
    events
}

/// Whether the proxy forwards a request to the local server at `port`.
pub async fn probe_gate(proxy_port: u16, port: u16) -> bool {
    use tokio::io::AsyncReadExt;
    let exchange = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", proxy_port)).await?;
        stream
            .write_all(
                format!("CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n")
                    .as_bytes(),
            )
            .await?;
        let mut reply = [0u8; 12];
        stream.read_exact(&mut reply).await?;
        std::io::Result::Ok(&reply[9..12] == b"200")
    };
    tokio::time::timeout(Duration::from_secs(30), exchange)
        .await
        .expect("proxy answers")
        .unwrap_or(false)
}
