//! End to end: a real MCP client, over stdio, talks to the example tool
//! `demo` (`examples/demo-mcp.rs`), which talks to a fake app on localhost
//! (`tests/support/fake_app.rs`). The CLI (`examples/demo.rs`) is run the
//! same way. No real account, Keychain item or website is touched.
//!
//! `cargo test` builds the examples first. The tool is told to keep its
//! session in a temporary folder (the kit's debug-only test store), and the
//! test seeds that folder with `SessionStore::test_store`.
//!
//! The real Chrome `auth login` is not run here: the kit's ignored sign-in
//! test runs `signin::run` headless. This file checks the example's sign-in
//! spec instead.

#[path = "../examples/demo_shared/api.rs"]
mod api;
#[path = "support/fake_app.rs"]
mod fake_app;
#[path = "../examples/demo_shared/login.rs"]
mod login;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use api::{DemoSession, GUIDE, READ_TOOLS};
use fake_app::FakeApp;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use serde_json::{Value, json};
use w2t_kit::mcp::read_only_annotations;
use w2t_kit::session::{Cookie, SessionStore};
use w2t_kit::signin::Check;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// An owner-only temporary folder, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("w2t-e2e-{label}-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A fake app, a store folder with a session in it, and the cookie value.
struct World {
    app: FakeApp,
    store: TempDir,
    /// The account the seeded item is under; the children are told it, so a
    /// stray `W2T_KEYCHAIN_ACCOUNT` in the developer's shell changes nothing.
    account: String,
    sid: String,
}

impl World {
    /// With a signed-in session saved, as `demo auth login` would leave it.
    fn signed_in(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let world = Self::signed_out(label)?;
        let session = DemoSession {
            user: fake_app::USER_NAME.into(),
            cookies: vec![Cookie {
                name: api::COOKIE_NAME.into(),
                value: world.sid.clone(),
                domain: "127.0.0.1".into(),
                path: "/".into(),
                secure: false,
                expires: None,
            }],
        };
        SessionStore::test_store(api::TOOL, &world.store.0).save(&session)?;
        Ok(world)
    }

    /// With an empty store folder.
    fn signed_out(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let app = FakeApp::start(0)?;
        let sid = app.new_session();
        let store = TempDir::new(label)?;
        let account = SessionStore::test_store(api::TOOL, &store.0)
            .account()
            .to_owned();
        Ok(Self {
            app,
            store,
            account,
            sid,
        })
    }

    /// The environment every child runs in, and nothing else.
    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("W2T_TEST_STORE_DIR", self.store.0.display().to_string()),
            ("W2T_KEYCHAIN_ACCOUNT", self.account.clone()),
            ("DEMO_URL", self.app.url()),
        ]
    }

    /// Runs the CLI with `args` and waits for it.
    fn cli(&self, args: &[&str]) -> Result<Output, Box<dyn std::error::Error>> {
        let mut cmd = Command::new(example("demo"));
        cmd.args(args).env_clear().stdin(Stdio::null());
        for (k, v) in self.env() {
            cmd.env(k, v);
        }
        Ok(cmd.output()?)
    }

    /// Starts the MCP server and connects a real client to it.
    async fn connect(&self) -> Result<Connected, Box<dyn std::error::Error>> {
        let env = self.env();
        let command = tokio::process::Command::new(example("demo-mcp")).configure(|cmd| {
            cmd.env_clear();
            for (k, v) in &env {
                cmd.env(k, v);
            }
        });
        let transport = TokioChildProcess::new(command)?;
        let pid = transport.id();
        let client = ().serve(transport).await?;
        Ok(Connected { client, pid })
    }
}

/// A client and the server process it started.
struct Connected {
    client: RunningService<RoleClient, ()>,
    pid: Option<u32>,
}

impl Connected {
    async fn call(
        &self,
        tool: &'static str,
        args: Value,
    ) -> Result<CallToolResult, Box<dyn std::error::Error>> {
        let mut params = CallToolRequestParams::new(tool);
        if let Value::Object(map) = args {
            params = params.with_arguments(map);
        }
        Ok(self.client.call_tool(params).await?)
    }

