//! The command-line pieces every tool's `<name>` command shares, so
//! `auth login|status|logout`, `update [--apply]`, `mcp install --client`,
//! `--json` and `--version` look and behave the same in every tool.
//!
//! Taken from the `main.rs` of the tools this kit was taken from: a global `--json`, errors as
//! `error: ...` on stderr with exit code 1, and the same three families of
//! commands. The tool keeps its own app commands and its own `main`; this
//! module gives it clap pieces to drop in and small handlers to call.
//!
//! ```
//! use w2t_kit::cli::{AuthCommand, McpCommand, OutputArgs, UpdateArgs};
//! use clap::{Parser, Subcommand};
//!
//! #[derive(Parser)]
//! #[command(name = "mytool", version = "0.1.0 (1a2b3c4 2026-12-17)")]
//! struct Cli {
//!     #[command(flatten)]
//!     output: OutputArgs, // --json, accepted before or after the subcommand
//!     #[command(subcommand)]
//!     command: Command,
//! }
//!
//! #[derive(Subcommand)]
//! enum Command {
//!     /// The tool's own commands sit beside the shared ones.
//!     Today,
//!     #[command(subcommand)]
//!     Auth(AuthCommand),
//!     Update(UpdateArgs),
//!     #[command(subcommand)]
//!     Mcp(McpCommand),
//! }
//!
//! let cli = Cli::try_parse_from(["mytool", "auth", "status", "--json"]).unwrap();
//! assert!(cli.output.json);
//! ```
//!
//! In `main`, a tool prints with [`print_result`], handles `auth status`,
//! `auth logout`, `update` and `mcp install` with the functions here, writes
//! `auth login` itself (it owns the sign-in and its session type; use
//! [`signed_in_line`] and [`profile_warning`] for the shared wording), and
//! turns any [`Error`] into its exit code with [`report_failure`]. For
//! `--version`, set `#[command(version = ...)]` to the tool's
//! `BuildInfo::version_line()`.
//!
//! Output rules (Security.md, "What's printed"): results go to stdout,
//! progress and warnings to stderr only, so `--json` output stays clean, and
//! nothing here prints a session or its contents. Text from outside the tool
//! has control characters (terminal escape codes) removed. A write to a
//! closed stdout, as when piped into `head`, is ignored rather than a panic.

use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::json;

use crate::build::BuildInfo;
use crate::error::{Error, Result};
use crate::install::{self, Client, McpTool};
use crate::session::SessionStore;
use crate::signin::Captured;
use crate::update::{self, ApplyReport, UpdateStatus};

/// The exit code for any failure, as in those tools.
pub const EXIT_FAILURE: u8 = 1;

/// The global `--json` flag. `#[command(flatten)]` it into the tool's own
/// `Parser`; it is accepted before or after any subcommand.
#[derive(Debug, Clone, Copy, Default, Args)]
pub struct OutputArgs {
    /// Print machine-readable JSON instead of text.
    #[arg(long, global = true)]
    pub json: bool,
}

/// `<tool> auth ...`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum AuthCommand {
    /// Open Chrome, sign in, and store the session.
    Login {
        /// Seconds to wait for sign-in.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
    },
    /// Show whether a session is stored and when it expires.
    Status,
    /// Delete the stored session from the key store.
    Logout,
}

/// `<tool> update [--apply]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Args)]
pub struct UpdateArgs {
    /// Pull the newest code into the source clone and run `make install`.
    #[arg(long)]
    pub apply: bool,
}

/// `<tool> mcp ...`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum McpCommand {
    /// Print the command or config that adds the tool's MCP server to a client.
    Install {
        /// Which client.
        #[arg(long, value_enum, default_value_t = ClientArg::Claude)]
        client: ClientArg,
    },
}

/// The clients `mcp install` knows, as clap sees them. An unknown name is a
/// parse error that lists the valid ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClientArg {
    /// Claude Code.
    Claude,
    /// OpenAI Codex CLI.
    Codex,
    /// Cursor, or any client using `mcpServers` JSON.
    Cursor,
}

impl From<ClientArg> for Client {
    fn from(c: ClientArg) -> Self {
        match c {
            ClientArg::Claude => Self::Claude,
            ClientArg::Codex => Self::Codex,
            ClientArg::Cursor => Self::Cursor,
        }
    }
}

impl ClientArg {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
        }
    }
}

// ------------------------------------------------------------------ output

