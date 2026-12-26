//! Integration tests for signed WS control (`attach`/`detach`/`input`/`resize`/`scroll`),
//! `AlreadyAttached` refusal (`TAKEOVER = false`), revoke teardown, and mid-flood reconnect.

#[cfg(test)]
mod suite {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Duration;

    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    use futures_util::{SinkExt, StreamExt};
    use pendant_herdr::HerdrClient;
    use serde_json::{json, Value};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::Message;

    use crate::pairing::{attach_message, grant_message, pair_message, Pairing, TestDevice};

    type Ws = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    fn write_exec(path: &Path, body: &str) {
        assert!(std::fs::write(path, body).is_ok());
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            assert!(std::fs::set_permissions(path, perms).is_ok());
        }
    }

    fn origin_req(
        url: &str,
        origin: &str,
    ) -> tokio_tungstenite::tungstenite::handshake::client::Request {
        let mut req = url.into_client_request().ok();
        if let Some(r) = req.as_mut() {
            if let Ok(v) = origin.parse() {
                r.headers_mut().insert("origin", v);
            }
        }
        match req {
            Some(r) => r,
            None => unreachable!("valid ws url"),
        }
    }

    async fn recv_json(ws: &mut Ws) -> Value {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next()).await;
        match msg {
            Ok(Some(Ok(Message::Text(t)))) => {
                serde_json::from_str(t.as_str()).unwrap_or(Value::Null)
            }
            other => unreachable!("expected ws text frame, got {other:?}"),
        }
    }

    async fn recv_until_type(ws: &mut Ws, want: &str) -> Value {
        for _ in 0..20 {
            let body = recv_json(ws).await;
            if body.get("type").and_then(Value::as_str) == Some(want) {
                return body;
            }
        }
        unreachable!("did not receive envelope type={want}");
    }

    async fn send_json(ws: &mut Ws, val: Value) {
        assert!(ws.send(Message::Text(val.to_string().into())).await.is_ok());
    }

    async fn spawn_bridge(script: &Path, pairing: Pairing) -> (String, String) {
        let sock_path = script.with_file_name("herdr.sock");
        let Ok(tcp) = TcpListener::bind("127.0.0.1:0").await else {
            unreachable!("loopback bind");
        };
        let Ok(addr) = tcp.local_addr() else {
            unreachable!("local_addr");
        };
        let state = crate::AppState {
            herdr: HerdrClient::with_herdr_bin(&sock_path, script),
            queue_cap: 8,
            bind: addr,
            serve_origin: None,
            pairing,
        };
        tokio::spawn(async move {
            drop(axum::serve(tcp, crate::app(state)).await);
        });
        (
            format!("ws://127.0.0.1:{}/v1/ws", addr.port()),
            format!("http://127.0.0.1:{}", addr.port()),
        )
    }

    fn setup_paired_device(pairing: &Pairing, id: &str) -> TestDevice {
        let dev = TestDevice::generate(id);
        let nonce = pairing.issue_nonce();
        let pub_b64 = dev.public_b64();
        let pair_sig = dev.sign_b64(&pair_message(&dev.id, &pub_b64, &nonce));
        assert!(pairing
            .pair(&dev.id, &pub_b64, &nonce, &pair_sig, false)
            .is_ok());
        open_device_grant(pairing, &dev);
        dev
    }

    fn open_device_grant(pairing: &Pairing, dev: &TestDevice) {
        if let Ok(ch) = pairing.issue_challenge("127.0.0.1") {
            let sig = dev.sign_b64(&grant_message(&dev.id, &ch));
            assert!(pairing.open_grant(&dev.id, &sig, &ch).is_ok());
        }
    }

    fn attach_payload(pairing: &Pairing, dev: &TestDevice, pane: &str) -> Value {
        let ch = pairing.issue_challenge("127.0.0.1").unwrap_or_default();
        let sig = dev.sign_b64(&attach_message(&dev.id, &ch));
        json!({"v":1,"pane":pane,"type":"attach","device_id":dev.id,"challenge":ch,"sig":sig})
    }

    async fn wait_file_contains(path: &Path, needle: &str) -> String {
        for _ in 0..100 {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if text.contains(needle) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::fs::read_to_string(path).unwrap_or_default()
    }

    fn str_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
        body.get(key).and_then(Value::as_str)
    }

    async fn check_unattached_and_bounds(ws: &mut Ws, pairing: &Pairing, dev: &TestDevice) {
        for op in ["input", "resize", "scroll"] {
            send_json(ws, json!({"v":1,"pane":"w1:p1","type":op})).await;
            let r = recv_until_type(ws, "refused").await;
            assert_eq!(str_field(&r, "op"), Some(op));
            assert_eq!(str_field(&r, "reason"), Some("unattached"));
        }
        send_json(ws, json!({"v":1,"pane":"w1:p1","type":"attach","device_id":dev.id,"challenge":"bad","sig":"bad"})).await;
        assert_eq!(
            str_field(&recv_until_type(ws, "refused").await, "op"),
            Some("attach")
        );
        send_json(ws, attach_payload(pairing, dev, "w1:p1")).await;
        assert_eq!(
            str_field(&recv_until_type(ws, "attached").await, "pane"),
            Some("w1:p1")
        );
        let over = STANDARD.encode(vec![b'x'; 4097]);
        for bad in [
            json!({"v":1,"pane":"w1:p1","type":"input","bytes":over}),
            json!({"v":1,"pane":"w1:p1","type":"resize","cols":501,"rows":24}),
            json!({"v":1,"pane":"w1:p1","type":"scroll","direction":"sideways","lines":5}),
        ] {
            send_json(ws, bad).await;
            assert_eq!(
                str_field(&recv_until_type(ws, "refused").await, "reason"),
                Some("invalid_payload")
            );
        }
    }

    #[tokio::test]
    async fn attach_control_bounds_detach_and_revoke() {
        let Some(dir) = tempfile::tempdir().ok() else {
            return;
        };
        let argv_log = dir.path().join("argv.log");
        let stdin_log = dir.path().join("stdin.ndjson");
        let script = dir.path().join("fake-herdr");
        let body = format!(
            "#!/bin/sh\nif [ \"$3\" = \"control\" ]; then\n  printf '%s\\n' \"$@\" >> {}\n  printf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":true,\"bytes\":\"G1tI\"}}'\n  cat >> {}\n  exit 0\nfi\nprintf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":true,\"bytes\":\"YQ==\"}}'\nsleep 30\n",
            shell_quote(&argv_log),
            shell_quote(&stdin_log),
        );
        write_exec(&script, &body);
        let pairing = Pairing::new();
        let dev = setup_paired_device(&pairing, "dev-p6");
        let (url, origin) = spawn_bridge(&script, pairing.clone()).await;
        let Ok((mut ws, _)) = tokio_tungstenite::connect_async(origin_req(&url, &origin)).await
        else {
            unreachable!("ws connect failed");
        };
        check_unattached_and_bounds(&mut ws, &pairing, &dev).await;
        exercise_writes_detach_and_revoke(&mut ws, &pairing, &dev, &argv_log, &stdin_log).await;
    }

    async fn verify_transcript_and_revoke(
        ws: &mut Ws,
        pairing: &Pairing,
        dev: &TestDevice,
        argv_log: &Path,
        stdin_log: &Path,
    ) {
        let argv = std::fs::read_to_string(argv_log).unwrap_or_default();
        assert!(argv.contains("control") && !argv.contains("--takeover"));
        let stdin = wait_file_contains(stdin_log, "terminal.release").await;
        for n in [
            "terminal.input",
            "terminal.resize",
            "terminal.scroll",
            "terminal.release",
        ] {
            assert!(stdin.contains(n), "missing {n}");
        }
        open_device_grant(pairing, dev);
        send_json(ws, attach_payload(pairing, dev, "w1:p1")).await;
        assert_eq!(
            str_field(&recv_until_type(ws, "attached").await, "type"),
            Some("attached")
        );
        pairing.host_revoke(&dev.id);
        send_json(
            ws,
            json!({"v":1,"pane":"w1:p1","type":"input","bytes":"YQ=="}),
        )
        .await;
        assert_eq!(
            str_field(&recv_until_type(ws, "refused").await, "reason"),
            Some("grant_inactive")
        );
    }

    async fn exercise_writes_detach_and_revoke(
        ws: &mut Ws,
        pairing: &Pairing,
        dev: &TestDevice,
        argv_log: &Path,
        stdin_log: &Path,
    ) {
        for cmd in [
            json!({"v":1,"pane":"w1:p1","type":"input","bytes":STANDARD.encode(b"hi")}),
            json!({"v":1,"pane":"w1:p1","type":"resize","cols":100,"rows":30}),
            json!({"v":1,"pane":"w1:p1","type":"scroll","direction":"up","lines":5}),
        ] {
            send_json(ws, cmd).await;
        }
        assert_eq!(
            recv_until_type(ws, "frame")
                .await
                .get("full")
                .and_then(Value::as_bool),
            Some(true)
        );
        send_json(ws, json!({"v":1,"pane":"w1:p1","type":"detach"})).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!pairing.grant_active(&dev.id));
        send_json(
            ws,
            json!({"v":1,"pane":"w1:p1","type":"input","bytes":"YQ=="}),
        )
        .await;
        assert_eq!(
            str_field(&recv_until_type(ws, "refused").await, "reason"),
            Some("unattached")
        );
        verify_transcript_and_revoke(ws, pairing, dev, argv_log, stdin_log).await;
    }

    async fn assert_conflict_refusal(
        ws: &mut Ws,
        pairing: &Pairing,
        dev: &TestDevice,
        argv_log: &Path,
    ) {
        send_json(
            ws,
            json!({"v":1,"pane":"w1:p1","type":"watch","cols":80,"rows":24}),
        )
        .await;
        assert_eq!(
            recv_until_type(ws, "frame")
                .await
                .get("full")
                .and_then(Value::as_bool),
            Some(true)
        );
        send_json(ws, attach_payload(pairing, dev, "w1:p1")).await;
        assert_eq!(
            str_field(&recv_until_type(ws, "attached").await, "type"),
            Some("attached")
        );
        send_json(
            ws,
            json!({"v":1,"pane":"w1:p1","type":"input","bytes":"YQ=="}),
        )
        .await;
        let refused = recv_until_type(ws, "refused").await;
        assert_eq!(str_field(&refused, "op"), Some("input"));
        assert_eq!(str_field(&refused, "reason"), Some("already_attached"));
        assert!(!std::fs::read_to_string(argv_log)
            .unwrap_or_default()
            .contains("--takeover"));
    }

    #[tokio::test]
    async fn already_attached_conflict_refuses_without_takeover_or_losing_observe() {
        let Some(dir) = tempfile::tempdir().ok() else {
            return;
        };
        let argv_log = dir.path().join("argv.log");
        let script = dir.path().join("fake-herdr");
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\nif [ \"$3\" = \"control\" ]; then\n  printf '%s\\n' '{{\"type\":\"terminal.closed\",\"reason\":\"terminal attach failed: terminal term_1 already has an attached client; retry with --takeover\"}}'\n  exit 0\nfi\nprintf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":true,\"bytes\":\"YQ==\"}}'\nsleep 30\n",
            shell_quote(&argv_log),
        );
        write_exec(&script, &body);
        let pairing = Pairing::new();
        let dev = setup_paired_device(&pairing, "dev-conflict");
        let (url, origin) = spawn_bridge(&script, pairing.clone()).await;
        let Ok((mut ws, _)) = tokio_tungstenite::connect_async(origin_req(&url, &origin)).await
        else {
            unreachable!("ws connect failed");
        };
        assert_conflict_refusal(&mut ws, &pairing, &dev, &argv_log).await;
    }

    async fn count_full_frames_until_seq(ws: &mut Ws, stop_seq: u64, w: u64, h: u64) -> usize {
        let mut full_count = 0usize;
        for _ in 0..10 {
            let msg = recv_json(ws).await;
            let is_frame = str_field(&msg, "type") == Some("frame");
            if is_frame && msg.get("full").and_then(Value::as_bool) == Some(true) {
                full_count += 1;
                assert_eq!(msg.get("width").and_then(Value::as_u64), Some(w));
                assert_eq!(msg.get("height").and_then(Value::as_u64), Some(h));
            }
            if is_frame && msg.get("seq").and_then(Value::as_u64) == Some(stop_seq) {
                break;
            }
        }
        full_count
    }

    #[tokio::test]
    async fn drop_wss_mid_flood_reconnects_with_one_full_frame() {
        let Some(dir) = tempfile::tempdir().ok() else {
            return;
        };
        let script = dir.path().join("fake-herdr");
        let body = "#!/bin/sh\nCOLS=80\nROWS=24\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"--cols\" ]; then COLS=\"$2\"; fi\n  if [ \"$1\" = \"--rows\" ]; then ROWS=\"$2\"; fi\n  shift\ndone\nprintf '{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":%s,\"height\":%s,\"full\":true,\"bytes\":\"G1tI\"}\\n' \"$COLS\" \"$ROWS\"\ni=2\nwhile [ $i -le 40 ]; do\n  printf '{\"type\":\"terminal.frame\",\"seq\":%s,\"encoding\":\"ansi\",\"width\":%s,\"height\":%s,\"full\":false,\"bytes\":\"YQ==\"}\\n' \"$i\" \"$COLS\" \"$ROWS\"\n  i=$((i+1))\ndone\nsleep 30\n";
        write_exec(&script, body);
        let (url, origin) = spawn_bridge(&script, Pairing::new()).await;
        let Ok((mut ws1, _)) = tokio_tungstenite::connect_async(origin_req(&url, &origin)).await
        else {
            unreachable!("ws1 connect failed");
        };
        send_json(
            &mut ws1,
            json!({"v":1,"pane":"w1:p1","type":"watch","cols":90,"rows":28}),
        )
        .await;
        drop(recv_until_type(&mut ws1, "frame").await);
        drop(ws1);
        let Ok((mut ws2, _)) = tokio_tungstenite::connect_async(origin_req(&url, &origin)).await
        else {
            unreachable!("ws2 connect failed");
        };
        send_json(
            &mut ws2,
            json!({"v":1,"pane":"w1:p1","type":"watch","cols":102,"rows":32}),
        )
        .await;
        assert_eq!(count_full_frames_until_seq(&mut ws2, 5, 102, 32).await, 1);
    }

    async fn verify_watch_resync(ws: &mut Ws) {
        send_json(
            ws,
            json!({"v":1,"pane":"w1:p1","type":"watch","cols":80,"rows":24}),
        )
        .await;
        assert_eq!(
            recv_until_type(ws, "frame")
                .await
                .get("seq")
                .and_then(Value::as_u64),
            Some(1)
        );
        send_json(ws, json!({"v":1,"pane":"w1:p1","type":"resync"})).await;
        assert_eq!(
            recv_until_type(ws, "frame")
                .await
                .get("full")
                .and_then(Value::as_bool),
            Some(true)
        );
    }

    async fn verify_resync_stream_and_unwatch(
        ws: &mut Ws,
        pairing: &Pairing,
        dev: &TestDevice,
        stdin_log: &Path,
    ) {
        verify_watch_resync(ws).await;
        send_json(ws, attach_payload(pairing, dev, "w1:p1")).await;
        assert_eq!(
            str_field(&recv_until_type(ws, "attached").await, "type"),
            Some("attached")
        );
        send_json(
            ws,
            json!({"v":1,"pane":"w1:p1","type":"input","bytes":"YQ=="}),
        )
        .await;
        assert_eq!(recv_until_seq(ws, 3).await, 3);
        send_json(ws, json!({"v":1,"pane":"w1:p1","type":"unwatch"})).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(std::fs::read_to_string(stdin_log)
            .unwrap_or_default()
            .contains("terminal.release"));
    }

    #[tokio::test]
    async fn resync_unwatch_and_control_multi_frame_stream() {
        let Some(dir) = tempfile::tempdir().ok() else {
            return;
        };
        let stdin_log = dir.path().join("stdin.ndjson");
        let script = dir.path().join("fake-herdr");
        let body = format!(
            "#!/bin/sh\nif [ \"$3\" = \"control\" ]; then\n  printf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":true,\"bytes\":\"G1tI\"}}'\n  printf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":2,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":false,\"bytes\":\"YQ==\"}}'\n  printf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":3,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":false,\"bytes\":\"Yg==\"}}'\n  cat >> {}\n  exit 0\nfi\nprintf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":true,\"bytes\":\"YQ==\"}}'\nsleep 30\n",
            shell_quote(&stdin_log),
        );
        write_exec(&script, &body);
        let pairing = Pairing::new();
        let dev = setup_paired_device(&pairing, "dev-unw");
        let (url, origin) = spawn_bridge(&script, pairing.clone()).await;
        let Ok((mut ws, _)) = tokio_tungstenite::connect_async(origin_req(&url, &origin)).await
        else {
            unreachable!("ws connect failed");
        };
        verify_resync_stream_and_unwatch(&mut ws, &pairing, &dev, &stdin_log).await;
    }

    async fn recv_until_seq(ws: &mut Ws, want: u64) -> u64 {
        for _ in 0..10 {
            let msg = recv_json(ws).await;
            if str_field(&msg, "type") == Some("frame")
                && msg.get("seq").and_then(Value::as_u64) == Some(want)
            {
                return want;
            }
        }
        0
    }

    async fn send_input_a(ws: &mut Ws) {
        send_json(
            ws,
            json!({"v":1,"pane":"w1:p1","type":"input","bytes":"YQ=="}),
        )
        .await;
    }

    async fn wait_for_dead_refusal(ws: &mut Ws, done_flag: &Path) {
        let _ = wait_file_contains(done_flag, "done").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        send_input_a(ws).await;
        assert_eq!(
            str_field(&recv_json(ws).await, "reason"),
            Some("unavailable")
        );
    }

    async fn verify_dead_respawn(
        ws: &mut Ws,
        pairing: &Pairing,
        dev: &TestDevice,
        count_log: &Path,
        done_flag: &Path,
    ) {
        send_json(ws, attach_payload(pairing, dev, "w1:p1")).await;
        assert_eq!(
            str_field(&recv_until_type(ws, "attached").await, "type"),
            Some("attached")
        );
        send_input_a(ws).await;
        assert_eq!(
            recv_until_type(ws, "frame")
                .await
                .get("seq")
                .and_then(Value::as_u64),
            Some(1)
        );
        wait_for_dead_refusal(ws, done_flag).await;
        send_input_a(ws).await;
        assert_eq!(
            recv_until_type(ws, "frame")
                .await
                .get("seq")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            std::fs::read_to_string(count_log)
                .unwrap_or_default()
                .lines()
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn dead_control_child_is_removed_and_refused() {
        let Some(dir) = tempfile::tempdir().ok() else {
            return;
        };
        let count_log = dir.path().join("count.log");
        let done_flag = dir.path().join("done.flag");
        let script = dir.path().join("fake-herdr");
        let body = format!(
            "#!/bin/sh\nif [ \"$3\" = \"control\" ]; then\n  echo x >> {}\n  printf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":true,\"bytes\":\"G1tI\"}}'\n  IFS= read -r _ || true\n  exec <&-\n  echo done > {}\n  exit 0\nfi\nsleep 30\n",
            shell_quote(&count_log),
            shell_quote(&done_flag),
        );
        write_exec(&script, &body);
        let pairing = Pairing::new();
        let dev = setup_paired_device(&pairing, "dev-dead");
        let (url, origin) = spawn_bridge(&script, pairing.clone()).await;
        let Ok((mut ws, _)) = tokio_tungstenite::connect_async(origin_req(&url, &origin)).await
        else {
            unreachable!("ws connect failed");
        };
        verify_dead_respawn(&mut ws, &pairing, &dev, &count_log, &done_flag).await;
    }
}
