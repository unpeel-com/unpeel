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
    let root = std::path::PathBuf::from("/tmp").join(format!(
        "ubl-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    ));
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
    let messages = frames
        .into_iter()
        .map(|data| {
            json!({"type":"frame","data":data,
                   "metadata":{"deviceWidth":1280,"deviceHeight":720}})
        })
        .collect();
    fake_engine_messages(env, session, messages)
}

/// Accepts the WebSocket upgrade on `stream` (server side).
fn accept_upgrade(stream: &mut TcpStream) {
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
}

/// Like `fake_engine`, but sends arbitrary engine `messages` after status.
fn fake_engine_messages(env: &Env, session: &str, messages: Vec<Value>) -> mpsc::Receiver<Value> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let key = format!("unpeel-{session}");
    std::fs::write(
        env.socket_dir.join(format!("{key}.pid")),
        std::process::id().to_string(),
    )
    .unwrap();
    std::fs::write(
        env.socket_dir.join(format!("{key}.stream")),
        port.to_string(),
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        accept_upgrade(&mut stream);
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
        for message in messages {
            send(&mut stream, message);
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
    Box::leak(
        base64::engine::general_purpose::STANDARD
            .encode(jpeg)
            .into_boxed_str(),
    )
}

/// A small solid-color JPEG as base64, leaked for `fake_engine`.
fn tiny_jpeg(shade: u8) -> &'static str {
    let (w, h) = (32usize, 18usize); // 16:9, the shape its metadata claims
    let rgb = vec![shade; w * h * 3];
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 80)
        .encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    Box::leak(
        base64::engine::general_purpose::STANDARD
            .encode(jpeg)
            .into_boxed_str(),
    )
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
    assert_eq!(
        (relay["width"].clone(), relay["height"].clone()),
        (json!(1280), json!(720))
    );
    let compact = relay["jpegBase64"].as_str().unwrap();
    assert!(
        compact.len() < original.len() / 2,
        "{} vs {}",
        compact.len(),
        original.len()
    );
    let jpeg = base64::engine::general_purpose::STANDARD
        .decode(compact)
        .unwrap();
    let mut decoder = jpeg_decoder::Decoder::new(&jpeg[..]);
    decoder.read_info().unwrap();
    let info = decoder.info().unwrap();
    assert_eq!((info.width, info.height), (960, 540));
    // The same frame is compacted once and served from the cache.
    assert_eq!(frame_for(Some("relay:ns:1:8"), None)["jpegBase64"], compact);

    assert_eq!(
        frame_for(Some("relay:ns:1:9"), Some("full"))["jpegBase64"],
        original
    );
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
    let (first, second) = (tiny_jpeg(10), tiny_jpeg(200));
    let _rx = fake_engine(&fx.env, &session, vec![first, second]);
    let mut req = request("GET", "/mobile/browser-live/frame", "a");
    req.query.insert("session_id".into(), session.clone());
    req.query.insert("wait_ms".into(), "3000".into());
    // Wait until both frames have arrived (latest wins).
    // Poll against a deadline, not a fixed count: a slow runner delivers
    // the second frame later than the first answers come back.
    let mut body = Value::Null;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        body = call(&fx.env, &req).body;
        if body["jpegBase64"] == second {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(body["jpegBase64"], second);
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
fn another_controller_can_take_control_on_purpose() {
    let session = format!("force-{}", uuid::Uuid::new_v4().simple());
    let fx = fixture(&session);
    let _rx = fake_engine(&fx.env, &session, vec![]);

    let mut phone = request("POST", "/mobile/browser-takeover", "phone");
    phone.body = json!({"sessionID": session});
    let phone_lease = call(&fx.env, &phone).body["leaseID"]
        .as_str()
        .unwrap()
        .to_owned();

    // Without force the Mac is refused; with force it gets a new lease.
    let mut mac = request("POST", "/mobile/browser-takeover", "mac");
    mac.body = json!({"sessionID": session});
    assert_eq!(call(&fx.env, &mac).status, 409);
    mac.body = json!({"sessionID": session, "force": true});
    let taken = call(&fx.env, &mac);
    assert_eq!(taken.status, 200, "{:?}", taken.body);
    let mac_lease = taken.body["leaseID"].as_str().unwrap().to_owned();
    assert_ne!(mac_lease, phone_lease);

    // The phone's old lease no longer drives the browser.
    let mut input = request("POST", "/mobile/browser-live/input", "phone");
    input.body = json!({"sessionID": session, "leaseID": phone_lease,
        "events": [{"kind":"pointer","action":"move","x":1,"y":2}]});
    assert_eq!(call(&fx.env, &input).status, 409);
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
        last_seen_ms: 1,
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
    let wheel =
        translate_event(&json!({"kind":"pointer","action":"wheel","x":5,"y":5,"dy":120})).unwrap();
    assert_eq!(wheel[0]["eventType"], "mouseWheel");
    assert_eq!(wheel[0]["deltaY"], 120.0);
    let enter = translate_event(&json!({"kind":"key","action":"down","key":"Enter"})).unwrap();
    assert_eq!(enter[0]["windowsVirtualKeyCode"], 13);
    let newline = translate_event(&json!({"kind":"text","value":"a\nb"})).unwrap();
    assert_eq!(newline.len(), 6);
    assert_eq!(newline[2]["key"], "Enter");
    assert!(
        translate_event(&json!({"kind":"text","value":"x".repeat(MAX_TEXT_CHARS + 1)})).is_err()
    );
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
    run(&[
        "open",
        "data:text/html,<body style='height:5000px'><h1>live</h1></body>",
    ]);
    // Browser MCP switches streaming off at launch; watching switches it on.
    run(&["stream", "disable"]);
    assert!(
        engine_stream_port(&fx.env, &session).is_none(),
        "stream is off"
    );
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
    run(&[
        "eval",
        "window.scrollTo(0,0); document.body.innerHTML = \
        '<p style=\"font:32px monospace;margin:40px\">select these words please</p>'; 1",
    ]);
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
    assert!(
        selected.contains("these"),
        "drag selected text: {selected:?}"
    );
}

#[test]
fn a_frame_reports_the_page_size_its_pixels_show() {
    let mut shared = Shared::default();
    // Metadata and pixels agree: metadata wins (it is page space).
    assert_eq!(
        frame_page_size((1280, 720), (1280, 720), &mut shared),
        (1280, 720)
    );
    assert_eq!(
        frame_page_size((1280, 720), (2560, 1440), &mut shared),
        (1280, 720)
    );
    assert!(!shared.measure_wanted);
    // A resized window: the engine still says 1280x720 while the JPEG shows
    // a 1343x848 page scaled to 1140x720. Ask for a measurement; meanwhile
    // report the JPEG's own (right-shaped) size.
    assert_eq!(
        frame_page_size((1280, 720), (1140, 720), &mut shared),
        (1140, 720)
    );
    assert!(shared.measure_wanted);
    shared.page_size = Some((1343, 848));
    assert_eq!(
        frame_page_size((1280, 720), (1140, 720), &mut shared),
        (1343, 848)
    );
    // A stale measurement of another shape is never used.
    assert_eq!(
        frame_page_size((1280, 720), (720, 1280), &mut shared),
        (720, 1280)
    );
    assert_eq!(parse_page_size("\"1343x848\"\n"), Some((1343, 848)));
    assert_eq!(parse_page_size("1343x848"), Some((1343, 848)));
    for bad in ["", "x", "0x848", "99999x1", "abc", "1343"] {
        assert_eq!(parse_page_size(bad), None, "{bad}");
    }
}

/// What a phone does: map a tap from the frame's reported size, click, then
/// type. Run with `--ignored` on a machine with the browser engine.
#[test]
#[ignore]
fn real_engine_tap_focuses_a_field_and_typing_reaches_it() {
    let engine = crate::browser_engine::resolve(&crate::app_paths::unpeel_home())
        .expect("agent-browser installed");
    let session = format!("tap{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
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
    run(&[
        "open",
        "data:text/html,<body style='margin:0'><input id=f style='position:absolute;left:0;top:0;width:100vw;height:50vh;font-size:40px'></body>",
    ]);
    run(&["stream", "disable"]);
    let mut frame_req = request("GET", "/mobile/browser-live/frame", "phone");
    frame_req.query.insert("session_id".into(), session.clone());
    frame_req.query.insert("wait_ms".into(), "5000".into());
    let frame = call(&fx.env, &frame_req);
    assert_eq!(frame.status, 200, "{:?}", frame.body);
    let (w, h) = (
        frame.body["width"].as_f64().unwrap(),
        frame.body["height"].as_f64().unwrap(),
    );
    let css = run(&["eval", "innerWidth + 'x' + innerHeight"]);
    eprintln!("frame {w}x{h}, page {css}");
    // The frame's size is page space: within a pixel of the real viewport
    // (once measured, if the engine's metadata disagreed with the pixels).
    let mut sized = (w, h);
    for _ in 0..30 {
        if css.trim_matches('"') == format!("{}x{}", sized.0, sized.1) {
            break;
        }
        thread::sleep(Duration::from_millis(100));
        let again = call(&fx.env, &frame_req);
        sized = (
            again.body["width"].as_f64().unwrap_or(0.0),
            again.body["height"].as_f64().unwrap_or(0.0),
        );
    }
    assert_eq!(
        css.trim_matches('"'),
        format!("{}x{}", sized.0, sized.1),
        "frame size is page space"
    );
    let (w, h) = sized;

    let mut begin = request("POST", "/mobile/browser-takeover", "phone");
    begin.body = json!({"sessionID": session});
    let lease = call(&fx.env, &begin);
    let lease_id = lease.body["leaseID"].as_str().unwrap().to_owned();
    // A tap a quarter of the way down the frame: inside the field only if
    // frame coordinates are page coordinates.
    let (x, y) = (w / 2.0, h / 4.0);
    // As a Mac sends it: press and release in separate requests. The press
    // must go straight through (no focus check between press and release,
    // which would turn clicks into slow presses and stall drag-selects);
    // the release reports what took focus.
    let mut input = request("POST", "/mobile/browser-live/input", "phone");
    input.body = json!({"sessionID": session, "leaseID": lease_id, "events": [
        {"kind":"pointer","action":"move","x":x,"y":y},
        {"kind":"pointer","action":"down","x":x,"y":y,"button":"left","clicks":1}
    ]});
    let pressed_at = std::time::Instant::now();
    let pressed = call(&fx.env, &input);
    let press_took = pressed_at.elapsed();
    assert_eq!(pressed.status, 200);
    assert!(pressed.body.get("focus").is_none(), "{:?}", pressed.body);
    assert!(
        press_took < Duration::from_millis(60),
        "press took {press_took:?}"
    );
    input.body = json!({"sessionID": session, "leaseID": lease_id, "events": [
        {"kind":"pointer","action":"up","x":x,"y":y,"button":"left","clicks":1}
    ]});
    let released = call(&fx.env, &input);
    assert_eq!(released.status, 200);
    assert_eq!(released.body["focus"], "editable", "{:?}", released.body);
    thread::sleep(Duration::from_millis(400));
    let focused = run(&[
        "eval",
        "document.activeElement && document.activeElement.id",
    ]);
    input.body = json!({"sessionID": session, "leaseID": lease_id, "events": [
        {"kind":"text","value":"hi there"}
    ]});
    assert_eq!(call(&fx.env, &input).status, 200);
    let mut value = String::new();
    for _ in 0..20 {
        thread::sleep(Duration::from_millis(150));
        value = run(&["eval", "document.getElementById('f').value"]);
        if value.contains("hi") {
            break;
        }
    }
    run(&["close"]);
    assert!(
        focused.contains('f'),
        "the tap focused the field: {focused:?} (frame {w}x{h}, page {css})"
    );
    assert!(
        value.contains("hi there"),
        "typing reached the field: {value:?}"
    );
}

#[test]
fn frames_that_are_not_bounded_jpegs_are_never_served() {
    let session = format!("bad-{}", uuid::Uuid::new_v4().simple());
    let fx = fixture(&session);
    // A 65535x65535 header in a few hundred bytes (a decode bomb), a PNG
    // signature, and plain garbage: all dropped; the valid frame after them
    // is the only one any viewer ever sees.
    let mut bomb = base64::engine::general_purpose::STANDARD
        .decode(tiny_jpeg(90))
        .unwrap();
    let sof = bomb
        .windows(2)
        .position(|w| w == [0xFF, 0xC0])
        .expect("SOF0");
    bomb[sof + 5..sof + 9].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    let bomb: &'static str = Box::leak(
        base64::engine::general_purpose::STANDARD
            .encode(bomb)
            .into_boxed_str(),
    );
    let png: &'static str = Box::leak(
        base64::engine::general_purpose::STANDARD
            .encode(b"\x89PNG\r\n\x1a\nxxxxxxxxxxxxxxxx")
            .into_boxed_str(),
    );
    let good = tiny_jpeg(30);
    let _rx = fake_engine(&fx.env, &session, vec![bomb, png, "QkJC", good]);
    for (id, profile) in [
        (Some("direct:1"), "full"),
        (Some("relay:ns:1:2"), "compact"),
    ] {
        let mut req = request("GET", "/mobile/browser-live/frame", "a");
        req.id = id.map(str::to_owned);
        req.query.insert("session_id".into(), session.clone());
        req.query.insert("wait_ms".into(), "3000".into());
        req.query.insert("profile".into(), profile.into());
        let body = call(&fx.env, &req).body;
        // Frame numbers are clock-seeded and only grow (they survive stream
        // and Host restarts); the invalid frames were skipped, not served.
        assert!(
            body["seq"].as_u64().is_some_and(|seq| seq > 1_000_000),
            "{body}"
        );
        let data = body["jpegBase64"].as_str().expect("a frame");
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(data)
            .unwrap();
        assert!(compact::validate_jpeg(&jpeg).is_some());
        if profile == "full" {
            assert_eq!(data, good);
        }
    }
}

#[test]
fn frame_and_state_carry_the_engine_reported_page_url() {
    let session = format!("url-{}", uuid::Uuid::new_v4().simple());
    let fx = fixture(&session);
    let frame = tiny_jpeg(120);
    let _rx = fake_engine_messages(
        &fx.env,
        &session,
        vec![
            json!({"type":"tabs","timestamp":1,"tabs":[
                {"active":false,"tabId":"t0","url":"https://other.example/","title":"x"},
                {"active":true,"tabId":"t1","url":"https://user:secret@accounts.example.com/login?next=1","title":"Sign in"}
            ]}),
            json!({"type":"frame","data":frame,
                   "metadata":{"deviceWidth":1280,"deviceHeight":720}}),
        ],
    );
    let mut req = request("GET", "/mobile/browser-live/frame", "a");
    req.query.insert("session_id".into(), session.clone());
    req.query.insert("wait_ms".into(), "3000".into());
    let body = call(&fx.env, &req).body;
    assert_eq!(body["jpegBase64"], frame);
    assert_eq!(body["url"], "https://accounts.example.com/login?next=1");

    let mut state_req = request("GET", "/mobile/browser-live/state", "a");
    state_req.query.insert("session_id".into(), session.clone());
    assert_eq!(
        call(&fx.env, &state_req).body["url"],
        "https://accounts.example.com/login?next=1"
    );

    // A later navigation message updates it.
    let viewer = hub_viewer(&session).expect("viewer");
    let mut seq = 0;
    apply_engine_message(
        &viewer,
        &json!({"type":"url","url":"https://evil.example/\u{202E}gpj.exe"}),
        &mut seq,
    );
    assert_eq!(
        viewer.url().as_deref(),
        Some("https://evil.example/gpj.exe")
    );
}

#[test]
fn state_url_is_null_without_a_viewer() {
    let fx = fixture("s1");
    let mut req = request("GET", "/mobile/browser-live/state", "a");
    req.query.insert("session_id".into(), "s1".into());
    assert_eq!(call(&fx.env, &req).body["url"], Value::Null);
}

#[test]
fn page_urls_lose_userinfo_and_are_capped() {
    assert_eq!(
        sanitize_page_url("https://a:b@example.com:8443/p@th?q=@#x").as_deref(),
        Some("https://example.com:8443/p@th?q=@#x")
    );
    assert_eq!(
        sanitize_page_url("http://user@host/").as_deref(),
        Some("http://host/")
    );
    assert_eq!(
        sanitize_page_url("https://example.com/a\nb\u{200B}c").as_deref(),
        Some("https://example.com/abc")
    );
    assert_eq!(
        sanitize_page_url("about:blank").as_deref(),
        Some("about:blank")
    );
    assert_eq!(sanitize_page_url("   "), None);
    let long = format!("data:text/html,{}", "x".repeat(10_000));
    assert_eq!(sanitize_page_url(&long).unwrap().chars().count(), 2_048);
}

#[test]
fn takeover_reasons_are_sanitized_everywhere() {
    assert_eq!(
        sanitize_takeover_reason("  Sign in\n\nto   GitHub\u{2028}now\t "),
        "Sign in to GitHub now"
    );
    // Bidi overrides/isolates, zero-width characters, and controls vanish.
    assert_eq!(
        sanitize_takeover_reason(
            "Pay \u{202E}001$\u{202C} \u{2066}x\u{2069}\u{200B}\u{FEFF}\u{7}!"
        ),
        "Pay 001$ x!"
    );
    let capped = sanitize_takeover_reason(&"word ".repeat(200));
    assert!(capped.chars().count() <= TAKEOVER_REASON_MAX_CHARS);
    assert!(!capped.ends_with(' '));
    assert_eq!(sanitize_takeover_reason("\u{202E}\n "), "");

    // A request file written directly (bypassing the MCP tool) is
    // sanitized on read, and a malformed request id reads as no request.
    let fx = fixture("s1");
    let path = fx.env.session_dir("s1").join(REQUEST_FILE);
    let long = format!("Sign\u{202E} in\n{}", "y".repeat(5_000));
    std::fs::write(
        &path,
        json!({"requestID": "r1", "reason": long, "requestedAtUnixMs": unix_ms()}).to_string(),
    )
    .unwrap();
    let request = read_request(&fx.env.session_dir("s1")).expect("fresh request");
    let reason = request["reason"].as_str().unwrap();
    assert!(reason.starts_with("Sign in y"));
    assert_eq!(reason.chars().count(), TAKEOVER_REASON_MAX_CHARS);
    std::fs::write(
        &path,
        json!({"requestID": "r1\n<script>", "reason": "x", "requestedAtUnixMs": unix_ms()})
            .to_string(),
    )
    .unwrap();
    assert!(read_request(&fx.env.session_dir("s1")).is_none());
    std::fs::write(
        &path,
        json!({"requestID": "r2", "reason": "\u{200B}", "requestedAtUnixMs": unix_ms()})
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        read_request(&fx.env.session_dir("s1")).unwrap()["reason"],
        DEFAULT_TAKEOVER_REASON
    );
}

#[test]
fn one_input_request_translates_to_a_bounded_message_count() {
    let text = json!({"kind":"text","value":"x".repeat(MAX_TEXT_CHARS)});
    // One full text event is 2 × 2048 = 4096 messages: allowed.
    assert_eq!(
        translate_events(std::slice::from_ref(&text)).unwrap().len(),
        MAX_INPUT_MESSAGES
    );
    let two = vec![
        text.clone(),
        json!({"kind":"pointer","action":"move","x":1,"y":1}),
    ];
    assert!(translate_events(&two).is_err());
    assert!(translate_events(&vec![text; MAX_INPUT_EVENTS]).is_err());
}

/// A loopback socket pair whose server side completed the upgrade and then
/// never reads: a stand-in for a hung renderer.
fn stalled_engine() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        accept_upgrade(&mut stream);
        tx.send(stream).unwrap();
    });
    let client = connect_engine(port).expect("handshake");
    let server = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    (client, server)
}

