//! The version stamp every tool built with w2t carries, for `--version` and
//! for `update`.
//!
//! It has two halves:
//!
//! - **Build time.** A tool crate lists w2t-kit under `[build-dependencies]`
//!   and its `build.rs` calls [`stamp`]. That records the git commit, its
//!   date, whether the source was modified and where the source lives, as
//!   `W2T_*` environment values for the crate being built.
//! - **Run time.** The tool calls [`build_info!`] to read those values into a
//!   [`BuildInfo`], whose [`BuildInfo::version_line`] is what `--version`
//!   prints.
//!
//! The stamp never fails a build: with no git, or any git error, the git
//! values are empty.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Paths (relative to the repo root) whose change must rebuild the stamp:
/// git's own state, so a commit, pull or checkout restamps, and the source.
const WATCHED: [&str; 7] = [
    ".git/HEAD",
    ".git/logs/HEAD",
    ".git/index",
    "Cargo.toml",
    "Cargo.lock",
    "crates",
    "src",
];

/// The source paths whose changes make a build count as modified.
const SOURCE_PATHS: [&str; 4] = ["crates", "src", "Cargo.toml", "Cargo.lock"];

/// Prints the cargo instructions that stamp the crate being built. Call it
/// from the tool crate's `build.rs`:
///
/// ```no_run
/// w2t_kit::build::stamp();
/// ```
pub fn stamp() {
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_default();
    for line in stamp_lines(&manifest) {
        println!("{line}");
    }
}

/// The instruction lines [`stamp`] prints for the crate at `manifest_dir`:
/// `cargo:rerun-if-changed` for each watched path that exists (and, in a
/// repository, `.git/logs/HEAD` even when it does not yet), then
/// `cargo:rustc-env` for `W2T_COMMIT`, `W2T_COMMIT_DATE`, `W2T_DIRTY` and
/// `W2T_SOURCE_DIR`.
///
/// The repo root is the nearest ancestor of `manifest_dir` (itself included)
/// that holds `.git`; with none, it is `manifest_dir` and the git values are
/// empty.
#[must_use]
pub fn stamp_lines(manifest_dir: &Path) -> Vec<String> {
    let found = manifest_dir
        .ancestors()
        .find(|dir| dir.join(".git").exists());
    let root = found.unwrap_or(manifest_dir);
    let ask = |args: &[&str]| found.and_then(|_| git(root, args));

    // With a repository, `.git/logs/HEAD` is watched even before it exists:
    // a repository with no commits has none, and Cargo reruns the script on
    // every build while a watched path is missing, so the first commit
    // restamps. Other absent paths are skipped.
    let mut lines: Vec<String> = WATCHED
        .iter()
        .map(|p| root.join(p))
        .filter(|p| p.exists() || (found.is_some() && p.ends_with(".git/logs/HEAD")))
        .map(|p| format!("cargo:rerun-if-changed={}", p.display()))
        .collect();

    let commit = ask(&["rev-parse", "HEAD"]).unwrap_or_default();
    let date = ask(&["log", "-1", "--format=%cs"]).unwrap_or_default();
    let mut status = vec!["status", "--porcelain", "--untracked-files=normal", "--"];
    status.extend(SOURCE_PATHS);
    let dirty = ask(&status).is_some_and(|s| !s.is_empty());

    lines.push(format!("cargo:rustc-env=W2T_COMMIT={commit}"));
    lines.push(format!("cargo:rustc-env=W2T_COMMIT_DATE={date}"));
    lines.push(format!(
        "cargo:rustc-env=W2T_DIRTY={}",
        if dirty { "1" } else { "" }
    ));
    lines.push(format!("cargo:rustc-env=W2T_SOURCE_DIR={}", root.display()));
    lines
}

/// Runs git in `root` only: never in a repository above it, and without
/// taking locks that would get in the way of the user's own git commands.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap_or(root))
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// What a build is: its version and where it came from. Make one with
/// [`build_info!`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildInfo {
    /// The crate version, e.g. `0.1.0`.
    pub version: &'static str,
    /// Full git commit hash; empty if built outside a git checkout.
    pub commit: &'static str,
    /// Commit date as `YYYY-MM-DD`; empty if unknown.
    pub commit_date: &'static str,
    /// The folder the source was built from, used by `update`.
    pub source_dir: &'static str,
    /// True if the source had uncommitted changes when built.
    pub dirty: bool,
}

