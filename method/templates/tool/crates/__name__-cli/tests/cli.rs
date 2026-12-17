//! The built `__name__` binary, run as a user would: the commands that need no
//! app and no session.
//!
//! FILL: add tests for the tool's own commands here. They run against a fake
//! app the agent writes on 127.0.0.1, with the session in the kit's
//! debug-only test store (`W2T_TEST_STORE_DIR`), as w2t's own `tests/e2e.rs`
//! does. Never the real Keychain.

use std::process::Command;

use app_api::GUIDE;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The binary cargo built for this test.
const CLI: &str = env!("CARGO_BIN_EXE___name__");

/// Runs the binary with a clean environment and returns its stdout.
fn run(args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let output = Command::new(CLI).args(args).env_clear().output()?;
    assert!(
        output.status.success(),
        "`{args:?}` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn usage_prints_the_guide() -> TestResult {
    let heading = GUIDE.lines().next().ok_or("the guide is empty")?;
    assert!(heading.starts_with("# "), "the guide starts with a heading");
    let shown = run(&["usage"])?;
    assert!(shown.starts_with(heading), "usage began: {shown:.60}");
    Ok(())
}

#[test]
fn json_usage_carries_the_guide() -> TestResult {
    let value: serde_json::Value = serde_json::from_str(&run(&["--json", "usage"])?)?;
    let guide = value["guide"].as_str().ok_or("no `guide` string")?;
    assert_eq!(guide, GUIDE);
    Ok(())
}
