use super::*;
use std::net::TcpListener;
use std::sync::mpsc;

fn principal(device: &str) -> ControllerPrincipal {
    ControllerPrincipal::PairedDevice {
        device_id: device.into(),
        name: device.into(),
        principal_id: None,
    }
}

fn request(method: &str, path: &str, device: &str) -> ControllerRequest {
    ControllerRequest {
        id: None,
        method: method.into(),
        path: path.into(),
        query: HashMap::new(),
        body: Value::Null,
        content_type: None,
        body_base64: None,
        principal: principal(device),
    }
}

struct Fixture {
    _root: tempdir::Dir,
    env: Env,
}

mod tempdir {
    pub struct Dir(pub std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn fixture(session: &str) -> Fixture {
    // Short root: engine sockets live here and sockaddr_un caps paths near
    // 104 bytes (macOS temp dirs are already long).
    let root = std::path::PathBuf::from("/tmp")
        .join(format!("ubl-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]));
    let env = Env {
        socket_dir: root.join("sockets"),
        sessions_dir: root.join("sessions"),
        engine_home: None,
    };
    std::fs::create_dir_all(&env.socket_dir).unwrap();
    std::fs::create_dir_all(env.session_dir(session)).unwrap();
    std::fs::write(env.session_dir(session).join("manifest.json"), "{}").unwrap();
    Fixture {
        _root: tempdir::Dir(root),
        env,
    }
}

/// A fake engine stream: accepts one WebSocket client, sends a status and
/// `frames` frame messages, then forwards every client text message to `rx`.
fn fake_engine(env: &Env, session: &str, frames: Vec<&'static str>) -> mpsc::Receiver<Value> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let key = format!("unpeel-{session}");
    std::fs::write(env.socket_dir.join(format!("{key}.pid")), std::process::id().to_string())
        .unwrap();
    std::fs::write(env.socket_dir.join(format!("{key}.stream")), port.to_string()).unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).to_string();
        let key = head
            .lines()
            .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
            .unwrap()
            .trim()
            .to_owned();
        let accept = {
            use sha1::Digest as _;
            let mut hasher = sha1::Sha1::new();
            hasher.update(key.as_bytes());
            hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
            base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
        };
        write!(
            stream,
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .unwrap();
        let send = |stream: &mut TcpStream, value: Value| {
            let payload = value.to_string().into_bytes();
            let mut frame = vec![0x81];
            if payload.len() < 126 {
                frame.push(payload.len() as u8);
            } else if payload.len() <= usize::from(u16::MAX) {
                frame.push(126);
                frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            } else {
                frame.push(127);
                frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
            }
            frame.extend_from_slice(&payload);
            stream.write_all(&frame).unwrap();
        };
        send(
            &mut stream,
            json!({"type":"status","viewportWidth":1280,"viewportHeight":720}),
        );
        for data in frames {
            send(
                &mut stream,
                json!({"type":"frame","data":data,
                       "metadata":{"deviceWidth":1280,"deviceHeight":720}}),
            );
        }
        // Echo client messages (unmasked) to the test.
        loop {
            let mut head = [0u8; 2];
            if stream.read_exact(&mut head).is_err() {
                return;
            }
            let mut len = (head[1] & 0x7F) as usize;
            if len == 126 {
                let mut ext = [0u8; 2];
                stream.read_exact(&mut ext).unwrap();
                len = u16::from_be_bytes(ext) as usize;
            }
            let mut mask = [0u8; 4];
            stream.read_exact(&mut mask).unwrap();
            let mut payload = vec![0u8; len];
            stream.read_exact(&mut payload).unwrap();
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            if head[0] & 0x0F == 0x1 {
                if let Ok(value) = serde_json::from_slice(&payload) {
                    let _ = tx.send(value);
                }
            }
        }
    });
    rx
}

fn call(env: &Env, req: &ControllerRequest) -> ControllerResponse {
    route_in(env, req).expect("browser-live route")
}

#[test]
fn ignores_foreign_routes() {
    let fx = fixture("s1");
    assert!(route_in(&fx.env, &request("GET", "/mobile/bootstrap", "a")).is_none());
}

#[test]
fn state_reports_unavailable_without_a_daemon_and_404_for_unknown_session() {
    let fx = fixture("s1");
    let mut req = request("GET", "/mobile/browser-live/state", "a");
    req.query.insert("session_id".into(), "s1".into());
    let response = call(&fx.env, &req);
    assert_eq!(response.status, 200);
    assert_eq!(response.body["available"], false);

    req.query.insert("session_id".into(), "nope".into());
    assert_eq!(call(&fx.env, &req).status, 404);
    req.query.insert("session_id".into(), "../etc".into());
    assert_eq!(call(&fx.env, &req).status, 400);
}

/// A real 1280x720 JPEG (a noisy gradient) as base64, leaked so the fake
/// engine can take `&'static str`.
fn real_frame() -> &'static str {
    let (w, h) = (1280usize, 720usize);
    let mut rgb = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 3;
            rgb[i] = (x * 255 / w) as u8;
            rgb[i + 1] = (y * 255 / h) as u8;
            rgb[i + 2] = ((x * 7 + y * 13) % 251) as u8;
        }
    }
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 92)
        .encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    Box::leak(base64::engine::general_purpose::STANDARD.encode(jpeg).into_boxed_str())
}

