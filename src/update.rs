//! `update` and `update --apply`: checking for a newer build of a tool, and
//! installing it.
//!
//! The check runs `git fetch` in the clone the build came from
//! ([`BuildInfo::source_dir`]) and compares the build's commit with
//! `origin/main`. It uses the user's own git access and sends nothing about
//! the user anywhere. [`apply`] fast-forwards that clone and runs
//! `make install`; it never discards local changes. It trusts the repo: whoever
//! can push to `origin/main` can change what gets installed (Security.md).
//!
//! Git never prompts, takes no optional locks that would get in the way of
//! the user's own git commands, is stopped if it runs too long, and its
//! messages are scrubbed of credentials in URLs before anyone sees them.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::build::BuildInfo;
use crate::error::{Error, Result};

/// Commits listed in a status, newest first, at most.
const MAX_CHANGES: usize = 30;

/// Longest any git call may take (a fetch over a slow network).
const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// One commit the installed build lacks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// The commit's short id.
    pub id: String,
    /// The commit's subject line.
    pub subject: String,
}

/// How the installed build compares with `origin/main`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateStatus {
    /// `Some(true)` if nothing newer exists, `None` if it could not be
    /// checked (see `reason`).
    pub up_to_date: Option<bool>,
    /// Commits on `origin/main` that the installed build lacks.
    pub behind_by: Option<u32>,
    /// Those commits, newest first (at most 30).
    pub changes: Vec<Change>,
    /// The update steps (the tool's UPDATE.md), for an agent to follow.
    pub steps: String,
    /// Why the check could not complete, or a caveat about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl UpdateStatus {
    fn unchecked(steps: &str, reason: String) -> Self {
        Self {
            up_to_date: None,
            behind_by: None,
            changes: Vec::new(),
            steps: steps.to_owned(),
            reason: Some(reason),
        }
    }
}

/// What [`apply`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApplyReport {
    /// The commands it ran, in order.
    pub ran: Vec<String>,
    /// The short id of the source folder's commit before.
    pub from: String,
    /// The short id of its commit after.
    pub to: String,
}

/// Checks `build` against `origin/main`. `steps` is the tool's UPDATE.md.
/// Never fails: a check that cannot complete says why in
/// [`UpdateStatus::reason`].
#[must_use]
pub fn check_build(build: &BuildInfo, steps: &str) -> UpdateStatus {
    check(
        Path::new(build.source_dir),
        build.commit,
        build.dirty,
        steps,
    )
}

/// [`check_build`] for a source folder, the commit built from it and whether
/// that build had uncommitted changes.
#[must_use]
pub fn check(dir: &Path, commit: &str, dirty: bool, steps: &str) -> UpdateStatus {
    if commit.is_empty() {
        return UpdateStatus::unchecked(
            steps,
            "This build has no git commit recorded, so it cannot be compared".into(),
        );
    }
    if dir.as_os_str().is_empty() {
        return UpdateStatus::unchecked(steps, "This build has no source folder recorded".into());
    }
    if !dir.is_dir() {
        return UpdateStatus::unchecked(
            steps,
            format!("The source folder {} no longer exists", dir.display()),
        );
    }
    if !dir.join(".git").exists() {
        return UpdateStatus::unchecked(
            steps,
            format!("The source folder {} is not a git clone", dir.display()),
        );
    }
    if let Err(e) = git(dir, &["fetch", "--quiet", "origin", "main"]) {
        return UpdateStatus::unchecked(steps, format!("Could not fetch from origin: {e}"));
    }
    compare(dir, commit, dirty, steps)
}

