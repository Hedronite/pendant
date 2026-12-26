//! Unit and integration tests for `/v1/tools/*` using isolated fake CLI scripts.

#[cfg(test)]
mod suite {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::OnceLock;

    use pendant_herdr::HerdrClient;
    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Mutex;

    use crate::pairing::Pairing;
    use crate::tools::{
        parse_facet_status, parse_geode_status, parse_phantom_repos, parse_vigil_summary,
        scrub_host_paths, PhantomStatus, ToolHealth, VigilStatus,
    };
    use crate::tools_exec::{
        optional_json_out, read_capped, resolve_bin, resolve_phantom_bin, resolve_vigil_cmd,
        MAX_STDOUT_BYTES,
    };

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn write_exec(path: &Path, body: &str) {
        assert!(std::fs::write(path, body).is_ok());
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            assert!(std::fs::set_permissions(path, perms).is_ok());
        }
    }

    fn clear_env() {
        for var in [
            "PENDANT_VIGIL_BIN",
            "PENDANT_VIGIL_SCRIPT",
            "PENDANT_GEODE_BIN",
            "PENDANT_FACET_BIN",
            "PENDANT_PHANTOM_BIN",
        ] {
            std::env::remove_var(var);
        }
    }

    async fn http_req(port: u16, method: &str, path: &str, host: &str) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()
            .unwrap_or_else(|| unreachable!("connect"));
        let req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        assert!(s.write_all(req.as_bytes()).await.is_ok());
        let mut raw = Vec::new();
        assert!(s.read_to_end(&mut raw).await.is_ok());
        let text = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or(("", ""));
        let code = head
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (code, body.to_owned())
    }

    async fn spawn_server() -> u16 {
        let tcp = TcpListener::bind("127.0.0.1:0")
            .await
            .ok()
            .unwrap_or_else(|| unreachable!("bind"));
        let addr = tcp
            .local_addr()
            .ok()
            .unwrap_or_else(|| unreachable!("addr"));
        let state = crate::AppState {
            herdr: HerdrClient::new("/tmp/nonexistent-p2-herdr.sock"),
            queue_cap: 8,
            bind: addr,
            serve_origin: None,
            pairing: Pairing::new(),
        };
        tokio::spawn(async move {
            drop(axum::serve(tcp, crate::app(state)).await);
        });
        addr.port()
    }

    fn install_fake_tools(dir: &Path) {
        let vigil = dir.join("vigil.sh");
        write_exec(
            &vigil,
            "#!/bin/sh\nprintf '%s' '{\"overall\":\"YELLOW\",\"hosts\":[{\"id\":\"core\",\"severity\":\"YELLOW\",\"reasons\":[\"disk\"],\"source\":\"simplex\"}],\"verdicts\":[],\"sources\":[{\"id\":\"cubit\",\"state\":\"stale\"}],\"augur\":{\"alerts\":[]}}'\nexit 1\n",
        );
        let geode = dir.join("geode.sh");
        write_exec(
            &geode,
            "#!/bin/sh\ncase \"$3\" in\n  audit) printf '%s' '{\"intact\":true,\"db\":\"/Users/x/audit.db\"}' ;;\n  custody) printf '%s' '{\"state\":\"unlocked\",\"socket\":\"/var/run/custody.sock\"}' ;;\n  keyring) printf '%s' '{\"keys\":[{\"id\":\"k1\"}]}' ;;\n  *) exit 9 ;;\nesac\n",
        );
        let facet = dir.join("facet.sh");
        write_exec(
            &facet,
            "#!/bin/sh\ncase \"$1\" in\n  sessions) printf '%s' '{\"sessions\":[{\"id\":\"s1\",\"actor\":\"halo\",\"endedAt\":null,\"startedAt\":10,\"meta\":{\"cwd\":\"/Users/x/repo\"}}]}' ;;\n  history) printf '%s' '{\"runs\":[{\"id\":\"r1\",\"name\":\"ping\",\"method\":\"GET\",\"status\":200,\"durationMs\":9,\"body\":\"TOP_SECRET\"}]}' ;;\n  pins) printf '%s' '{\"pins\":[{\"id\":\"p1\"},{\"id\":\"p2\"}]}' ;;\n  *) exit 9 ;;\nesac\n",
        );
        let phantom = dir.join("phantom.sh");
        write_exec(
            &phantom,
            "#!/bin/sh\nprintf '%s' '{\"ok\":true,\"data\":{\"repos\":[{\"key\":\"k1\",\"name\":\"pendant\",\"stale\":false,\"files\":12,\"symbols\":88}]}}'\n",
        );
        std::env::set_var("PENDANT_VIGIL_BIN", &vigil);
        std::env::set_var("PENDANT_GEODE_BIN", &geode);
        std::env::set_var("PENDANT_FACET_BIN", &facet);
        std::env::set_var("PENDANT_PHANTOM_BIN", &phantom);
    }

    #[test]
    fn scrub_host_paths_redacts_all_prefixes() {
        let raw = "at /Users/a/v.md /var/run/c.sock /tmp/x /home/b/k /private/tmp/z ~/sec";
        let scrubbed = scrub_host_paths(raw);
        for banned in ["/Users/", "/var/", "/tmp/", "/home/", "/private/", "~/"] {
            assert!(!scrubbed.contains(banned), "leaked {banned} in {scrubbed}");
        }
        assert!(scrubbed.contains("[redacted-path]"));
        assert_eq!(scrub_host_paths("clean text"), "clean text");
        assert_eq!(scrub_host_paths("a:/Users/x,ok"), "a:[redacted-path],ok");
        assert_eq!(scrub_host_paths("a /tmp/y z"), "a [redacted-path] z");
    }

    #[test]
    fn vigil_and_phantom_parsers_handle_colours_and_errors() {
        let vjson = r#"{"overall":"YELLOW","generated_at":"2026-12-26T00:00:00Z","hosts":[{"id":"core","severity":"YELLOW","reasons":["load"],"source":"simplex"}],"verdicts":[{"source":"augur","state":"ok","severity":"GREEN","reasons":[]}],"sources":[{"id":"simplex","state":"ok"},{"id":"cubit","state":"stale"}],"augur":{"alerts":[{"severity":"YELLOW","name":"Disk","target":"/tmp/v","host":"core","starts_at":"2026-12-26T00:00:00Z"}]}}"#;
        let v = parse_vigil_summary(vjson).unwrap_or_else(VigilStatus::unavailable);
        assert_eq!(v.health, ToolHealth::Yellow);
        assert_eq!(v.stale_sources, 1);
        assert_eq!(
            v.hosts.first().map(|h| (
                h.id.as_str(),
                h.severity.as_str(),
                h.source.as_str(),
                h.reasons.as_slice()
            )),
            Some(("core", "YELLOW", "simplex", &["load".to_owned()][..]))
        );
        assert_eq!(
            v.verdicts
                .first()
                .map(|x| (x.source.as_str(), x.state.as_str())),
            Some(("augur", "ok"))
        );
        assert_eq!(
            parse_vigil_summary(r#"{"overall":"GREEN","sources":[{"state":"ok"}]}"#)
                .map(|x| x.stale_sources),
            Ok(0)
        );
        assert_eq!(
            parse_vigil_summary(
                r#"{"overall":"RED","sources":[{"state":"stale"},{"state":"err"}]}"#
            )
            .map(|x| x.stale_sources),
            Ok(2)
        );
        assert_eq!(
            v.alerts.first().and_then(|a| a.target.as_deref()),
            Some("[redacted-path]")
        );
        assert!(parse_vigil_summary(r#"{"overall":"BLUE"}"#).is_err());
        assert!(parse_vigil_summary("not-json").is_err());
        assert_eq!(
            parse_vigil_summary(r#"{"overall":"GREEN"}"#).map(|s| s.health),
            Ok(ToolHealth::Green)
        );
        assert_eq!(
            parse_vigil_summary(r#"{"overall":"RED"}"#).map(|s| s.health),
            Ok(ToolHealth::Red)
        );
    }

    #[test]
    fn phantom_parser_handles_fresh_stale_and_errors() {
        let fresh = r#"{"ok":true,"data":{"repos":[{"key":"r1","name":"p","stale":false,"files":10,"symbols":100}]}}"#;
        let p = parse_phantom_repos(fresh).unwrap_or_else(PhantomStatus::unavailable);
        assert_eq!(
            (
                p.health,
                p.repo_count,
                p.stale_count,
                p.total_files,
                p.total_symbols
            ),
            (ToolHealth::Green, 1, 0, 10, 100)
        );
        let stale = r#"{"repos":[{"key":"r1","name":"a","stale":true,"files":2,"symbols":5}]}"#;
        assert_eq!(
            parse_phantom_repos(stale).map(|s| s.health),
            Ok(ToolHealth::Yellow)
        );
        assert!(parse_phantom_repos("{}").is_err());
    }

    #[test]
    fn geode_and_facet_parsers_strip_secrets_and_paths() {
        let ok = parse_geode_status(
            Some(r#"{"intact":true,"db":"/Users/x/audit.db"}"#),
            Some(r#"{"state":"unlocked","socket":"/var/run/custody.sock"}"#),
            Some(r#"{"keys":[{"id":"k1"},{"id":"k2"}]}"#),
        );
        assert!(ok.metadata_only && ok.health == ToolHealth::Green && ok.keyring_count == Some(2));
        let bad = parse_geode_status(
            Some(r#"{"chain_ok":false}"#),
            Some(r#"{"unlocked":false}"#),
            Some(r#"{"count":1}"#),
        );
        assert_eq!(
            (bad.health, bad.custody_state.as_str(), bad.keyring_count),
            (ToolHealth::Red, "locked", Some(1))
        );
        assert_eq!(
            parse_geode_status(None, Some("offline"), None).health,
            ToolHealth::Yellow
        );
        assert!(!parse_geode_status(None, None, None).available);
        assert_eq!(
            parse_geode_status(
                Some(r#"{"intact":true}"#),
                Some(r#"{"state":"locked","unlocked":true}"#),
                None
            )
            .custody_state,
            "locked"
        );
        assert_eq!(
            parse_geode_status(
                Some(r#"{"intact":true}"#),
                Some(r#"{"state":"locked","unlocked":true}"#),
                None
            )
            .health,
            ToolHealth::Yellow
        );
        assert_eq!(
            parse_geode_status(
                Some(r#"{"intact":true}"#),
                Some(r#"{"state":"offline","unlocked":true}"#),
                None
            )
            .custody_state,
            "offline"
        );
        assert_eq!(
            parse_geode_status(None, Some(r#"{"state":"unlocked"}"#), None).health,
            ToolHealth::Yellow
        );
    }

    #[test]
    fn facet_parser_strips_secrets_and_cwd() {
        let f = parse_facet_status(
            Some(
                r#"{"sessions":[{"id":"s1","actor":"halo","endedAt":null,"startedAt":123,"meta":{"cwd":"/Users/x"}}]}"#,
            ),
            Some(
                r#"{"runs":[{"id":"r1","name":"health","method":"GET","status":200,"durationMs":42,"body":"SECRET"}]}"#,
            ),
            Some(r#"{"pins":[{"id":"p1"}]}"#),
        );
        assert!(f.available && f.open_sessions == 1 && f.pin_count == 1);
        assert_eq!(
            f.recent_runs.first().map(|r| (
                r.id.as_str(),
                r.name.as_str(),
                r.method.as_str(),
                r.status,
                r.duration_ms
            )),
            Some(("r1", "health", "GET", Some(200), Some(42)))
        );
        let wire = serde_json::to_string(&f).unwrap_or_default();
        assert!(!wire.contains("SECRET") && !wire.contains("/Users/"));
        assert!(
            !parse_facet_status(Some(r#"{"error":{"message":"no ws"}}"#), None, None).available
        );
    }

    #[tokio::test]
    async fn resolvers_cover_env_overrides_and_fallbacks() {
        let _guard = env_lock().lock().await;
        clear_env();
        assert_eq!(
            resolve_bin("PENDANT_GEODE_BIN", "/nonexistent-p2-bin", "geode"),
            "geode"
        );
        assert!(!resolve_phantom_bin().is_empty());
        let (vbin, vargv) = resolve_vigil_cmd();
        assert_eq!(vbin, "nu");
        assert!(vargv.len() >= 3);
        let want = format!(
            "{}/.agents/skills/vigil/vigil.nu",
            std::env::var("HOME").unwrap_or_default()
        );
        assert_eq!(vargv.first().map(String::as_str), Some(want.as_str()));
        std::env::set_var("PENDANT_VIGIL_SCRIPT", "/tmp/custom-vigil.nu");
        assert_eq!(
            resolve_vigil_cmd().1.first().map(String::as_str),
            Some("/tmp/custom-vigil.nu")
        );
        std::env::set_var("PENDANT_PHANTOM_BIN", "/tmp/custom-phantom");
        assert_eq!(resolve_phantom_bin(), "/tmp/custom-phantom");
        clear_env();
    }

    #[tokio::test]
    async fn tools_routes_reject_writes_and_foreign_host() {
        let _guard = env_lock().lock().await;
        let dir = tempfile::tempdir()
            .ok()
            .unwrap_or_else(|| unreachable!("tmp"));
        install_fake_tools(dir.path());
        let port = spawn_server().await;
        let host = format!("127.0.0.1:{port}");
        assert_eq!(
            http_req(port, "POST", "/v1/tools/summary", &host).await.0,
            405
        );
        assert_eq!(http_req(port, "PUT", "/v1/tools/vigil", &host).await.0, 405);
        assert_eq!(
            http_req(port, "DELETE", "/v1/tools/geode", &host).await.0,
            405
        );
        assert_eq!(
            http_req(port, "GET", "/v1/tools/summary", "evil.example")
                .await
                .0,
            403
        );
        for ep in [
            "/v1/tools/vigil",
            "/v1/tools/geode",
            "/v1/tools/facet",
            "/v1/tools/phantom",
        ] {
            assert_eq!(http_req(port, "GET", ep, &host).await.0, 200);
        }
        clear_env();
    }

    #[tokio::test]
    async fn tools_summary_scrubs_and_returns_all_four() {
        let _guard = env_lock().lock().await;
        let dir = tempfile::tempdir()
            .ok()
            .unwrap_or_else(|| unreachable!("tmp"));
        install_fake_tools(dir.path());
        let port = spawn_server().await;
        let host = format!("127.0.0.1:{port}");
        let (code, body) = http_req(port, "GET", "/v1/tools/summary", &host).await;
        assert_eq!(code, 200);
        assert!(
            !body.contains("/Users/")
                && !body.contains("/var/run/")
                && !body.contains("TOP_SECRET")
        );
        let val: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        assert!(
            val.pointer("/generated_at_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                > 1_700_000_000_000
        );
        assert_eq!(
            val.pointer("/vigil/health").and_then(Value::as_str),
            Some("yellow")
        );
        assert_eq!(
            val.pointer("/geode/metadata_only").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            val.pointer("/geode/keyring_count").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            val.pointer("/facet/pin_count").and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            val.pointer("/phantom/total_symbols")
                .and_then(Value::as_u64),
            Some(88)
        );
        clear_env();
    }

    #[tokio::test]
    async fn tools_summary_isolates_timeout_and_oversize() {
        let _guard = env_lock().lock().await;
        let dir = tempfile::tempdir()
            .ok()
            .unwrap_or_else(|| unreachable!("tmp"));
        install_fake_tools(dir.path());
        let slow = dir.path().join("slow.sh");
        write_exec(&slow, "#!/bin/sh\nsleep 5\n");
        let huge = dir.path().join("huge.sh");
        write_exec(
            &huge,
            "#!/bin/sh\nhead -c 300000 /dev/zero | tr '\\0' 'x'\n",
        );
        std::env::set_var("PENDANT_VIGIL_BIN", &slow);
        std::env::set_var("PENDANT_PHANTOM_BIN", &huge);
        let port = spawn_server().await;
        let host = format!("127.0.0.1:{port}");
        let (code, body) = http_req(port, "GET", "/v1/tools/summary", &host).await;
        assert_eq!(code, 200);
        let val: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        assert_eq!(
            val.pointer("/vigil/available").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            val.pointer("/phantom/available").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            val.pointer("/geode/available").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            val.pointer("/facet/available").and_then(Value::as_bool),
            Some(true)
        );
        clear_env();
    }

    #[tokio::test]
    async fn tools_summary_handles_nonzero_exits() {
        let _guard = env_lock().lock().await;
        let dir = tempfile::tempdir()
            .ok()
            .unwrap_or_else(|| unreachable!("tmp"));
        install_fake_tools(dir.path());
        let fail = dir.path().join("fail.sh");
        write_exec(&fail, "#!/bin/sh\nexit 4\n");
        std::env::set_var("PENDANT_VIGIL_BIN", &fail);
        std::env::set_var("PENDANT_PHANTOM_BIN", &fail);
        let port = spawn_server().await;
        let host = format!("127.0.0.1:{port}");
        let (_, body) = http_req(port, "GET", "/v1/tools/summary", &host).await;
        let val: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        assert_eq!(
            val.pointer("/vigil/available").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            val.pointer("/phantom/available").and_then(Value::as_bool),
            Some(false)
        );
        clear_env();
    }

    #[tokio::test]
    async fn read_capped_and_optional_json_enforce_exact_bounds() {
        assert_eq!(MAX_STDOUT_BYTES, 262_144);
        let exact = vec![b'a'; MAX_STDOUT_BYTES];
        let mut c1 = std::io::Cursor::new(exact);
        let r1 = read_capped(&mut c1).await.ok().unwrap_or_default();
        assert_eq!(r1.0.len(), MAX_STDOUT_BYTES);
        assert!(!r1.1);

        let over = vec![b'b'; MAX_STDOUT_BYTES + 1];
        let mut c2 = std::io::Cursor::new(over);
        let r2 = read_capped(&mut c2).await.ok().unwrap_or_default();
        assert_eq!(r2.0.len(), MAX_STDOUT_BYTES);
        assert!(r2.1);

        let dir = tempfile::tempdir()
            .ok()
            .unwrap_or_else(|| unreachable!("tmp"));
        let empty = dir.path().join("empty.sh");
        write_exec(&empty, "#!/bin/sh\nexit 0\n");
        let huge = dir.path().join("huge.sh");
        write_exec(
            &huge,
            "#!/bin/sh\nhead -c 300000 /dev/zero | tr '\\0' 'x'\n",
        );
        assert!(optional_json_out(&empty.display().to_string(), &[])
            .await
            .is_none());
        assert!(optional_json_out(&huge.display().to_string(), &[])
            .await
            .is_none());
    }
}