/// Removes control characters other than newline and tab.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// One line to `out`. A failed write (closed pipe) is ignored: there is
/// nobody left to tell.
fn put(out: &mut impl Write, text: &str) {
    let _ = writeln!(out, "{}", clean(text));
}

/// Prints a result: `value` as pretty JSON with `json`, else `human` (the
/// tool's own text). Both go to `out`, which is stdout in a tool.
pub fn print_result(out: &mut impl Write, json: bool, value: &impl Serialize, human: &str) {
    if json {
        // A Serialize value of the kit's or the tool's own types does not
        // fail; if one ever does, say so as JSON rather than print nothing.
        let text = serde_json::to_string_pretty(value)
            .unwrap_or_else(|e| json!({ "error": e.to_string() }).to_string());
        put(out, &text);
    } else {
        put(out, human);
    }
}

/// Like [`print_result`], for a result that carries third-party text
/// (titles, names, page content). With `json`, an object gains
/// `untrusted_text: true`, as the MCP results do, so an agent reading the
/// CLI's JSON treats the text as data. Without `json` the human text is
/// printed unchanged.
pub fn print_untrusted(out: &mut impl Write, json: bool, value: &impl Serialize, human: &str) {
    if json {
        let marked = match serde_json::to_value(value) {
            Ok(v) => crate::mcp::mark_untrusted(v),
            Err(e) => json!({ "error": e.to_string() }),
        };
        print_result(out, true, &marked, human);
    } else {
        put(out, human);
    }
}

/// Reports a failure and returns the exit code to use ([`EXIT_FAILURE`]).
///
/// With `json`, `{class, reason, next}` goes to `out` (stdout) as JSON, so a
/// script reading stdout always gets JSON. Without, `error: reason. next`
/// goes to `err` (stderr), as in those tools.
#[must_use]
pub fn report_failure(
    out: &mut impl Write,
    err: &mut impl Write,
    json: bool,
    tool: &str,
    error: &Error,
) -> u8 {
    let f = error.failure(tool);
    if json {
        let value = json!({ "class": f.class, "reason": f.reason, "next": f.next });
        print_result(out, true, &value, "");
    } else {
        put(err, &format!("error: {f}"));
    }
    EXIT_FAILURE
}

/// A progress line to `err` (stderr), never stdout.
pub fn write_progress(err: &mut impl Write, line: &str) {
    put(err, line);
}

/// A progress line to the real stderr. Pass it as the `progress` callback of
/// `signin::run` and `update::apply`: `|m| cli::progress(m)`.
pub fn progress(line: &str) {
    write_progress(&mut std::io::stderr(), line);
}

// ------------------------------------------------------------------- login

/// The line a tool prints after `auth login` succeeds, e.g.
/// `Signed in as Test User (user1). Session stored in the system key store.`
#[must_use]
pub fn signed_in_line(who: &str) -> String {
    format!("Signed in as {who}. Session stored in the system key store.")
}

/// The warning to print on stderr after `auth login` when the sign-in could
/// not confirm it cleared its captured values from the Chrome profile.
#[must_use]
pub fn profile_warning(captured: &Captured) -> Option<&'static str> {
    (!captured.profile_cleared).then_some(
        "warning: a copy of the sign-in may remain in the tool's Chrome profile folder; \
         `auth logout` does not remove it, so delete that folder if this computer is shared",
    )
}