/// Compares `commit` with `origin/main` in `dir`, which has just been
/// fetched. A build with uncommitted changes, or with commits that are not
/// on `main`, is not up to date: an update reinstalls it from `main`.
fn compare(dir: &Path, commit: &str, dirty: bool, steps: &str) -> UpdateStatus {
    if git(dir, &["cat-file", "-e", &format!("{commit}^{{commit}}")]).is_err() {
        let mut s = UpdateStatus::unchecked(
            steps,
            "The installed build's commit is not in the clone; updating reinstalls from main"
                .into(),
        );
        s.up_to_date = Some(false);
        return s;
    }
    let range = format!("{commit}..origin/main");
    let found = (|| {
        let behind = git(dir, &["rev-list", "--count", &range])?;
        let ahead = git(
            dir,
            &["rev-list", "--count", &format!("origin/main..{commit}")],
        )?;
        let log = git(
            dir,
            &[
                "log",
                &format!("--max-count={MAX_CHANGES}"),
                "--format=%h %s",
                &range,
            ],
        )?;
        Ok::<_, String>((behind, ahead, log))
    })();
    let (behind, ahead, log) = match found {
        Ok(v) => v,
        Err(e) => return UpdateStatus::unchecked(steps, e),
    };
    let behind = behind.parse::<u32>().unwrap_or(0);
    let ahead = ahead.parse::<u32>().unwrap_or(0);
    let mut notes = Vec::new();
    if ahead > 0 {
        notes.push(format!(
            "The installed build has {ahead} commit(s) not on main (a local or unmerged build)"
        ));
    }
    if dirty {
        notes.push("The installed build had uncommitted changes".to_owned());
    }
    UpdateStatus {
        up_to_date: Some(behind == 0 && ahead == 0 && !dirty),
        behind_by: Some(behind),
        changes: log
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(id, subject)| Change {
                id: id.to_owned(),
                subject: subject.to_owned(),
            })
            .collect(),
        steps: steps.to_owned(),
        reason: (!notes.is_empty()).then(|| notes.join("; ")),
    }
}

/// Installs the newest build: fast-forwards the source clone in `dir` to
/// `origin/main`, then runs `make install` there. `progress` gets a line
/// before each step.
///
/// # Errors
/// [`Error::Update`], naming the step that failed. Tracked local changes, a
/// branch other than `main` or a detached HEAD stop it before anything is
/// changed; they are never discarded.
pub fn apply(dir: &Path, progress: impl Fn(&str)) -> Result<ApplyReport> {
    if !dir.join(".git").exists() {
        return Err(refuse(
            format!("The source folder {} is not a git clone", dir.display()),
            "Reinstall the tool from a fresh git clone, following its UPDATE.md.",
        ));
    }
    let changed = git(dir, &["status", "--porcelain", "--untracked-files=no"])
        .map_err(|e| refuse(e, "Check that git works in the source folder."))?;
    if !changed.is_empty() {
        return Err(refuse(
            format!("{} has uncommitted changes", dir.display()),
            "Commit or stash them, then run update --apply again. Nothing was changed.",
        ));
    }
    let branch = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .unwrap_or_else(|_| "a detached HEAD".into());
    if branch != "main" {
        return Err(refuse(
            format!("{} is on {branch}, not main", dir.display()),
            "Switch it to main with `git switch main`, then run update --apply again. \
             Nothing was changed.",
        ));
    }
    let from = short_head(dir)?;
    let mut ran = Vec::new();
    let pull = "git pull --ff-only origin main";
    progress(pull);
    git(dir, &["pull", "--ff-only", "--quiet", "origin", "main"]).map_err(|e| {
        refuse(
            format!("`{pull}` failed: {e}"),
            "Check the network and that main can fast-forward, then try again.",
        )
    })?;
    ran.push(pull.to_owned());
    let to = short_head(dir)?;
    progress("make install (this can take a few minutes)");
    let out = Command::new("make")
        .arg("install")
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            refuse(
                format!("Could not run make: {e}"),
                "Install make and cargo and put them on PATH, then run `make install` in the \
                 source folder.",
            )
        })?;
    if !out.status.success() {
        return Err(refuse(
            format!(
                "`make install` failed after the code was updated: {}",
                last_line(&out.stderr)
            ),
            "Run `make install` in the source folder to see the full error.",
        ));
    }
    ran.push("make install".to_owned());
    Ok(ApplyReport { ran, from, to })
}

