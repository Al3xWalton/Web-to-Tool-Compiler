//! The tool template builds: `method/new-tool.sh` copies it to a temporary
//! folder as the tool `sample`, and that workspace passes fmt, clippy and its
//! own tests. Ignored by default because it compiles a whole workspace (a
//! few minutes the first time): run it with `cargo test template -- --ignored`.
//!
//! Nothing here touches the Keychain, Chrome or any agent's config: the
//! generated tests use their own temporary key-store folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The names the script must have replaced everywhere.
const PLACEHOLDERS: [&str; 6] = [
    "__name__",
    "__App__",
    "__url__",
    "__kit__",
    "__owner__",
    "__year__",
];

/// Makes every `TempDir` name differ, even when tests run in parallel.
static NEXT_DIR: AtomicU32 = AtomicU32::new(0);

/// A temporary folder, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("w2t-template-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("method/new-tool.sh")
}

/// The URL the sample is made with, one the template could not have by accident.
const SAMPLE_URL: &str = "https://sample.test:4321";

fn new_tool(target: &Path, name: &str) -> std::io::Result<Output> {
    Command::new(script())
        .arg(target)
        .args([name, "Sample", SAMPLE_URL, "Test Owner"])
        .output()
}

/// Runs `cargo args...` in `dir` with its own target folder; the output, or
/// the failure with everything cargo said.
fn cargo(dir: &Path, target: &Path, args: &[&str]) -> TestResult {
    let output = Command::new("cargo")
        .args(args)
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", target)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "`cargo {}` failed\n{}\n{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .into())
}

/// Every file under `dir`.
fn files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files(&path)?);
        } else {
            found.push(path);
        }
    }
    Ok(found)
}

#[test]
#[ignore = "builds a whole workspace"]
fn the_template_builds_lints_and_tests_cleanly() -> TestResult {
    let temp = TempDir::new()?;
    let sample = temp.0.join("sample");
    let target = temp.0.join("target");

    let made = new_tool(&sample, "sample")?;
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    assert!(String::from_utf8_lossy(&made.stdout).contains("grep -rn FILL"));

    // No placeholder is left in any path or file; the FILL markers are.
    let mut fill = 0;
    for path in files(&sample)? {
        let shown = path.display().to_string();
        for p in PLACEHOLDERS {
            assert!(!shown.contains(p), "{p} left in the path {shown}");
        }
        let text = std::fs::read_to_string(&path)?;
        for p in PLACEHOLDERS {
            assert!(!text.contains(p), "{p} left in {shown}");
        }
        fill += text.matches("FILL").count();
    }
    assert!(fill > 0, "the template has FILL markers for the agent");
    assert!(sample.join("crates/sample-mcp/tests/startup.rs").is_file());

    // The URL the script was given is the one the tool calls.
    let lib = std::fs::read_to_string(sample.join("crates/sample-api/src/lib.rs"))?;
    assert!(
        lib.contains(&format!("pub const DEFAULT_URL: &str = \"{SAMPLE_URL}\";")),
        "DEFAULT_URL is not the URL passed to new-tool.sh"
    );

    cargo(&sample, &target, &["fmt", "--check"])?;
    cargo(
        &sample,
        &target,
        &["clippy", "--all-targets", "--", "-D", "warnings"],
    )?;
    cargo(&sample, &target, &["test"])?;
    Ok(())
}

#[test]
fn the_script_refuses_an_existing_folder_and_a_bad_name() -> TestResult {
    let temp = TempDir::new()?;
    let taken = new_tool(&temp.0, "sample")?;
    assert!(!taken.status.success(), "an existing folder is refused");
    assert!(String::from_utf8_lossy(&taken.stderr).contains("already exists"));

    for bad in ["Sample", "1sample", "sam_ple", ""] {
        let target = temp.0.join("fresh");
        let out = new_tool(&target, bad)?;
        assert!(!out.status.success(), "`{bad}` is refused");
        assert!(!target.exists(), "nothing is created for `{bad}`");
    }
    Ok(())
}