impl BuildInfo {
    /// One-line version, e.g. `0.1.0 (1a2b3c4 2026-11-10)`, or
    /// `0.1.0 (1a2b3c4 2026-11-10, modified)` when dirty. With no commit it
    /// is just the version.
    #[must_use]
    pub fn version_line(&self) -> String {
        if self.commit.is_empty() {
            return self.version.to_owned();
        }
        let short = self.commit.get(..7).unwrap_or(self.commit);
        let modified = if self.dirty { ", modified" } else { "" };
        format!("{} ({short} {}{modified})", self.version, self.commit_date)
    }
}

/// `value`, or an empty string when it is `None`. [`build_info!`] uses it
/// for `W2T_*` values that were never stamped. A `const fn` with a `match`,
/// because `Option::unwrap_or` is not usable in a `static`.
#[doc(hidden)]
#[must_use]
pub const fn or_empty(value: Option<&'static str>) -> &'static str {
    match value {
        Some(v) => v,
        None => "",
    }
}

/// Builds a [`BuildInfo`] for the calling crate, from its own
/// `CARGO_PKG_VERSION` and the `W2T_*` values its `build.rs` set with
/// [`stamp`]. Use it in the tool crate:
///
/// A value `stamp` never set (no `build.rs`) is empty, so the macro still
/// compiles and `--version` shows just the version. It works in a `static`
/// or `const`.
///
/// ```ignore
/// static BUILD: w2t_kit::build::BuildInfo = w2t_kit::build_info!();
///
/// println!("mytool {}", BUILD.version_line());
/// ```
#[macro_export]
macro_rules! build_info {
    () => {
        $crate::build::BuildInfo {
            version: env!("CARGO_PKG_VERSION"),
            commit: $crate::build::or_empty(option_env!("W2T_COMMIT")),
            commit_date: $crate::build::or_empty(option_env!("W2T_COMMIT_DATE")),
            source_dir: $crate::build::or_empty(option_env!("W2T_SOURCE_DIR")),
            dirty: !$crate::build::or_empty(option_env!("W2T_DIRTY")).is_empty(),
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn info(commit: &'static str, dirty: bool) -> BuildInfo {
        BuildInfo {
            version: "0.1.0",
            commit,
            commit_date: "2026-11-10",
            source_dir: "/src",
            dirty,
        }
    }

    #[test]
    fn version_line_clean() {
        let line = info("1a2b3c4d5e6f", false).version_line();
        assert_eq!(line, "0.1.0 (1a2b3c4 2026-11-10)");
    }

    #[test]
    fn version_line_dirty() {
        let line = info("1a2b3c4d5e6f", true).version_line();
        assert_eq!(line, "0.1.0 (1a2b3c4 2026-11-10, modified)");
    }

    #[test]
    fn version_line_without_commit_is_the_version() {
        assert_eq!(info("", true).version_line(), "0.1.0");
    }

    #[test]
    fn or_empty_is_const_and_empty_for_unset() {
        const UNSET: &str = or_empty(None);
        const SET: &str = or_empty(Some("x"));
        assert_eq!((UNSET, SET), ("", "x"));
        // No W2T_* values are set when this crate's own tests compile, so
        // the macro, in a static, gives the version alone.
        static OWN: BuildInfo = crate::build_info!();
        assert_eq!(OWN.commit, "");
        assert!(!OWN.dirty);
        assert_eq!(OWN.version_line(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn version_line_with_short_commit_uses_it_whole() {
        assert_eq!(info("abc", false).version_line(), "0.1.0 (abc 2026-11-10)");
    }

    /// A fresh folder under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let name = format!(
                "w2t-kit-build-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            );
            let dir = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create scratch dir");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Runs git in `dir` with an identity, ignoring the user's own config.
    fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("run git");
        assert!(status.status.success(), "git {args:?} failed");
    }

    /// A repo with one commit holding `src/main.rs` and `Cargo.toml`.
    fn committed_repo() -> Scratch {
        let s = Scratch::new();
        std::fs::create_dir_all(s.0.join("src")).expect("mkdir src");
        std::fs::write(s.0.join("src/main.rs"), "fn main() {}\n").expect("write main");
        std::fs::write(s.0.join("Cargo.toml"), "[package]\n").expect("write toml");
        run_git(&s.0, &["init", "-q"]);
        run_git(&s.0, &["add", "."]);
        run_git(&s.0, &["commit", "-q", "-m", "first"]);
        s
    }

    fn value<'a>(lines: &'a [String], key: &str) -> &'a str {
        let prefix = format!("cargo:rustc-env={key}=");
        lines
            .iter()
            .find_map(|l| l.strip_prefix(&prefix))
            .unwrap_or("<missing>")
    }

    #[test]
    fn stamp_lines_for_a_clean_repo() {
        let repo = committed_repo();
        let lines = stamp_lines(&repo.0);
        let commit = value(&lines, "W2T_COMMIT");
        assert_eq!(commit.len(), 40);
        assert!(commit.chars().all(|c| c.is_ascii_hexdigit()));
        let date = value(&lines, "W2T_COMMIT_DATE");
        assert_eq!(date.len(), 10);
        assert_eq!(date.matches('-').count(), 2);
        assert_eq!(value(&lines, "W2T_DIRTY"), "");
        assert_eq!(
            value(&lines, "W2T_SOURCE_DIR"),
            repo.0.display().to_string()
        );
        let watched = |p: &str| {
            let want = format!("cargo:rerun-if-changed={}", repo.0.join(p).display());
            lines.contains(&want)
        };
        assert!(watched(".git/HEAD"));
        assert!(watched("src"));
        assert!(watched("Cargo.toml"));
        assert!(!watched("Cargo.lock"), "absent paths are not watched");
        assert!(!watched("crates"));
    }

    #[test]
    fn a_repo_with_no_commits_still_watches_the_commit_log() {
        let s = Scratch::new();
        run_git(&s.0, &["init", "-q"]);
        let lines = stamp_lines(&s.0);
        let want = format!(
            "cargo:rerun-if-changed={}",
            s.0.join(".git/logs/HEAD").display()
        );
        assert!(!s.0.join(".git/logs/HEAD").exists());
        assert!(lines.contains(&want), "{lines:?}");
        assert_eq!(value(&lines, "W2T_COMMIT"), "");
    }

    #[test]
    fn stamp_lines_for_a_dirty_repo() {
        let repo = committed_repo();
        std::fs::write(repo.0.join("src/main.rs"), "fn main() { }\n").expect("edit main");
        let lines = stamp_lines(&repo.0);
        assert_eq!(value(&lines, "W2T_DIRTY"), "1");
        assert_eq!(value(&lines, "W2T_COMMIT").len(), 40);
    }

    #[test]
    fn stamp_lines_ignore_changes_outside_the_source() {
        let repo = committed_repo();
        std::fs::write(repo.0.join("notes.txt"), "scratch\n").expect("write notes");
        assert_eq!(value(&stamp_lines(&repo.0), "W2T_DIRTY"), "");
    }

    #[test]
    fn stamp_lines_find_the_root_above_a_crate_folder() {
        let repo = committed_repo();
        let krate = repo.0.join("crates/tool-core");
        std::fs::create_dir_all(&krate).expect("mkdir crate");
        let lines = stamp_lines(&krate);
        assert_eq!(
            value(&lines, "W2T_SOURCE_DIR"),
            repo.0.display().to_string()
        );
        assert_eq!(value(&lines, "W2T_COMMIT").len(), 40);
    }

    #[test]
    fn stamp_lines_without_git_are_empty() {
        let dir = Scratch::new();
        let lines = stamp_lines(&dir.0);
        assert_eq!(value(&lines, "W2T_COMMIT"), "");
        assert_eq!(value(&lines, "W2T_COMMIT_DATE"), "");
        assert_eq!(value(&lines, "W2T_DIRTY"), "");
        assert_eq!(value(&lines, "W2T_SOURCE_DIR"), dir.0.display().to_string());
        assert!(!lines.iter().any(|l| l.contains(".git")));
    }
}