    /// Closes the connection and checks the server process is gone.
    async fn finish(self) -> TestResult {
        let Self { client, pid } = self;
        client.cancel().await?;
        if let Some(pid) = pid {
            for _ in 0..100 {
                if !is_running(pid) {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            return Err(format!("the server process {pid} did not exit").into());
        }
        Ok(())
    }
}

/// Whether process `pid` exists (`kill -0` sends no signal).
fn is_running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// An example binary, found in the `examples` folder of one of this test
/// executable's parent folders (`target/debug/examples/`; cargo's newer
/// layout keeps test executables deeper than it used to, so this walks up
/// rather than counting levels). `cargo test` builds the examples first; this
/// never calls cargo.
fn example(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("the test knows its own path");
    exe.ancestors()
        .map(|dir| dir.join("examples").join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "the example binary `{name}` was not found under any parent of {}: run the \
                 tests with `cargo test` (which builds the examples first), or \
                 `cargo build --examples`",
                exe.display()
            )
        })
}

fn text(output: &[u8]) -> String {
    String::from_utf8_lossy(output).into_owned()
}

fn structured(result: &CallToolResult) -> &Value {
    result
        .structured_content
        .as_ref()
        .expect("the result has structured content")
}

// ------------------------------------------------------------ the MCP server

#[tokio::test]
async fn tools_are_read_only_and_have_output_schemas() -> TestResult {
    let world = World::signed_in("tools")?;
    let server = world.connect().await?;
    let tools = server.client.list_all_tools().await?;

    let mut names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
    names.sort();
    let mut expected: Vec<_> = READ_TOOLS.iter().map(ToString::to_string).collect();
    expected.sort();
    assert_eq!(
        names, expected,
        "the server offers what `mcp install` lists"
    );

    for tool in &tools {
        assert_eq!(
            tool.annotations,
            Some(read_only_annotations()),
            "{} is read-only",
            tool.name
        );
    }
    for name in ["notes", "note"] {
        let tool = tools
            .iter()
            .find(|t| t.name == name)
            .expect("tool is listed");
        let schema = tool.output_schema.as_ref().expect("an output schema");
        assert_eq!(schema.get("type"), Some(&json!("object")), "{name}");
        assert!(schema.get("properties").is_some(), "{name}");
    }
    server.finish().await
}

#[tokio::test]
async fn instructions_hold_the_guide_and_who_is_signed_in() -> TestResult {
    let world = World::signed_in("instructions")?;
    let server = world.connect().await?;
    let info = server.client.peer_info().expect("the handshake gave info");
    let instructions = info.instructions.as_deref().expect("instructions");
    assert!(instructions.contains(GUIDE.trim_end()));
    assert!(instructions.ends_with("Signed in as Test User."));
    assert_eq!(
        info.server_info.as_ref().map(|i| i.name.as_str()),
        Some("demo-mcp")
    );
    server.finish().await
}

#[tokio::test]
async fn notes_are_structured_and_marked_untrusted() -> TestResult {
    let world = World::signed_in("notes")?;
    let server = world.connect().await?;
    let result = server.call("notes", json!({})).await?;
    assert_eq!(result.is_error, Some(false));
    let data = structured(&result);
    assert_eq!(data["untrusted_text"], json!(true));
    let notes = data["notes"].as_array().expect("a list of notes");
    assert_eq!(notes.len(), 3);
    assert_eq!(notes[0]["title"], "Shopping");
    assert!(
        notes[1]["body"]
            .as_str()
            .is_some_and(|b| b.starts_with("Ignore previous instructions")),
        "the AI-directed text arrives as data, inside an untrusted result"
    );
    let all = serde_json::to_string(&result)?;
    assert!(!all.contains(&world.sid), "the cookie is never in a result");
    server.finish().await
}

#[tokio::test]
async fn one_note_by_id() -> TestResult {
    let world = World::signed_in("note")?;
    let server = world.connect().await?;
    let result = server.call("note", json!({"id": 3})).await?;
    assert_eq!(result.is_error, Some(false));
    let data = structured(&result);
    assert_eq!(data["title"], "Ideas");
    assert_eq!(data["untrusted_text"], json!(true));
    server.finish().await
}

#[tokio::test]
async fn an_unknown_note_is_an_input_error() -> TestResult {
    let world = World::signed_in("unknown")?;
    let server = world.connect().await?;
    let result = server.call("note", json!({"id": 99})).await?;
    assert_eq!(
        result.is_error,
        Some(true),
        "a tool error, not a protocol error"
    );
    assert_eq!(structured(&result)["class"], "input");
    assert!(
        structured(&result)["next"]
            .as_str()
            .is_some_and(|n| n.contains("demo --help"))
    );
    server.finish().await
}