#[test]
fn a_stalled_engine_cannot_block_writes_or_close() {
    let (client, _server) = stalled_engine();
    let viewer = Arc::new(Viewer::new(1, client).unwrap());

    // Writes to an engine that never reads fail within the write timeout
    // instead of blocking forever.
    let big = vec![json!({"type":"input_keyboard","text":"x".repeat(60_000)}); 64];
    let started = Instant::now();
    let mut failed = false;
    for _ in 0..200 {
        if viewer.send_all(&big).is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed, "the stalled socket eventually refuses writes");
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );

    // close() never waits on the writer lock: it returns while another
    // thread holds it, and shutting the socket down frees that writer.
    let (client, mut server) = stalled_engine();
    let viewer = Arc::new(Viewer::new(1, client).unwrap());
    let guard = viewer.writer.lock().unwrap();
    let (tx, rx) = mpsc::channel();
    let closer = Arc::clone(&viewer);
    thread::spawn(move || {
        closer.close("replaced");
        tx.send(()).unwrap();
    });
    rx.recv_timeout(Duration::from_secs(2))
        .expect("close returned while the writer lock was held");
    drop(guard);
    assert!(viewer.is_closed());
    let mut buf = [0u8; 1];
    server
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    assert_eq!(
        server.read(&mut buf).unwrap_or(0),
        0,
        "socket was shut down"
    );
}