#[test]
fn relay_viewers_get_a_compact_frame_with_the_page_size() {
    let session = format!("compact-{}", uuid::Uuid::new_v4().simple());
    let fx = fixture(&session);
    let original = real_frame();
    let _rx = fake_engine(&fx.env, &session, vec![original]);
    let frame_for = |id: Option<&str>, profile: Option<&str>| {
        let mut req = request("GET", "/mobile/browser-live/frame", "a");
        req.id = id.map(str::to_owned);
        req.query.insert("session_id".into(), session.clone());
        req.query.insert("wait_ms".into(), "3000".into());
        if let Some(profile) = profile {
            req.query.insert("profile".into(), profile.into());
        }
        call(&fx.env, &req).body
    };

    let direct = frame_for(Some("direct:1"), None);
    assert_eq!(direct["jpegBase64"], original);
    assert_eq!(direct["compact"], false);

    let relay = frame_for(Some("relay:ns:1:7"), None);
    assert_eq!(relay["compact"], true);
    assert_eq!((relay["width"].clone(), relay["height"].clone()), (json!(1280), json!(720)));
    let compact = relay["jpegBase64"].as_str().unwrap();
    assert!(compact.len() < original.len() / 2, "{} vs {}", compact.len(), original.len());
    let jpeg = base64::engine::general_purpose::STANDARD.decode(compact).unwrap();
    let mut decoder = jpeg_decoder::Decoder::new(&jpeg[..]);
    decoder.read_info().unwrap();
    let info = decoder.info().unwrap();
    assert_eq!((info.width, info.height), (960, 540));
    // The same frame is compacted once and served from the cache.
    assert_eq!(frame_for(Some("relay:ns:1:8"), None)["jpegBase64"], compact);

    assert_eq!(frame_for(Some("relay:ns:1:9"), Some("full"))["jpegBase64"], original);
    assert_eq!(frame_for(None, Some("compact"))["compact"], true);
    let mut bad = request("GET", "/mobile/browser-live/frame", "a");
    bad.query.insert("session_id".into(), session.clone());
    bad.query.insert("profile".into(), "huge".into());
    assert_eq!(call(&fx.env, &bad).status, 400);
}

#[test]
fn frame_long_poll_returns_newest_frame_then_unchanged() {
    let session = format!("frame-{}", uuid::Uuid::new_v4().simple());
    let fx = fixture(&session);
    let _rx = fake_engine(&fx.env, &session, vec!["AAAA", "QkJC"]);
    let mut req = request("GET", "/mobile/browser-live/frame", "a");
    req.query.insert("session_id".into(), session.clone());
    req.query.insert("wait_ms".into(), "3000".into());
    // Wait until both frames have arrived (latest wins).
    let mut body = Value::Null;
    for _ in 0..20 {
        body = call(&fx.env, &req).body;
        if body["jpegBase64"] == "QkJC" {
            break;
        }
    }
    assert_eq!(body["jpegBase64"], "QkJC");
    assert_eq!(body["width"], 1280);
    let seq = body["seq"].as_u64().unwrap();

    req.query.insert("after_seq".into(), seq.to_string());
    req.query.insert("wait_ms".into(), "50".into());
    let body = call(&fx.env, &req).body;
    assert_eq!(body["unchanged"], true);
    assert_eq!(body["seq"], seq);
}