fn refuse(reason: String, next: &str) -> Error {
    Error::Update {
        reason,
        next: next.to_owned(),
    }
}

fn short_head(dir: &Path) -> Result<String> {
    git(dir, &["rev-parse", "--short", "HEAD"])
        .map_err(|e| refuse(e, "Check that git works in the source folder."))
}

fn last_line(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let line = text.lines().rev().find(|l| !l.trim().is_empty());
    redact(line.unwrap_or("no output").trim())
}

/// Replaces the user and password in any `scheme://user:pass@host` in `text`
/// so a remote URL with credentials never reaches output.
fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '/' || c == '\'' || c == '"')
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(at) => {
                out.push_str("<redacted>");
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// The SSH command git should use: the user's own (`GIT_SSH_COMMAND` or
/// `core.sshCommand`), or plain `ssh`, with batch mode so it fails instead of
/// asking for a passphrase.
fn ssh_command(dir: &Path) -> String {
    let own = std::env::var("GIT_SSH_COMMAND")
        .ok()
        .filter(|c| !c.trim().is_empty())
        .or_else(|| {
            Command::new("git")
                .arg("--no-optional-locks")
                .arg("-C")
                .arg(dir)
                .args(["config", "--get", "core.sshCommand"])
                .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap_or(dir))
                .stdin(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .filter(|c| !c.is_empty())
        })
        .unwrap_or_else(|| "ssh".into());
    format!("{own} -o BatchMode=yes")
}

/// Runs git in `dir` only, returning its trimmed output on success. Its
/// output is read as it arrives, so a long answer cannot stall it. On
/// failure the message is git's first error line, with credentials removed.
fn git(dir: &Path, args: &[&str]) -> std::result::Result<String, String> {
    let mut child = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap_or(dir))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", ssh_command(dir))
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run git: {e}"))?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_string(&mut text);
            }
            text
        })
    };
    let stdout = drain(child.stdout.take().map(|p| Box::new(p) as _));
    let stderr = drain(child.stderr.take().map(|p| Box::new(p) as _));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() > GIT_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("git {} took too long", args[0]));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("could not wait for git: {e}")),
        }
    };
    let out = stdout.join().unwrap_or_default();
    let err = stderr.join().unwrap_or_default();
    if status.success() {
        Ok(out.trim().to_owned())
    } else {
        Err(format!(
            "git {} failed: {}",
            args[0],
            redact(err.lines().next().unwrap_or_default().trim())
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const STEPS: &str = "Run `make install`.";

    /// A temp folder holding a bare `origin.git` and a clone of it, removed
    /// on drop. Nothing here touches the network.
    struct Repo(PathBuf);

    impl Repo {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "w2t-kit-update-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("create temp folder");
            let r = Self(root);
            r.run(".", &["init", "-q", "--bare", "-b", "main", "origin.git"]);
            r.run(".", &["clone", "-q", "origin.git", "seed"]);
            r.run("seed", &["checkout", "-q", "-b", "main"]);
            r.commit("seed", "one");
            r.run("seed", &["push", "-q", "origin", "main"]);
            r.run(".", &["clone", "-q", "origin.git", "clone"]);
            r
        }

        fn run(&self, dir: &str, args: &[&str]) -> String {
            let out = Command::new("git")
                .current_dir(self.0.join(dir))
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        fn commit(&self, dir: &str, subject: &str) {
            self.run(dir, &["commit", "-q", "--allow-empty", "-m", subject]);
        }

        /// Adds `n` commits to origin's main, through the seed clone.
        fn push_commits(&self, n: usize) {
            for i in 1..=n {
                self.commit("seed", &format!("change {i}"));
            }
            self.run("seed", &["push", "-q", "origin", "main"]);
        }

        fn clone_dir(&self) -> PathBuf {
            self.0.join("clone")
        }

        fn head(&self) -> String {
            self.run("clone", &["rev-parse", "HEAD"])
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn up_to_date_when_the_build_is_origin_main() {
        let r = Repo::new();
        let s = check(&r.clone_dir(), &r.head(), false, STEPS);
        assert_eq!(s.up_to_date, Some(true));
        assert_eq!(s.behind_by, Some(0));
        assert!(s.changes.is_empty() && s.reason.is_none());
        assert_eq!(s.steps, STEPS);
    }

    #[test]
    fn behind_lists_the_changes_newest_first() {
        let r = Repo::new();
        let built = r.head();
        r.push_commits(2);
        let s = check(&r.clone_dir(), &built, false, STEPS);
        assert_eq!((s.up_to_date, s.behind_by), (Some(false), Some(2)));
        let subjects: Vec<&str> = s.changes.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(subjects, ["change 2", "change 1"]);
        assert!(s.changes.iter().all(|c| c.id.len() >= 7));
    }

    #[test]
    fn the_change_list_is_capped_at_thirty() {
        let r = Repo::new();
        let built = r.head();
        r.push_commits(35);
        let s = check(&r.clone_dir(), &built, false, STEPS);
        assert_eq!(s.behind_by, Some(35));
        assert_eq!(s.changes.len(), 30);
        assert_eq!(s.changes[0].subject, "change 35");
    }

    #[test]
    fn a_dirty_or_unmerged_build_is_not_up_to_date() {
        let r = Repo::new();
        let built = r.head();
        assert_eq!(
            check(&r.clone_dir(), &built, true, STEPS).up_to_date,
            Some(false)
        );
        r.commit("clone", "local work");
        let local = r.head();
        let s = check(&r.clone_dir(), &local, false, STEPS);
        assert_eq!(s.up_to_date, Some(false));
        assert!(s.reason.unwrap_or_default().contains("not on main"));
    }

    #[test]
    fn a_commit_missing_from_the_clone_is_not_up_to_date() {
        let r = Repo::new();
        let s = check(
            &r.clone_dir(),
            "0123456789abcdef0123456789abcdef01234567",
            false,
            STEPS,
        );
        assert_eq!(s.up_to_date, Some(false));
        assert!(s.reason.unwrap_or_default().contains("not in the clone"));
    }

    #[test]
    fn a_check_that_cannot_run_says_why() {
        let r = Repo::new();
        let c = r.head();
        let plain = r.0.join("plain");
        std::fs::create_dir_all(&plain).expect("mkdir plain");
        let reason = |s: UpdateStatus| {
            assert_eq!(s.up_to_date, None);
            assert_eq!(s.steps, STEPS);
            s.reason.unwrap_or_default()
        };
        assert!(reason(check(&plain, &c, false, STEPS)).contains("not a git clone"));
        assert!(reason(check(&r.0.join("gone"), &c, false, STEPS)).contains("no longer exists"));
        assert!(reason(check(Path::new(""), &c, false, STEPS)).contains("no source folder"));
        assert!(reason(check(&r.clone_dir(), "", false, STEPS)).contains("no git commit"));
        // A fetch that fails: origin points at a folder that is not there.
        r.run(
            "clone",
            &[
                "remote",
                "set-url",
                "origin",
                "/nonexistent/w2t-kit-origin.git",
            ],
        );
        assert!(reason(check(&r.clone_dir(), &c, false, STEPS)).contains("Could not fetch"));
    }

    #[test]
    fn check_build_reads_the_build_info() {
        let r = Repo::new();
        let build = BuildInfo {
            version: "0.1.0",
            commit: Box::leak(r.head().into_boxed_str()),
            commit_date: "2026-12-16",
            source_dir: Box::leak(r.clone_dir().display().to_string().into_boxed_str()),
            dirty: false,
        };
        assert_eq!(check_build(&build, STEPS).up_to_date, Some(true));
    }

    #[test]
    fn credentials_in_urls_are_removed_from_messages() {
        assert_eq!(
            redact("fatal: unable to access 'https://bob:s3cret@example.com/x.git/': 403"),
            "fatal: unable to access 'https://<redacted>@example.com/x.git/': 403"
        );
        assert_eq!(
            redact("see https://example.com/a and ssh://git@host/r"),
            "see https://example.com/a and ssh://<redacted>@host/r"
        );
        assert_eq!(redact("no urls here"), "no urls here");
    }

    #[test]
    fn apply_refuses_local_changes_and_other_branches_and_changes_nothing() {
        let r = Repo::new();
        let dir = r.clone_dir();
        let before = r.head();
        r.push_commits(1);
        std::fs::write(dir.join("f.txt"), "a").expect("write file");
        r.run("clone", &["add", "f.txt"]);
        let err = apply(&dir, |_| {}).expect_err("tracked change");
        assert_eq!(err.class(), "update");
        assert!(err.to_string().contains("uncommitted changes"), "{err}");
        assert_eq!(r.head(), before);
        r.run("clone", &["reset", "-q"]);

        r.run("clone", &["checkout", "-q", "-b", "work"]);
        let err = apply(&dir, |_| {}).expect_err("other branch");
        assert!(err.to_string().contains("on work, not main"), "{err}");
        assert!(err.next("t").contains("git switch main"));
        assert_eq!(r.head(), before);

        r.run("clone", &["checkout", "-q", "--detach"]);
        let err = apply(&dir, |_| {}).expect_err("detached");
        assert!(err.to_string().contains("detached"), "{err}");
        assert_eq!(r.head(), before);
        assert!(dir.join("f.txt").exists(), "untracked file left alone");
    }

    #[test]
    fn apply_fast_forwards_a_clean_clone_and_runs_make_install() {
        let r = Repo::new();
        let dir = r.clone_dir();
        let marker = r.0.join("installed.marker");
        std::fs::write(
            dir.join("Makefile"),
            format!("install:\n\ttouch '{}'\n", marker.display()),
        )
        .expect("write Makefile");
        r.run("clone", &["add", "Makefile"]);
        r.commit("clone", "add Makefile");
        r.run("clone", &["push", "-q", "origin", "main"]);
        r.run("seed", &["pull", "-q", "origin", "main"]);
        r.push_commits(2);
        let before = r.run("clone", &["rev-parse", "--short", "HEAD"]);
        assert!(!marker.exists());

        let lines = std::cell::RefCell::new(Vec::new());
        let report = apply(&dir, |l| lines.borrow_mut().push(l.to_owned())).expect("apply");
        assert_eq!(
            report.ran,
            ["git pull --ff-only origin main", "make install"]
        );
        assert_eq!(report.from, before);
        assert_eq!(
            report.to,
            r.run("origin.git", &["rev-parse", "--short", "main"])
        );
        assert_ne!(report.from, report.to);
        assert!(marker.exists(), "make install ran");
        assert_eq!(lines.borrow().len(), 2);
        assert_eq!(r.run("clone", &["log", "-1", "--format=%s"]), "change 2");
    }

    #[test]
    fn apply_reports_a_failing_make_install() {
        let r = Repo::new();
        let dir = r.clone_dir();
        std::fs::write(dir.join("Makefile"), "install:\n\tfalse\n").expect("write Makefile");
        r.run("clone", &["add", "Makefile"]);
        r.commit("clone", "add Makefile");
        r.run("clone", &["push", "-q", "origin", "main"]);
        let err = apply(&dir, |_| {}).expect_err("make fails");
        assert!(err.to_string().contains("`make install` failed"), "{err}");
    }
}