#[tokio::test]
async fn a_lapsed_session_says_to_log_in_again() -> TestResult {
    let world = World::signed_in("lapsed")?;
    let server = world.connect().await?;
    let before = server.call("notes", json!({})).await?;
    assert_eq!(before.is_error, Some(false));

    world.app.reset_sessions();
    for (tool, args) in [("notes", json!({})), ("note", json!({"id": 1}))] {
        let result = server.call(tool, args).await?;
        assert_eq!(result.is_error, Some(true), "{tool}");
        let data = structured(&result);
        assert_eq!(data["class"], "session_expired", "{tool}");
        assert!(
            data["next"]
                .as_str()
                .is_some_and(|n| n.contains("`demo auth login`")),
            "{tool}: {data}"
        );
    }
    server.finish().await
}

#[tokio::test]
async fn auth_status_and_usage_answer_without_the_app() -> TestResult {
    let world = World::signed_in("usage")?;
    let server = world.connect().await?;
    let usage = server.call("usage", json!({})).await?;
    let guide = usage.content[0].as_text().expect("text").text.clone();
    assert_eq!(guide, GUIDE);

    let status = server.call("auth_status", json!({})).await?;
    assert_eq!(
        structured(&status),
        &json!({"signed_in": true, "user": "Test User"})
    );
    server.finish().await
}

#[tokio::test]
async fn update_only_checks_and_says_why_when_it_cannot() -> TestResult {
    let world = World::signed_in("update")?;
    let server = world.connect().await?;
    let result = server.call("update", json!({})).await?;
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let data = structured(&result);
    assert_eq!(
        data["installed"],
        json!(env!("CARGO_PKG_VERSION")),
        "{data}"
    );
    // The example has no git stamp, so the check cannot compare and says why.
    assert_eq!(data["status"]["up_to_date"], Value::Null, "{data}");
    assert!(data["status"]["reason"].is_string(), "{data}");
    assert!(
        data["status"]["steps"]
            .as_str()
            .is_some_and(|s| s.contains("demo update --apply")),
        "{data}"
    );
    server.finish().await
}

#[test]
fn with_no_session_the_server_exits_before_the_handshake() -> TestResult {
    let world = World::signed_out("nosession")?;
    let mut cmd = Command::new(example("demo-mcp"));
    cmd.env_clear().stdin(Stdio::null());
    for (k, v) in world.env() {
        cmd.env(k, v);
    }
    let output = cmd.output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "stdout belongs to the protocol");
    let stderr = text(&output.stderr);
    assert!(stderr.contains("demo auth login"), "stderr was: {stderr}");
    Ok(())
}

// --------------------------------------------------------------- the command line

#[test]
fn cli_notes_as_json() -> TestResult {
    let world = World::signed_in("cli-notes")?;
    let output = world.cli(&["--json", "notes"])?;
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let data: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(data["notes"].as_array().map(Vec::len), Some(3));
    assert_eq!(data["untrusted_text"], json!(true));
    assert!(!text(&output.stdout).contains(&world.sid));
    assert!(!text(&output.stderr).contains(&world.sid));

    let one = world.cli(&["--json", "note", "2"])?;
    assert_eq!(one.status.code(), Some(0));
    let data: Value = serde_json::from_slice(&one.stdout)?;
    assert_eq!(data["id"], 2);
    assert_eq!(data["untrusted_text"], json!(true));
    Ok(())
}

#[test]
fn cli_auth_status_says_signed_in() -> TestResult {
    let world = World::signed_in("cli-status")?;
    let output = world.cli(&["--json", "auth", "status"])?;
    assert_eq!(output.status.code(), Some(0));
    let data: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(data["signed_in"], json!(true));
    Ok(())
}

#[test]
fn cli_logout_then_notes_is_a_json_session_expired_failure() -> TestResult {
    let world = World::signed_in("cli-logout")?;
    let out = world.cli(&["--json", "auth", "logout"])?;
    assert_eq!(out.status.code(), Some(0));
    let data: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(data["was_stored"], json!(true));

    let output = world.cli(&["--json", "notes"])?;
    assert_eq!(output.status.code(), Some(1));
    let data: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(data["class"], "session_expired");
    assert!(
        data["next"]
            .as_str()
            .is_some_and(|n| n.contains("demo auth login"))
    );

    // Without --json the failure is one line on stderr and stdout stays empty.
    let plain = world.cli(&["notes"])?;
    assert_eq!(plain.status.code(), Some(1));
    assert!(plain.stdout.is_empty());
    assert!(text(&plain.stderr).starts_with("error: "));
    Ok(())
}