#[test]
fn takeover_is_exclusive_and_gates_input() {
    let session = format!("lease-{}", uuid::Uuid::new_v4().simple());
    let fx = fixture(&session);
    let rx = fake_engine(&fx.env, &session, vec![]);

    // Input without a lease is refused.
    let mut input_req = request("POST", "/mobile/browser-live/input", "phone");
    input_req.body = json!({"sessionID": session, "leaseID": "x",
        "events": [{"kind":"pointer","action":"move","x":1,"y":2}]});
    let response = call(&fx.env, &input_req);
    assert_eq!(response.status, 409);
    assert_eq!(response.body["code"], "control_not_held");

    let mut begin = request("POST", "/mobile/browser-takeover", "phone");
    begin.body = json!({"sessionID": session});
    let lease = call(&fx.env, &begin);
    assert_eq!(lease.status, 200, "{:?}", lease.body);
    let lease_id = lease.body["leaseID"].as_str().unwrap().to_owned();

    // A second Controller cannot take it.
    let mut other = request("POST", "/mobile/browser-takeover", "mac");
    other.body = json!({"sessionID": session});
    let conflict = call(&fx.env, &other);
    assert_eq!(conflict.status, 409);
    assert_eq!(conflict.body["code"], "control_held");

    // The holder re-taking renews the same lease.
    let renewed = call(&fx.env, &begin);
    assert_eq!(renewed.body["leaseID"], lease_id.as_str());

    // The holder's input reaches the engine, translated.
    input_req.body = json!({"sessionID": session, "leaseID": lease_id, "events": [
        {"kind":"pointer","action":"down","x":10.4,"y":20,"button":"left"},
        {"kind":"text","value":"hi"}
    ]});
    let response = call(&fx.env, &input_req);
    assert_eq!(response.status, 200, "{:?}", response.body);
    let first = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(first["type"], "input_mouse");
    assert_eq!(first["eventType"], "mousePressed");
    assert_eq!(first["x"], 10.0);
    assert_eq!(first["clickCount"], 1);
    let typed: Vec<Value> = (0..4)
        .map(|_| rx.recv_timeout(Duration::from_secs(3)).unwrap())
        .collect();
    assert_eq!(typed[0]["eventType"], "keyDown");
    assert_eq!(typed[0]["text"], "h");
    assert_eq!(typed[1]["eventType"], "keyUp");
    assert_eq!(typed[2]["text"], "i");

    // Another Controller's input with the right lease id is still refused.
    let mut foreign = input_req.clone();
    foreign.principal = principal("mac");
    assert_eq!(call(&fx.env, &foreign).status, 409);

    // Only the holder (or the lease id) ends it; ending is idempotent.
    let mut end_other = request("POST", "/mobile/browser-takeover-end", "mac");
    end_other.body = json!({"sessionID": session});
    assert_eq!(call(&fx.env, &end_other).status, 409);
    let mut end = request("POST", "/mobile/browser-takeover-end", "phone");
    end.body = json!({"sessionID": session, "leaseID": lease_id});
    assert_eq!(call(&fx.env, &end).status, 200);
    assert_eq!(call(&fx.env, &end).status, 200);
    assert!(read_lease(&fx.env, &session).is_none());
}

#[test]
fn state_reports_a_fresh_takeover_request_and_ignores_a_stale_one() {
    let fx = fixture("s1");
    let path = fx.env.session_dir("s1").join(REQUEST_FILE);
    let mut req = request("GET", "/mobile/browser-live/state", "phone");
    req.query.insert("session_id".into(), "s1".into());
    assert_eq!(call(&fx.env, &req).body["takeoverRequest"], Value::Null);

    std::fs::write(
        &path,
        json!({"requestID": "r1", "reason": "Sign in to GitHub", "requestedAtUnixMs": unix_ms()})
            .to_string(),
    )
    .unwrap();
    let body = call(&fx.env, &req).body;
    assert_eq!(body["takeoverRequest"]["reason"], "Sign in to GitHub");
    assert_eq!(body["takeoverRequest"]["requestID"], "r1");

    std::fs::write(
        &path,
        json!({"requestID": "r2", "reason": "old", "requestedAtUnixMs": 1}).to_string(),
    )
    .unwrap();
    assert_eq!(call(&fx.env, &req).body["takeoverRequest"], Value::Null);
}

#[test]
fn takeover_requires_a_live_browser() {
    let fx = fixture("s1");
    let mut begin = request("POST", "/mobile/browser-takeover", "phone");
    begin.body = json!({"sessionID": "s1"});
    let response = call(&fx.env, &begin);
    assert_eq!(response.status, 409);
    assert_eq!(response.body["code"], "no_browser");
}

#[test]
fn expired_lease_is_not_live() {
    let fx = fixture("s1");
    let lease = Lease {
        lease_id: "l".into(),
        holder: "h".into(),
        started_at_ms: 1,
        expires_at_ms: 2,
    };
    write_lease(&fx.env, "s1", &lease).unwrap();
    assert!(read_lease(&fx.env, "s1").is_some());
    assert!(live_lease(&fx.env, "s1").is_none());
}