fn answer(fx: &Fixture, session: &str, request_id: &str, value: &str) -> ControllerResponse {
    let mut req = request("POST", "/mobile/browser-input", "phone");
    req.body = json!({"sessionID": session, "requestID": request_id, "value": value});
    call(&fx.env, &req)
}

#[test]
fn a_person_answers_an_input_request_once_and_the_value_is_never_echoed() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture("s1");
    let dir = fx.env.session_dir("s1");
    let id = input::write_input_request_in(
        &dir,
        "Enter the 6-digit code Apple sent to your phone",
        InputKind::Code,
    )
    .unwrap();

    // Controllers see the request (never a value) in the state reply.
    let mut state_req = request("GET", "/mobile/browser-live/state", "phone");
    state_req.query.insert("session_id".into(), "s1".into());
    let shown = call(&fx.env, &state_req).body["inputRequest"].clone();
    assert_eq!(shown["requestID"], id.as_str());
    assert_eq!(shown["kind"], "code");
    assert!(input::input_request_pending_in(&dir));
    let mode = std::fs::metadata(dir.join(input::INPUT_REQUEST_FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    // A different request id is stale; the right one is accepted, and the
    // reply does not carry the value.
    let stale = answer(&fx, "s1", "other", "123456");
    assert_eq!(stale.status, 409);
    assert_eq!(stale.body["code"], "stale_request");
    let accepted = answer(&fx, "s1", &id, " 123 456 ");
    assert_eq!(accepted.status, 200, "{:?}", accepted.body);
    assert!(!accepted.body.to_string().contains("123"));
    let mode = std::fs::metadata(dir.join(input::INPUT_ANSWER_FILE))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    // Answered: the request stops showing, and a second answer is refused.
    assert!(!input::input_request_pending_in(&dir));
    assert_eq!(answer(&fx, "s1", &id, "999999").body["code"], "no_request");

    // The waiting call consumes it exactly once (code spaces dropped).
    assert_eq!(input::take_input_answer_in(&dir, "other"), None);
    assert_eq!(
        input::take_input_answer_in(&dir, &id).as_deref(),
        Some("123456")
    );
    assert!(!dir.join(input::INPUT_ANSWER_FILE).exists());
    assert_eq!(input::take_input_answer_in(&dir, &id), None);
}

#[test]
fn an_input_request_can_be_declined_and_a_stale_one_is_ignored() {
    let fx = fixture("s1");
    let dir = fx.env.session_dir("s1");
    let id = input::write_input_request_in(&dir, "Captcha text", InputKind::Text).unwrap();
    let mut dismiss = request("POST", "/mobile/browser-input-dismiss", "mac");
    dismiss.body = json!({"sessionID": "s1", "requestID": "other"});
    assert_eq!(call(&fx.env, &dismiss).body["dismissed"], false);
    dismiss.body = json!({"sessionID": "s1", "requestID": id});
    assert_eq!(call(&fx.env, &dismiss).body["dismissed"], true);
    assert!(!input::input_request_pending_in(&dir));

    // Empty and control-character values are refused.
    let id = input::write_input_request_in(&dir, "Captcha text", InputKind::Text).unwrap();
    assert_eq!(answer(&fx, "s1", &id, "   ").status, 400);
    assert_eq!(answer(&fx, "s1", &id, "a\u{7}b").status, 400);
    input::clear_input_request_in(&dir, &id);
    assert!(!input::input_request_pending_in(&dir));

    // A request whose writer died long ago reads as none.
    std::fs::write(
        dir.join(input::INPUT_REQUEST_FILE),
        json!({"requestID": "r1", "reason": "x", "kind": "code",
               "requestedAtUnixMs": unix_ms() - REQUEST_MAX_AGE_MS - 1000})
        .to_string(),
    )
    .unwrap();
    assert!(!input::input_request_pending_in(&dir));
    assert_eq!(answer(&fx, "s1", "r1", "1").body["code"], "no_request");
}

#[test]
fn a_lease_ends_when_its_holder_goes_silent() {
    let fx = fixture("s1");
    let now = unix_ms();
    let held = |last_seen_ms| Lease {
        lease_id: "l".into(),
        holder: principal_key(&principal("mac")),
        started_at_ms: now - 60_000,
        expires_at_ms: now + 600_000,
        last_seen_ms,
    };
    // Seen recently: still holds control.
    write_lease(&fx.env, "s1", &held(now - 5_000)).unwrap();
    assert!(live_lease(&fx.env, "s1").is_some());

    // Silent past the limit: ended, and the file is removed.
    write_lease(&fx.env, "s1", &held(now - HOLDER_SILENT_MS - 1_000)).unwrap();
    assert!(live_lease(&fx.env, "s1").is_none());
    assert!(read_lease(&fx.env, "s1").is_none());

    // The holder's poll keeps it alive; another device's poll does not.
    write_lease(&fx.env, "s1", &held(now - HOLDER_SEEN_WRITE_MS - 1_000)).unwrap();
    note_holder_seen(&fx.env, "s1", &principal("phone"));
    assert!(read_lease(&fx.env, "s1").unwrap().last_seen_ms < now);
    note_holder_seen(&fx.env, "s1", &principal("mac"));
    assert!(read_lease(&fx.env, "s1").unwrap().last_seen_ms >= now);

    // A lease written before the field counts from its start.
    std::fs::write(
        fx.env.session_dir("s1").join(LEASE_FILE),
        json!({"leaseID": "old", "holder": "h", "startedAtUnixMs": now - 120_000,
               "expiresAtUnixMs": now + 600_000})
        .to_string(),
    )
    .unwrap();
    assert!(live_lease(&fx.env, "s1").is_none());
}