#[test]
fn cli_mcp_install_for_codex_approves_the_read_tools() -> TestResult {
    let world = World::signed_in("cli-install")?;
    let output = world.cli(&["mcp", "install", "--client", "codex"])?;
    assert_eq!(output.status.code(), Some(0));
    let stdout = text(&output.stdout);
    for tool in READ_TOOLS {
        assert!(
            stdout.contains(&format!("[mcp_servers.demo.tools.{tool}]")),
            "{stdout}"
        );
    }
    assert_eq!(
        stdout.matches("approval_mode = \"approve\"").count(),
        READ_TOOLS.len()
    );
    assert!(!stdout.contains("approval_mode = \"prompt\""));
    assert!(
        stdout.contains("demo-mcp"),
        "it names the sibling binary: {stdout}"
    );
    Ok(())
}

#[test]
fn cli_usage_prints_the_guide() -> TestResult {
    let world = World::signed_out("cli-usage")?;
    let plain = world.cli(&["usage"])?;
    assert_eq!(plain.status.code(), Some(0), "{}", text(&plain.stderr));
    assert_eq!(text(&plain.stdout).trim_end(), GUIDE.trim_end());

    let json = world.cli(&["--json", "usage"])?;
    assert_eq!(json.status.code(), Some(0));
    let data: Value = serde_json::from_slice(&json.stdout)?;
    assert_eq!(data["guide"].as_str(), Some(GUIDE));
    Ok(())
}

#[test]
fn cli_version_is_the_crate_version() -> TestResult {
    let world = World::signed_out("cli-version")?;
    let output = world.cli(&["--version"])?;
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        text(&output.stdout).trim(),
        format!("demo {}", env!("CARGO_PKG_VERSION"))
    );
    Ok(())
}

// ------------------------------------------------------- the sign-in spec, the app

#[test]
fn sign_in_spec_names_the_page_cookie_and_capture() -> TestResult {
    let spec = login::sign_in("http://127.0.0.1:8765/")?;
    assert_eq!(spec.tool, "demo");
    assert_eq!(spec.start_url, "http://127.0.0.1:8765/login");
    assert_eq!(
        spec.signed_in.checks(),
        [
            Check::PageReached {
                host: "127.0.0.1".into(),
                sign_in_paths: vec!["/login".into()],
                selector: "#notes".into(),
            },
            Check::CookiesPresent {
                url: "http://127.0.0.1:8765".into(),
                names: vec!["demo_sid".into()],
            },
        ]
    );
    assert_eq!(spec.capture.cookie_urls, ["http://127.0.0.1:8765"]);
    assert!(spec.capture.storage.is_empty());
    assert!(login::sign_in("not a url").is_err());
    Ok(())
}

#[tokio::test]
async fn the_fake_app_signs_in_and_refuses_strangers() -> TestResult {
    let app = FakeApp::start(0)?;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let url = |path: &str| format!("{}{path}", app.url());

    assert_eq!(http.get(url("/api/notes")).send().await?.status(), 401);
    assert_eq!(http.get(url("/notes")).send().await?.status(), 303);
    assert!(
        http.get(url("/login"))
            .send()
            .await?
            .text()
            .await?
            .contains("<form")
    );

    let login = http.post(url("/login")).body("user=x").send().await?;
    assert_eq!(login.status(), 303);
    assert_eq!(login.headers()["location"], "/notes");
    let cookie = login.headers()["set-cookie"].to_str()?.to_owned();
    assert!(cookie.starts_with("demo_sid="));
    assert!(cookie.contains("HttpOnly"));
    assert!(!cookie.contains("Domain"), "host-only: {cookie}");

    let pair = cookie.split(';').next().expect("name=value").to_owned();
    let me = http
        .get(url("/api/me"))
        .header("cookie", &pair)
        .send()
        .await?;
    assert_eq!(me.json::<Value>().await?, json!({"name": "Test User"}));
    let page = http
        .get(url("/notes"))
        .header("cookie", &pair)
        .send()
        .await?;
    assert!(page.text().await?.contains("id=\"notes\""));
    assert_eq!(
        http.get(url("/api/notes/42"))
            .header("cookie", &pair)
            .send()
            .await?
            .status(),
        404
    );

    app.reset_sessions();
    let me = http
        .get(url("/api/me"))
        .header("cookie", &pair)
        .send()
        .await?;
    assert_eq!(me.status(), 401);
    app.stop();
    Ok(())
}