#[test]
fn translate_rejects_malformed_events() {
    for bad in [
        json!({"kind":"pointer","action":"move"}),
        json!({"kind":"pointer","action":"teleport","x":1,"y":1}),
        json!({"kind":"pointer","action":"down","x":1,"y":1,"button":"thumb"}),
        json!({"kind":"key","action":"down"}),
        json!({"kind":"key","action":"press","key":"a"}),
        json!({"kind":"cdp","method":"Runtime.evaluate"}),
    ] {
        assert!(translate_event(&bad).is_err(), "{bad}");
    }
    let wheel = translate_event(&json!({"kind":"pointer","action":"wheel","x":5,"y":5,"dy":120}))
        .unwrap();
    assert_eq!(wheel[0]["eventType"], "mouseWheel");
    assert_eq!(wheel[0]["deltaY"], 120.0);
    let enter = translate_event(&json!({"kind":"key","action":"down","key":"Enter"})).unwrap();
    assert_eq!(enter[0]["windowsVirtualKeyCode"], 13);
    let newline = translate_event(&json!({"kind":"text","value":"a\nb"})).unwrap();
    assert_eq!(newline.len(), 6);
    assert_eq!(newline[2]["key"], "Enter");
    assert!(translate_event(&json!({"kind":"text","value":"x".repeat(MAX_TEXT_CHARS + 1)})).is_err());
}

/// End to end against the real pinned engine. Run with
/// `cargo test -p unpeel-core browser_live::tests::real_engine -- --ignored`
/// (needs Chrome and an installed agent-browser).
#[test]
#[ignore]
fn real_engine_streams_frames_and_accepts_takeover_input() {
    let engine = crate::browser_engine::resolve(&crate::app_paths::unpeel_home())
        .expect("agent-browser installed");
    let session = format!("live{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let mut fx = fixture(&session);
    fx.env.engine_home = Some(crate::app_paths::unpeel_home());
    let run = |args: &[&str]| {
        let output = std::process::Command::new(&engine)
            .args(args)
            .env("AGENT_BROWSER_NATIVE", "1")
            .env("AGENT_BROWSER_SESSION", format!("unpeel-{session}"))
            .env("AGENT_BROWSER_SOCKET_DIR", &fx.env.socket_dir)
            .output()
            .expect("engine runs");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    run(&["open", "data:text/html,<body style='height:5000px'><h1>live</h1></body>"]);
    // Browser MCP switches streaming off at launch; watching switches it on.
    run(&["stream", "disable"]);
    assert!(engine_stream_port(&fx.env, &session).is_none(), "stream is off");
    let mut state_req = request("GET", "/mobile/browser-live/state", "phone");
    state_req.query.insert("session_id".into(), session.clone());
    assert_eq!(call(&fx.env, &state_req).body["available"], true);

    let mut frame_req = request("GET", "/mobile/browser-live/frame", "phone");
    frame_req.query.insert("session_id".into(), session.clone());
    frame_req.query.insert("wait_ms".into(), "5000".into());
    let frame = call(&fx.env, &frame_req);
    assert_eq!(frame.status, 200, "{:?}", frame.body);
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(frame.body["jpegBase64"].as_str().expect("a frame"))
        .unwrap();
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "JPEG magic");

    let mut begin = request("POST", "/mobile/browser-takeover", "phone");
    begin.body = json!({"sessionID": session});
    let lease = call(&fx.env, &begin);
    assert_eq!(lease.status, 200, "{:?}", lease.body);
    let lease_id = lease.body["leaseID"].as_str().unwrap().to_owned();

    let mut input = request("POST", "/mobile/browser-live/input", "phone");
    input.body = json!({"sessionID": session, "leaseID": lease_id, "events": [
        {"kind":"pointer","action":"wheel","x":200,"y":200,"dy":600}
    ]});
    assert_eq!(call(&fx.env, &input).status, 200);
    let mut scrolled = String::new();
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(150));
        scrolled = run(&["eval", "window.scrollY"]);
        if scrolled != "0" {
            break;
        }
    }
    assert_ne!(scrolled, "0", "stream input scrolled the page");

    // Drag-select: press, move with the button held, release.
    run(&["eval", "window.scrollTo(0,0); document.body.innerHTML = \
        '<p style=\"font:32px monospace;margin:40px\">select these words please</p>'; 1"]);
    input.body = json!({"sessionID": session, "leaseID": lease_id, "events": [
        {"kind":"pointer","action":"move","x":45,"y":60},
        {"kind":"pointer","action":"down","x":45,"y":60,"button":"left"},
        {"kind":"pointer","action":"move","x":200,"y":62,"button":"left"},
        {"kind":"pointer","action":"move","x":420,"y":62,"button":"left"},
        {"kind":"pointer","action":"up","x":420,"y":62,"button":"left"}
    ]});
    assert_eq!(call(&fx.env, &input).status, 200);
    let mut selected = String::new();
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(150));
        selected = run(&["eval", "window.getSelection().toString()"]);
        if selected.len() > 4 {
            break;
        }
    }
    run(&["close"]);
    assert!(selected.contains("these"), "drag selected text: {selected:?}");
}
