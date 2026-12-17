//! The server end to end, with no app and no real key store: a test store
//! in a temporary folder (the kit's debug-only one, from `W2T_TEST_STORE_DIR`).
//!
//! `seed`, `connect` and `call` are the helpers to reuse: they start the
//! server on a seeded test store and call a tool through a real MCP client.
//! Add tests here that call each tool against a fake app on localhost, as
//! w2t's own `tests/e2e.rs` does; the ones below need no app.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use app_api::{GUIDE, READ_TOOLS, Session, TOOL};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use w2t_kit::mcp::read_only_annotations;
use w2t_kit::session::{Cookie, SessionStore};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The server binary cargo built for this test.
const SERVER: &str = env!("CARGO_BIN_EXE___name__-mcp");

/// Makes every `TempDir` name differ, even for tests that run in parallel
/// with the same label.
static NEXT_DIR: AtomicU32 = AtomicU32::new(0);

/// An owner-only temporary folder, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> std::io::Result<Self> {
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("{TOOL}-{label}-{}-{nanos}-{n}", std::process::id()));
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

#[test]
fn with_no_session_the_server_exits_before_the_handshake() -> TestResult {
    let dir = TempDir::new("empty")?;
    let output = Command::new(SERVER)
        .env_clear()
        .env("W2T_TEST_STORE_DIR", &dir.0)
        .stdin(Stdio::null())
        .output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty(), "stdout belongs to the protocol");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("{TOOL} auth login")),
        "stderr was: {stderr}"
    );
    Ok(())
}

#[test]
fn version_answers_and_exits_without_waiting_on_stdin() -> TestResult {
    // No session, and stdin held open until the child is gone: the server
    // must not wait for either.
    let mut child = Command::new(SERVER)
        .arg("--version")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let _open_stdin = child.stdin.take();
    let status = child.wait()?;
    let mut stdout = String::new();
    if let Some(mut out) = child.stdout.take() {
        std::io::Read::read_to_string(&mut out, &mut stdout)?;
    }
    assert!(status.success());
    assert!(
        stdout.starts_with(&format!("{TOOL}-mcp {}", env!("CARGO_PKG_VERSION"))),
        "{stdout}"
    );
    Ok(())
}

/// A test store in `dir` holding an invented session.
fn seed(dir: &Path) -> Result<SessionStore, Box<dyn std::error::Error>> {
    // FILL: if the app has no who-am-I read, seed `None` here and assert at the
    // end of the next test that the instructions are the guide with no
    // "Signed in as" line.
    let session = Session::new(
        Some("Test User".into()),
        vec![Cookie {
            name: "sid".into(),
            value: "not-a-real-session".into(),
            domain: "127.0.0.1".into(),
            path: "/".into(),
            secure: false,
            expires: None,
        }],
    );
    let store = SessionStore::test_store(TOOL, dir);
    store.save(&session)?;
    Ok(store)
}

/// Starts the server on the seeded store and connects a real MCP client.
/// `extra_env` is for the fake app's URL, e.g. `("__NAME___URL", url)`.
async fn connect(
    dir: &Path,
    store: &SessionStore,
    extra_env: &[(&str, String)],
) -> Result<RunningService<RoleClient, ()>, Box<dyn std::error::Error>> {
    let command = tokio::process::Command::new(SERVER).configure(|cmd| {
        cmd.env_clear()
            .env("W2T_TEST_STORE_DIR", dir)
            .env("W2T_KEYCHAIN_ACCOUNT", store.account());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
    });
    Ok(().serve(TokioChildProcess::new(command)?).await?)
}

/// Calls the tool `name` with JSON `args` (`json!({})` for none).
async fn call(
    client: &RunningService<RoleClient, ()>,
    name: &str,
    args: Value,
) -> Result<CallToolResult, Box<dyn std::error::Error>> {
    let mut params = CallToolRequestParams::new(name.to_owned());
    if let Value::Object(map) = args {
        params = params.with_arguments(map);
    }
    Ok(client.call_tool(params).await?)
}

#[tokio::test]
async fn usage_returns_the_guide_through_a_real_client() -> TestResult {
    let dir = TempDir::new("usage")?;
    let store = seed(&dir.0)?;
    let client = connect(&dir.0, &store, &[]).await?;

    let result = call(&client, "usage", json!({})).await?;
    let text = result.content[0].as_text().expect("text").text.clone();
    assert_eq!(text.trim_end(), GUIDE.trim_end());

    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn the_server_serves_exactly_the_listed_read_only_tools() -> TestResult {
    let dir = TempDir::new("seeded")?;
    let store = seed(&dir.0)?;
    let client = connect(&dir.0, &store, &[]).await?;

    let tools = client.list_all_tools().await?;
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
            "{}",
            tool.name
        );
    }
    for tool in tools
        .iter()
        .filter(|t| !["usage", "auth_status", "update"].contains(&&*t.name))
    {
        assert!(
            tool.output_schema.is_some(),
            "{} declares an output schema",
            tool.name
        );
    }

    let info = client.peer_info().expect("the handshake gave info");
    let instructions = info.instructions.as_deref().expect("instructions");
    assert!(instructions.contains(GUIDE.trim_end()));
    assert!(instructions.ends_with("Signed in as Test User."));

    client.cancel().await?;
    Ok(())
}
