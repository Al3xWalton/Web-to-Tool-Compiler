//! The server end to end, with no app and no real key store: a test store
//! in a temporary folder (the kit's debug-only one, from `W2T_TEST_STORE_DIR`).
//!
//! Add tests here that call each tool against a fake app on localhost, as
//! w2t's own `tests/e2e.rs` does; these two need no app.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use app_api::{GUIDE, READ_TOOLS, Session, TOOL};
use rmcp::ServiceExt;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use w2t_kit::mcp::read_only_annotations;
use w2t_kit::session::{Cookie, SessionStore};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The server binary cargo built for this test.
const SERVER: &str = env!("CARGO_BIN_EXE___name__-mcp");

/// An owner-only temporary folder, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("{TOOL}-{label}-{}-{nanos}", std::process::id()));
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

#[tokio::test]
async fn the_server_serves_exactly_the_listed_read_only_tools() -> TestResult {
    let dir = TempDir::new("seeded")?;
    // FILL: if the app has no who-am-I read, seed `None` here and assert at the
    // end that the instructions are the guide with no "Signed in as" line.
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
    let store = SessionStore::test_store(TOOL, &dir.0);
    store.save(&session)?;

    let command = tokio::process::Command::new(SERVER).configure(|cmd| {
        cmd.env_clear()
            .env("W2T_TEST_STORE_DIR", &dir.0)
            .env("W2T_KEYCHAIN_ACCOUNT", store.account());
    });
    let client = ().serve(TokioChildProcess::new(command)?).await?;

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