// -------------------------------------------------------------------- auth

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Formats a span of seconds as `2h 5m` or `45m`.
fn span(secs: i64) -> String {
    let mins = secs.max(0) / 60;
    match (mins / 60, mins % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// `auth status`: whether a session is stored, and when it expires. It never
/// prints the session. `expires_at` is the session's expiry as Unix seconds,
/// which the tool reads from its own session type (`None` if it does not
/// know); a stored session with no known expiry is reported as such. Not
/// being signed in is a status, not a failure.
///
/// # Errors
/// [`Error::NoKeyStore`] or [`Error::Keychain`] if the key store cannot be read.
pub fn auth_status(
    out: &mut impl Write,
    json: bool,
    tool: &str,
    store: &SessionStore,
    expires_at: Option<i64>,
) -> Result<()> {
    auth_status_at(out, json, tool, store, expires_at, now_unix())
}

fn auth_status_at(
    out: &mut impl Write,
    json: bool,
    tool: &str,
    store: &SessionStore,
    expires_at: Option<i64>,
    now: i64,
) -> Result<()> {
    let stored = store.exists()?;
    let expires_at = expires_at.filter(|_| stored);
    let expired = expires_at.map(|t| t <= now);
    let human = match (stored, expires_at) {
        (false, _) => format!("Not signed in. Run `{tool} auth login`."),
        (true, None) => "Signed in. When the session expires is not known.".to_owned(),
        (true, Some(t)) if t <= now => format!(
            "A session is stored but it expired {} ago. Run `{tool} auth login`.",
            span(now - t)
        ),
        (true, Some(t)) => format!("Signed in. The session expires in {}.", span(t - now)),
    };
    let value = json!({ "signed_in": stored, "expires_at": expires_at, "expired": expired });
    print_result(out, json, &value, &human);
    Ok(())
}

/// `auth logout`: deletes the stored session, and says so even when none
/// was stored. The tool deletes anything else it keeps (a cache, the Chrome
/// profile) itself.
///
/// # Errors
/// [`Error::NoKeyStore`] or [`Error::Keychain`] if the key store refuses.
pub fn auth_logout(out: &mut impl Write, json: bool, store: &SessionStore) -> Result<()> {
    let was_stored = store.exists()?;
    store.delete()?;
    let human = if was_stored {
        "Session removed."
    } else {
        "No session was stored, so there was nothing to remove."
    };
    let value = json!({ "signed_in": false, "was_stored": was_stored });
    print_result(out, json, &value, human);
    Ok(())
}

// ------------------------------------------------------------------ update

/// Prints what `update` found: `installed` is the build's version line.
pub fn print_update_status(
    out: &mut impl Write,
    json: bool,
    installed: &str,
    status: &UpdateStatus,
    applied: Option<&ApplyReport>,
) {
    let mut lines = vec![format!("Installed  {installed}")];
    match (status.up_to_date, status.behind_by) {
        (Some(true), _) => lines.push("Up to date.".to_owned()),
        (_, Some(0)) => lines.push(
            "Nothing newer on origin/main, but this build differs from it: --apply reinstalls it."
                .to_owned(),
        ),
        (_, Some(n)) => {
            lines.push(format!("{n} newer change(s) on origin/main:"));
            lines.extend(
                status
                    .changes
                    .iter()
                    .map(|c| format!("  {} {}", c.id, c.subject)),
            );
            if n as usize > status.changes.len() {
                lines.push(format!("  (the newest {} shown)", status.changes.len()));
            }
        }
        _ => {}
    }
    if let Some(reason) = &status.reason {
        lines.push(format!("Note: {reason}"));
    }
    if let Some(a) = applied {
        lines.push(format!(
            "Updated {} -> {}. Reconnect the MCP server in your agent to load it.",
            a.from, a.to
        ));
    }
    let value = json!({ "installed": installed, "status": status, "applied": applied });
    print_result(out, json, &value, &lines.join("\n"));
}

/// `update [--apply]`: checks this build against `origin/main` and prints
/// the result; with `apply`, also pulls and reinstalls, with progress on
/// stderr. `steps` is the tool's UPDATE.md. `update` runs before any app
/// config is read, so a broken config cannot stop the fix.
///
/// # Errors
/// [`Error::Update`] if the check could not complete (its reason says why),
/// and whatever `update::apply` refuses with.
pub fn update(
    out: &mut impl Write,
    json: bool,
    build: &BuildInfo,
    steps: &str,
    apply: bool,
) -> Result<()> {
    let status = update::check_build(build, steps);
    if status.up_to_date.is_none() {
        return Err(Error::Update {
            reason: format!(
                "Could not check for updates: {}",
                status.reason.as_deref().unwrap_or("unknown reason")
            ),
            next: "Follow the steps in UPDATE.md by hand, or try again later.".to_owned(),
        });
    }
    let applied = if apply && status.up_to_date != Some(true) {
        Some(update::apply(Path::new(build.source_dir), progress)?)
    } else {
        None
    };
    print_update_status(out, json, &build.version_line(), &status, applied.as_ref());
    Ok(())
}

// --------------------------------------------------------------------- mcp

/// `mcp install --client ...`: prints the registration for `client` and
/// never writes any config. `mcp_binary` is the tool's `-mcp` binary (see
/// `install::sibling_mcp_path`); a missing one is a warning on `err`.
pub fn mcp_install(
    out: &mut impl Write,
    err: &mut impl Write,
    json: bool,
    tool: &str,
    client: ClientArg,
    mcp_binary: &Path,
    tools: &[McpTool],
) {
    if !mcp_binary.exists() {
        write_progress(
            err,
            &format!(
                "warning: {} does not exist yet; run `make install` first",
                mcp_binary.display()
            ),
        );
    }
    let text = install::registration(client.into(), tool, mcp_binary, tools);
    let value = json!({ "client": client.name(), "registration": text });
    print_result(out, json, &value, &text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::testing::in_memory;
    use crate::update::Change;
    use clap::Parser;
    use clap::error::ErrorKind;
    use serde_json::Value;

    #[derive(Debug, Parser)]
    #[command(name = "demo", version = "0.1.0 (1a2b3c4 2026-12-17)")]
    struct Demo {
        #[command(flatten)]
        output: OutputArgs,
        #[command(subcommand)]
        command: Command,
    }

    #[derive(Debug, Subcommand)]
    enum Command {
        /// A command of the tool's own.
        Today,
        #[command(subcommand)]
        Auth(AuthCommand),
        Update(UpdateArgs),
        #[command(subcommand)]
        Mcp(McpCommand),
    }

    fn parse(args: &[&str]) -> std::result::Result<Demo, clap::Error> {
        Demo::try_parse_from(std::iter::once("demo").chain(args.iter().copied()))
    }

    fn text(buf: Vec<u8>) -> String {
        String::from_utf8(buf).expect("test output is UTF-8")
    }

    #[test]
    fn json_is_global_before_and_after_the_subcommand() {
        let before = parse(&["--json", "today"]).expect("parses");
        let after = parse(&["today", "--json"]).expect("parses");
        let deep = parse(&["auth", "status", "--json"]).expect("parses");
        let none = parse(&["today"]).expect("parses");
        assert!(before.output.json && after.output.json && deep.output.json);
        assert!(!none.output.json);
    }

    #[test]
    fn auth_commands_parse() {
        let cmd = |a: &[&str]| parse(a).expect("parses").command;
        assert!(matches!(
            cmd(&["auth", "login"]),
            Command::Auth(AuthCommand::Login { timeout: 300 })
        ));
        assert!(matches!(
            cmd(&["auth", "login", "--timeout", "60"]),
            Command::Auth(AuthCommand::Login { timeout: 60 })
        ));
        assert!(matches!(
            cmd(&["auth", "status"]),
            Command::Auth(AuthCommand::Status)
        ));
        assert!(matches!(
            cmd(&["auth", "logout"]),
            Command::Auth(AuthCommand::Logout)
        ));
    }

    #[test]
    fn update_and_apply_parse() {
        match parse(&["update"]).expect("parses").command {
            Command::Update(a) => assert!(!a.apply),
            other => panic!("wrong command: {other:?}"),
        }
        match parse(&["update", "--apply"]).expect("parses").command {
            Command::Update(a) => assert!(a.apply),
            other => panic!("wrong command: {other:?}"),
        }
    }

    #[test]
    fn mcp_install_clients_parse_and_unknown_is_refused() {
        let client = |a: &[&str]| match parse(a).expect("parses").command {
            Command::Mcp(McpCommand::Install { client }) => client,
            other => panic!("wrong command: {other:?}"),
        };
        assert_eq!(
            client(&["mcp", "install", "--client", "codex"]),
            ClientArg::Codex
        );
        assert_eq!(
            client(&["mcp", "install", "--client", "cursor"]),
            ClientArg::Cursor
        );
        assert_eq!(client(&["mcp", "install"]), ClientArg::Claude);
        let e = parse(&["mcp", "install", "--client", "vim"]).expect_err("unknown client");
        assert_eq!(e.kind(), ErrorKind::InvalidValue);
        assert!(e.to_string().contains("claude"), "lists the valid clients");
    }

    #[test]
    fn version_shows_the_version_line() {
        let e = parse(&["--version"]).expect_err("--version exits");
        assert_eq!(e.kind(), ErrorKind::DisplayVersion);
        assert!(e.to_string().contains("0.1.0 (1a2b3c4 2026-12-17)"));
    }

    #[test]
    fn print_result_is_pretty_json_or_human_text() {
        let value = json!({ "a": 1 });
        let mut out = Vec::new();
        print_result(&mut out, true, &value, "human");
        let s = text(out);
        assert!(s.contains("\n  \"a\": 1"), "pretty: {s}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&s).expect("JSON"),
            value
        );

        let mut out = Vec::new();
        print_result(&mut out, false, &value, "human");
        assert_eq!(text(out), "human\n");
    }

    #[test]
    fn control_characters_are_removed_but_layout_stays() {
        let mut out = Vec::new();
        print_result(&mut out, false, &(), "a\u{1b}[31mb\tc\nd");
        assert_eq!(text(out), "a[31mb\tc\nd\n");
    }

    #[test]
    fn failure_with_json_is_three_keys_on_stdout_and_exit_1() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = report_failure(&mut out, &mut err, true, "demo", &Error::SessionExpired);
        assert_eq!(code, 1);
        assert!(err.is_empty(), "stderr stays empty with --json");
        let v: serde_json::Value = serde_json::from_str(&text(out)).expect("valid JSON");
        let keys: Vec<&str> = v
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.len(), 3);
        assert_eq!(v["class"], "session_expired");
        assert_eq!(v["reason"], "The session is missing or has expired");
        assert!(
            v["next"]
                .as_str()
                .expect("string")
                .contains("demo auth login")
        );
    }

    #[test]
    fn failure_without_json_is_one_line_on_stderr_and_exit_1() {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = report_failure(&mut out, &mut err, false, "demo", &Error::SessionExpired);
        assert_eq!(code, 1);
        assert!(out.is_empty(), "stdout stays empty");
        assert_eq!(
            text(err),
            "error: The session is missing or has expired. Run `demo auth login` and sign in \
             in the window that opens, then try again.\n"
        );
    }

    #[test]
    fn progress_goes_to_the_error_writer_only() {
        let mut err = Vec::new();
        write_progress(&mut err, "Opening Chrome");
        assert_eq!(text(err), "Opening Chrome\n");
    }

    #[test]
    fn login_helpers() {
        assert_eq!(
            signed_in_line("Test User (u1)"),
            "Signed in as Test User (u1). Session stored in the system key store."
        );
        let mut c = Captured::default();
        assert!(profile_warning(&c).is_some());
        c.profile_cleared = true;
        assert!(profile_warning(&c).is_none());
    }

    #[derive(Serialize, serde::Deserialize)]
    struct Secret {
        token: String,
    }

    fn store_with_secret() -> SessionStore {
        let s = in_memory("demo");
        s.save(&Secret {
            token: "SECRET-TOKEN-123".into(),
        })
        .expect("saves");
        s
    }

    #[test]
    fn auth_status_reports_the_three_states_without_contents() {
        let status = |s: &SessionStore, exp: Option<i64>, json: bool| {
            let mut out = Vec::new();
            auth_status_at(&mut out, json, "demo", s, exp, 1_000).expect("status");
            text(out)
        };
        let empty = in_memory("demo");
        assert_eq!(
            status(&empty, Some(9_999), false),
            "Not signed in. Run `demo auth login`.\n"
        );

        let s = store_with_secret();
        assert_eq!(
            status(&s, Some(1_000 + 3_900), false),
            "Signed in. The session expires in 1h 5m.\n"
        );
        assert!(status(&s, Some(1_000 - 120), false).contains("expired 2m ago"));
        assert!(status(&s, None, false).contains("not known"));

        let j: serde_json::Value =
            serde_json::from_str(&status(&s, Some(4_000), true)).expect("JSON");
        assert_eq!(
            j,
            json!({ "signed_in": true, "expires_at": 4_000, "expired": false })
        );
        let j: serde_json::Value =
            serde_json::from_str(&status(&empty, Some(4_000), true)).expect("JSON");
        assert_eq!(
            j,
            json!({ "signed_in": false, "expires_at": null, "expired": null })
        );

        for out in [
            status(&s, Some(4_000), false),
            status(&s, Some(4_000), true),
        ] {
            assert!(!out.contains("SECRET-TOKEN"), "never prints the session");
        }
    }

    #[test]
    fn auth_logout_deletes_and_says_so_even_with_nothing_stored() {
        let s = store_with_secret();
        let mut out = Vec::new();
        auth_logout(&mut out, false, &s).expect("logout");
        assert_eq!(text(out), "Session removed.\n");
        assert!(!s.exists().expect("exists"));

        let mut out = Vec::new();
        auth_logout(&mut out, false, &s).expect("logout again");
        assert!(text(out).contains("No session was stored"));

        let mut out = Vec::new();
        auth_logout(&mut out, true, &s).expect("logout json");
        let j: serde_json::Value = serde_json::from_str(&text(out)).expect("JSON");
        assert_eq!(j, json!({ "signed_in": false, "was_stored": false }));
    }

    fn behind() -> UpdateStatus {
        UpdateStatus {
            up_to_date: Some(false),
            behind_by: Some(2),
            changes: vec![
                Change {
                    id: "abc1234".into(),
                    subject: "Fix the thing".into(),
                },
                Change {
                    id: "def5678".into(),
                    subject: "Add a thing".into(),
                },
            ],
            steps: "steps".into(),
            reason: None,
        }
    }

    #[test]
    fn update_status_prints_changes_and_the_applied_report() {
        let mut out = Vec::new();
        print_update_status(
            &mut out,
            false,
            "0.1.0 (1a2b3c4 2026-12-17)",
            &behind(),
            None,
        );
        let s = text(out);
        assert!(s.contains("Installed  0.1.0 (1a2b3c4 2026-12-17)"));
        assert!(s.contains(
            "2 newer change(s) on origin/main:\n  abc1234 Fix the thing\n  def5678 Add a thing"
        ));

        let report = ApplyReport {
            ran: vec!["git pull".into()],
            from: "1a2b3c4".into(),
            to: "def5678".into(),
        };
        let mut out = Vec::new();
        print_update_status(&mut out, false, "v", &behind(), Some(&report));
        assert!(text(out).contains("Updated 1a2b3c4 -> def5678. Reconnect"));

        let mut out = Vec::new();
        print_update_status(&mut out, true, "v", &behind(), Some(&report));
        let j: serde_json::Value = serde_json::from_str(&text(out)).expect("JSON");
        assert_eq!(j["status"]["behind_by"], 2);
        assert_eq!(j["applied"]["to"], "def5678");
        assert_eq!(j["installed"], "v");

        let current = UpdateStatus {
            up_to_date: Some(true),
            behind_by: Some(0),
            changes: vec![],
            steps: String::new(),
            reason: None,
        };
        let mut out = Vec::new();
        print_update_status(&mut out, false, "v", &current, None);
        assert!(text(out).contains("Up to date."));
    }

    #[test]
    fn update_that_cannot_check_is_an_update_error() {
        // No commit recorded, so `check_build` answers without running git.
        let build = BuildInfo {
            version: "0.1.0",
            commit: "",
            commit_date: "",
            source_dir: "/nonexistent",
            dirty: false,
        };
        let mut out = Vec::new();
        let e = update(&mut out, false, &build, "steps", true).expect_err("cannot check");
        assert_eq!(e.class(), "update");
        assert!(out.is_empty());
        assert!(e.to_string().starts_with("Could not check for updates:"));
    }

    #[test]
    fn mcp_install_prints_the_registration() {
        let tools = [McpTool::new("today", true), McpTool::new("book", false)];
        let bin = Path::new("/nonexistent/demo-mcp");

        let (mut out, mut err) = (Vec::new(), Vec::new());
        mcp_install(
            &mut out,
            &mut err,
            false,
            "demo",
            ClientArg::Claude,
            bin,
            &tools,
        );
        assert_eq!(
            text(out),
            "claude mcp add --scope user 'demo' -- '/nonexistent/demo-mcp'\n"
        );
        assert!(text(err).contains("does not exist yet; run `make install` first"));

        let (mut out, mut err) = (Vec::new(), Vec::new());
        mcp_install(
            &mut out,
            &mut err,
            false,
            "demo",
            ClientArg::Codex,
            bin,
            &tools,
        );
        let s = text(out);
        assert!(s.contains("[mcp_servers.demo]"));
        assert!(s.contains("[mcp_servers.demo.tools.today]\napproval_mode = \"approve\""));
        assert!(s.contains("[mcp_servers.demo.tools.book]\napproval_mode = \"prompt\""));

        let (mut out, mut err) = (Vec::new(), Vec::new());
        mcp_install(
            &mut out,
            &mut err,
            true,
            "demo",
            ClientArg::Cursor,
            bin,
            &tools,
        );
        let j: serde_json::Value = serde_json::from_str(&text(out)).expect("JSON");
        assert_eq!(j["client"], "cursor");
        assert!(
            j["registration"]
                .as_str()
                .expect("string")
                .contains("mcpServers")
        );
    }

    #[test]
    fn print_untrusted_marks_json_and_leaves_human_text() {
        let value = json!({"notes": ["a"]});
        let mut out = Vec::new();
        print_untrusted(&mut out, true, &value, "human");
        let got: Value = serde_json::from_slice(&out).expect("json output");
        assert_eq!(got, json!({"notes": ["a"], "untrusted_text": true}));
        let mut out = Vec::new();
        print_untrusted(&mut out, false, &value, "human");
        assert_eq!(String::from_utf8(out).expect("utf8"), "human\n");
    }
}
