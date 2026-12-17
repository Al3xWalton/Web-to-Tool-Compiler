//! Signing in: opens Chrome in a visible window with the tool's own profile,
//! waits while the user signs in themselves, copies out only what the tool
//! named, and clears those values from the profile.
//!
//! The user types their own password and does their own MFA. This module
//! never sees them: it only polls the page (URL, a CSS selector, cookie names,
//! storage keys) to learn that sign-in finished. A tool describes that with
//! [`SignedIn`] (what proves it) and [`Capture`] (what to keep), puts both in
//! a [`SignIn`], and calls [`run`]. The result is a [`Captured`]; the tool
//! turns it into its own session and saves it with
//! [`SessionStore`](crate::session::SessionStore). Nothing here touches the
//! key store.
//!
//! # Where the secrets go
//!
//! - Chrome is started the usual way for a sign-in: chromiumoxide's
//!   default flags without `--use-mock-keychain` and `--password-store=basic`
//!   (those make Chrome encrypt the profile's cookies with a well-known
//!   password). Chrome therefore uses the real key store, like the user's
//!   own Chrome.
//! - After capture, the named cookies and storage keys are deleted through
//!   the DevTools protocol, and Chrome is closed. Cookies are encrypted at
//!   rest by Chrome's real key. `localStorage` is a LevelDB, where a removed
//!   value could in principle linger until Chrome compacts it (the real-Chrome
//!   test found none), and Chrome's HTTP cache keeps page bodies. So treat
//!   the profile folder as sensitive (see [`default_profile_dir`], which
//!   makes it owner-only).
//! - Errors, progress lines and `Debug` output never contain a captured
//!   value.
//!
//! # How chromiumoxide talks to Chrome
//!
//! Over a DevTools WebSocket on a TCP port on the loopback interface, not a
//! pipe. chromiumoxide 0.9.1 starts Chrome with `--remote-debugging-port=0`
//! (`src/browser/config.rs` lines 379-381; the default port is 0 at line
//! 143), so Chrome picks a free port. It reads the line
//! `DevTools listening on ws://127.0.0.1:<port>/devtools/browser/<id>` from
//! Chrome's stderr (`src/browser/mod.rs` `ws_url_from_output`, lines
//! 534-573) and connects with `async_tungstenite` (`src/conn.rs` lines
//! 36-45). It has no pipe mode (`--remote-debugging-pipe`).
//!
//! So while the window is open, **another local process could connect.** The
//! port is random but not secret (any local program can scan loopback ports).
//! The browser-level WebSocket path has a random id, but Chrome's HTTP
//! endpoints on the same port (`/json/list`) list each page's WebSocket URL
//! with no secret. Chrome only refuses browser pages (a non-local `Host`
//! header, or an `Origin` header without `--remote-allow-origins`); a local
//! program sends neither. Anything running as any user on the machine, not
//! just the signed-in user, could read cookies and storage during the
//! window. The window is open only while the user signs in, and the
//! captured values are deleted before it closes.
//!
//! # Limits
//!
//! Storage keys are read from the first tab (the one opened at the start
//! URL), and only while that tab is on the key's own origin: a key on
//! another origin (say an identity provider's `token`) never satisfies a
//! check and is never captured. A sign-in that finishes in a pop-up or
//! another tab is not seen.
//!
//! A [`StorageMatch`] reads the key *names* of one origin and area, keeps those
//! containing every given string (case-sensitive, at most 20 captured per
//! match) and, like named keys, is read and cleared only on its own origin.
//! Every matching key is cleared, not only the ones captured. `excluding`
//! adds strings a key must not contain.
//!
//! Cookie capture is by URL, not by name: **every** cookie Chrome would send
//! to a URL in [`Capture::cookie_urls`] is captured and then deleted,
//! whether or not a [`SignedIn`] check names it.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chromiumoxide::Page;
use chromiumoxide::browser::{Browser, BrowserConfig, BrowserConfigBuilder};
use chromiumoxide::cdp::browser_protocol::network::{DeleteCookiesParams, GetCookiesParams};
use futures::StreamExt;

use crate::error::{Error, Result};
use crate::session::Cookie;

/// How often to check whether sign-in has finished.
const POLL: Duration = Duration::from_millis(750);
/// After this many failed page reads in a row, the window is taken as closed.
const LOST_AFTER: u32 = 4;
/// How long a clean Chrome exit may take before the process is killed.
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(10);
/// The default time to wait for the user to sign in.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);

/// Chrome's flags for a real sign-in: chromiumoxide's defaults without
/// `--use-mock-keychain` and `--password-store=basic`, as in a normal sign-in.
/// The kit passes these with chromiumoxide's own defaults switched off.
const CHROME_FLAGS: [&str; 9] = [
    "no-first-run",
    "no-default-browser-check",
    "disable-sync",
    "disable-default-apps",
    "disable-breakpad",
    "disable-client-side-phishing-detection",
    "disable-component-extensions-with-background-pages",
    "metrics-recording-only",
    "enable-automation",
];

// ---------------------------------------------------------------- the hook

/// Which web storage area a key lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageArea {
    /// `localStorage`.
    Local,
    /// `sessionStorage`.
    Session,
}

impl StorageArea {
    /// The JavaScript global for this area.
    fn js(self) -> &'static str {
        match self {
            Self::Local => "localStorage",
            Self::Session => "sessionStorage",
        }
    }
}

/// One web storage key on one origin. Storage belongs to an origin, so a key
/// is only read or removed while the tab is on that origin.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageKey {
    /// The origin that owns the key: scheme and host, plus a port if it is
    /// not the default, e.g. `https://app.example.com`.
    pub origin: String,
    /// Which storage area.
    pub area: StorageArea,
    /// The key's name.
    pub key: String,
}

impl StorageKey {
    /// A `localStorage` key on `origin`.
    #[must_use]
    pub fn local(origin: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
            area: StorageArea::Local,
            key: key.into(),
        }
    }

    /// A `sessionStorage` key on `origin`.
    #[must_use]
    pub fn session(origin: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            origin: origin.into(),
            area: StorageArea::Session,
            key: key.into(),
        }
    }
}

/// Most entries one [`StorageMatch`] captures. A sign-in library may keep
/// several tokens, but never hundreds; more is a sign the match is too loose.
pub const MAX_MATCHES_PER_PATTERN: usize = 20;

/// Web storage keys on one origin and area whose names contain every one of
/// some strings. For apps whose sign-in library keeps tokens under keys that
/// hold ids, such as `<user-id>.<tenant>-<host>-accesstoken-<client>-<scopes>`,
/// which a tool cannot name in advance but can describe by its fixed parts
/// (`-accesstoken-`).
///
/// Matching is on the key's name only, is case-sensitive (as storage keys
/// are), and needs **every** string in `contains` to appear. `contains` must
/// not be empty, or the match would take everything.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageMatch {
    /// The origin that owns the keys, e.g. `https://app.example.com`.
    pub origin: String,
    /// Which storage area.
    pub area: StorageArea,
    /// Strings a key's name must all contain, e.g. `["-accesstoken-"]`.
    pub contains: Vec<String>,
    /// Strings a key's name must contain **none** of, e.g. `["-accesstoken-"]`
    /// to pick an account entry apart from token entries that share its
    /// prefix. Set with [`StorageMatch::excluding`]. No string may be empty.
    pub excludes: Vec<String>,
}

impl StorageMatch {
    /// A `localStorage` match on `origin`.
    #[must_use]
    pub fn local(origin: impl Into<String>, contains: &[&str]) -> Self {
        Self::new(origin, StorageArea::Local, contains)
    }

    /// A `sessionStorage` match on `origin`.
    #[must_use]
    pub fn session(origin: impl Into<String>, contains: &[&str]) -> Self {
        Self::new(origin, StorageArea::Session, contains)
    }

    fn new(origin: impl Into<String>, area: StorageArea, contains: &[&str]) -> Self {
        Self {
            origin: origin.into(),
            area,
            contains: contains.iter().map(|c| (*c).to_owned()).collect(),
            excludes: Vec::new(),
        }
    }

    /// Also refuses any key whose name contains one of `excludes`.
    #[must_use]
    pub fn excluding(mut self, excludes: &[&str]) -> Self {
        self.excludes = excludes.iter().map(|e| (*e).to_owned()).collect();
        self
    }

    /// True if `key` contains every string in `contains` and none of
    /// `excludes`. Always false for an empty `contains` (which validation
    /// refuses anyway).
    #[must_use]
    pub fn matches_key(&self, key: &str) -> bool {
        !self.contains.is_empty()
            && self.contains.iter().all(|c| key.contains(c.as_str()))
            && !self
                .excludes
                .iter()
                .any(|e| !e.is_empty() && key.contains(e.as_str()))
    }

    /// The match as words for a message, by its `contains` strings only.
    fn describe(&self) -> String {
        let parts: Vec<String> = self.contains.iter().map(|c| format!("\"{c}\"")).collect();
        let not: Vec<String> = self.excludes.iter().map(|c| format!("\"{c}\"")).collect();
        let without = if not.is_empty() {
            String::new()
        } else {
            format!(" but not {}", not.join(" or "))
        };
        format!(
            "{} keys containing {}{} on {}",
            self.area.js(),
            parts.join(" and "),
            without,
            self.origin
        )
    }
}

/// One thing that must be true before the user counts as signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// The page is on `host` over https (http is accepted only for
    /// `127.0.0.1` and `localhost`, for tests), its path does not start with
    /// any of `sign_in_paths` (compared ignoring case), and an element
    /// matching `selector` exists.
    PageReached {
        /// The app's host, e.g. `app.example.com` (no port, no scheme).
        host: String,
        /// Path prefixes that are sign-in hand-offs, e.g. `/login`; `/Login`
        /// counts too.
        sign_in_paths: Vec<String>,
        /// A CSS selector only a signed-in page has.
        selector: String,
    },
    /// Every named cookie exists among the cookies Chrome would send to `url`.
    CookiesPresent {
        /// The URL the cookies are read for.
        url: String,
        /// The cookie names.
        names: Vec<String>,
    },
    /// The storage key is set, read only while the tab is on the key's origin.
    StorageKey(StorageKey),
    /// At least one key on the origin and area matches, and has a non-empty
    /// value. Read only while the tab is on the origin.
    StorageMatch(StorageMatch),
}

/// What proves the user is signed in: a list of [`Check`]s that must **all**
/// pass. This is the one hook a tool writes for sign-in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignedIn {
    checks: Vec<Check>,
}

impl SignedIn {
    /// No checks yet. [`run`] refuses a `SignedIn` with none.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a check.
    #[must_use]
    pub fn check(mut self, check: Check) -> Self {
        self.checks.push(check);
        self
    }

    /// Adds [`Check::PageReached`].
    #[must_use]
    pub fn page_past_sign_in(
        self,
        host: impl Into<String>,
        sign_in_paths: &[&str],
        selector: impl Into<String>,
    ) -> Self {
        self.check(Check::PageReached {
            host: host.into(),
            sign_in_paths: sign_in_paths.iter().map(|p| (*p).to_owned()).collect(),
            selector: selector.into(),
        })
    }

    /// Adds [`Check::CookiesPresent`].
    #[must_use]
    pub fn cookies_present(self, url: impl Into<String>, names: &[&str]) -> Self {
        self.check(Check::CookiesPresent {
            url: url.into(),
            names: names.iter().map(|n| (*n).to_owned()).collect(),
        })
    }

    /// Adds [`Check::StorageKey`].
    #[must_use]
    pub fn storage_key(self, key: StorageKey) -> Self {
        self.check(Check::StorageKey(key))
    }

    /// Adds [`Check::StorageMatch`].
    #[must_use]
    pub fn storage_match(self, m: StorageMatch) -> Self {
        self.check(Check::StorageMatch(m))
    }

    /// The checks, in the order they were added.
    #[must_use]
    pub fn checks(&self) -> &[Check] {
        &self.checks
    }
}

/// What to keep once the checks pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capture {
    /// **Every** cookie Chrome would send to each of these URLs is captured,
    /// and afterwards deleted from the profile, whether or not a check names
    /// it. Choose URLs that cover only the tool's own cookies.
    pub cookie_urls: Vec<String>,
    /// These storage keys are captured (each read on its own origin). A key
    /// that is not set there is an error.
    pub storage: Vec<StorageKey>,
    /// Every entry whose key matches (each read on its own origin) is
    /// captured, at most [`MAX_MATCHES_PER_PATTERN`] per match, and every
    /// matching entry is cleared afterwards. A match that finds nothing is an
    /// error. Build a `Capture` with `..Capture::default()` so new fields do
    /// not break it.
    pub storage_matches: Vec<StorageMatch>,
}

/// A sign-in to run: the tool, where to start, what proves success and what
/// to capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignIn {
    /// The tool's name; it names the default profile folder.
    pub tool: String,
    /// The page to open first (http or https).
    pub start_url: String,
    /// What proves the user is signed in.
    pub signed_in: SignedIn,
    /// What to capture, then clear from the profile.
    pub capture: Capture,
}

impl SignIn {
    /// Bundles the parts of a sign-in.
    #[must_use]
    pub fn new(
        tool: impl Into<String>,
        start_url: impl Into<String>,
        signed_in: SignedIn,
        capture: Capture,
    ) -> Self {
        Self {
            tool: tool.into(),
            start_url: start_url.into(),
            signed_in,
            capture,
        }
    }

    /// Refuses a sign-in that could never work or would pass at once.
    fn validate(&self) -> Result<()> {
        valid_tool_name(&self.tool)?;
        if split_url(&self.start_url).is_none() {
            return Err(Error::Input(
                "The sign-in start URL must begin with http:// or https://".into(),
            ));
        }
        if self.signed_in.checks.is_empty() {
            return Err(Error::Input(
                "The sign-in has no check for being signed in, so it would pass at once".into(),
            ));
        }
        let keys = self
            .capture
            .storage
            .iter()
            .chain(self.signed_in.checks.iter().filter_map(|c| match c {
                Check::StorageKey(k) => Some(k),
                _ => None,
            }));
        for key in keys {
            if origin_of(&key.origin).is_none() {
                return Err(Error::Input(
                    "A storage key's origin must look like https://app.example.com".into(),
                ));
            }
        }
        let matches =
            self.capture
                .storage_matches
                .iter()
                .chain(self.signed_in.checks.iter().filter_map(|c| match c {
                    Check::StorageMatch(m) => Some(m),
                    _ => None,
                }));
        for m in matches {
            if origin_of(&m.origin).is_none() {
                return Err(Error::Input(
                    "A storage match's origin must look like https://app.example.com".into(),
                ));
            }
            if m.contains.is_empty() || m.contains.iter().any(String::is_empty) {
                return Err(Error::Input(
                    "A storage match needs at least one non-empty string in `contains`, \
                     or it would take every key"
                        .into(),
                ));
            }
            if m.excludes.iter().any(String::is_empty) {
                return Err(Error::Input(
                    "A storage match's `excludes` must not hold an empty string, \
                     or it would refuse every key"
                        .into(),
                ));
            }
        }
        if self.capture.cookie_urls.is_empty()
            && self.capture.storage.is_empty()
            && self.capture.storage_matches.is_empty()
        {
            return Err(Error::Input(
                "The sign-in captures nothing: name cookie URLs, storage keys or storage matches"
                    .into(),
            ));
        }
        Ok(())
    }
}

// ----------------------------------------------------------------- options

/// How a sign-in runs: how long to wait and which profile folder to use.
#[derive(Debug, Clone)]
pub struct Options {
    timeout: Duration,
    profile_dir: Option<PathBuf>,
    /// Test-only: headless Chrome with chromiumoxide's default flags,
    /// including its mock keychain, so a test never touches the real one.
    headless_mock_keychain: bool,
    /// Test-only: clean up after a failure from a fresh blank tab, as if the
    /// first tab were gone.
    blank_tab_cleanup: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            profile_dir: None,
            headless_mock_keychain: false,
            blank_tab_cleanup: false,
        }
    }
}

impl Options {
    /// Five minutes, and the tool's default profile folder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How long to wait for the user to finish signing in.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Uses this folder as the Chrome profile instead of
    /// [`default_profile_dir`]. It is created owner-only if missing, and
    /// refused if other users can open it.
    #[must_use]
    pub fn profile_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.profile_dir = Some(dir.into());
        self
    }

    /// Test-only: run Chrome headless with its mock keychain.
    #[cfg(test)]
    pub(crate) fn headless_mock_keychain(mut self) -> Self {
        self.headless_mock_keychain = true;
        self
    }

    /// Test-only: after a failure, clear from a fresh blank tab.
    #[cfg(test)]
    pub(crate) fn blank_tab_cleanup(mut self) -> Self {
        self.blank_tab_cleanup = true;
        self
    }
}

// ----------------------------------------------------------------- profile

/// The operating systems with a default profile location.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Os {
    Mac,
    Linux,
    Other,
}

impl Os {
    fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// A tool name is one plain folder name: letters, digits, `-`, `_`, `.`,
/// and not starting with a dot.
fn valid_tool_name(tool: &str) -> Result<()> {
    let ok = !tool.is_empty()
        && !tool.starts_with('.')
        && tool
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(Error::Input(
            "The tool name must be letters, digits, '-', '_' or '.', and not start with '.'".into(),
        ))
    }
}

/// The default Chrome profile folder for `tool`, from explicit inputs so
/// tests never touch the environment.
///
/// macOS: `<home>/Library/Application Support/<tool>/chrome-profile`.
/// Linux: `<xdg_data_home>/<tool>/chrome-profile` when it is an absolute
/// path, else `<home>/.local/share/<tool>/chrome-profile`.
fn profile_dir_from(
    tool: &str,
    os: Os,
    home: Option<&Path>,
    xdg_data_home: Option<&Path>,
) -> Result<PathBuf> {
    valid_tool_name(tool)?;
    let home = home.filter(|h| h.is_absolute());
    let base = match os {
        Os::Mac => home
            .ok_or_else(no_home)?
            .join("Library")
            .join("Application Support"),
        Os::Linux => match xdg_data_home.filter(|x| x.is_absolute()) {
            Some(xdg) => xdg.to_path_buf(),
            None => home.ok_or_else(no_home)?.join(".local").join("share"),
        },
        Os::Other => {
            return Err(Error::Input(
                "There is no default Chrome profile folder on this platform; pass one with \
                 Options::profile_dir"
                    .into(),
            ));
        }
    };
    Ok(base.join(tool).join("chrome-profile"))
}

fn no_home() -> Error {
    Error::Input(
        "The home folder is not set, so there is no default Chrome profile folder; pass one \
         with Options::profile_dir"
            .into(),
    )
}

/// The default Chrome profile folder for `tool`, from `HOME` and
/// `XDG_DATA_HOME`. It is only a path; [`run`] creates it.
///
/// # Errors
/// [`Error::Input`] for a tool name that is not a plain folder name,
/// and for a platform with no default or an unset `HOME` (pass a folder
/// with [`Options::profile_dir`] instead).
pub fn default_profile_dir(tool: &str) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    profile_dir_from(tool, Os::current(), home.as_deref(), xdg.as_deref())
}

/// Creates the profile folder owner-only (mode 0700) if it is missing, and
/// refuses one that is a symlink, is not a folder, or that group or others
/// can open.
fn prepare_profile_dir(dir: &Path, tool: &str) -> Result<()> {
    let io = |source| Error::Io {
        path: dir.to_path_buf(),
        source,
    };
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(Error::SignIn {
                    reason: format!(
                        "The Chrome profile path {} is a symlink or not a folder, so it is not safe to use",
                        dir.display()
                    ),
                    next: format!(
                        "Remove or rename {}, then run `{tool} auth login` again.",
                        dir.display()
                    ),
                });
            }
            check_owner_only(&meta, dir, tool)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            create_private_dir(dir).map_err(io)?;
            let meta = std::fs::symlink_metadata(dir).map_err(io)?;
            check_owner_only(&meta, dir, tool)
        }
        Err(e) => Err(io(e)),
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(unix)]
fn check_owner_only(meta: &std::fs::Metadata, dir: &Path, tool: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 == 0 {
        Ok(())
    } else {
        Err(Error::SignIn {
            reason: format!(
                "The Chrome profile folder {} can be opened by other users (mode {mode:o})",
                dir.display()
            ),
            next: format!(
                "Run `chmod 700 {}`, then run `{tool} auth login` again.",
                dir.display()
            ),
        })
    }
}

#[cfg(not(unix))]
fn check_owner_only(_meta: &std::fs::Metadata, _dir: &Path, _tool: &str) -> Result<()> {
    Ok(())
}

// ------------------------------------------------------------ pure checks

/// What the polling saw on one pass, in plain data, so the checks can be
/// tested without a browser.
#[derive(Debug, Default)]
struct Snapshot {
    /// The first tab's URL.
    url: Option<String>,
    /// Selectors that matched an element.
    selectors: HashSet<String>,
    /// For each URL asked about, the names of the cookies Chrome would send.
    cookies: HashMap<String, HashSet<String>>,
    /// Storage keys that are set.
    storage: HashSet<StorageKey>,
    /// Storage matches that have at least one entry with a non-empty value.
    matched: HashSet<StorageMatch>,
}

/// A parsed `http(s)` URL: lowercased scheme and host, the explicit port if
/// any, and the path.
struct ParsedUrl<'a> {
    scheme: String,
    host: String,
    port: Option<&'a str>,
    path: &'a str,
}

/// Splits `http(s)://authority/path?query#fragment`. `None` for any other
/// scheme or an empty host.
fn split_url(url: &str) -> Option<ParsedUrl<'_>> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    // Anything before the last '@' is user info, not the host.
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if hostport.starts_with('[') {
        hostport.split_inclusive(']').next().unwrap_or(hostport)
    } else {
        hostport.split(':').next().unwrap_or(hostport)
    };
    if host.is_empty() {
        return None;
    }
    let port = hostport[host.len()..]
        .strip_prefix(':')
        .filter(|p| !p.is_empty());
    let path = if tail.starts_with('/') {
        tail.split(['?', '#']).next().unwrap_or("/")
    } else {
        "/"
    };
    Some(ParsedUrl {
        scheme,
        host: host.to_ascii_lowercase(),
        port,
        path,
    })
}

/// The origin of an http(s) URL as `scheme://host[:port]`, lowercased, with
/// a default port (80 for http, 443 for https) left out. `None` for any
/// other URL.
fn origin_of(url: &str) -> Option<String> {
    let u = split_url(url)?;
    let default = if u.scheme == "https" { "443" } else { "80" };
    Some(match u.port.filter(|p| *p != default) {
        Some(port) => format!("{}://{}:{port}", u.scheme, u.host),
        None => format!("{}://{}", u.scheme, u.host),
    })
}

/// True if `url` is on `origin`: same scheme, host and port.
fn url_on_origin(url: &str, origin: &str) -> bool {
    match (origin_of(url), origin_of(origin)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// True if `url` is a page on `host` that is not a sign-in hand-off. It must
/// be https, except on `127.0.0.1` and `localhost`. Sign-in paths match as
/// prefixes, ignoring case.
fn url_past_sign_in(url: &str, host: &str, sign_in_paths: &[String]) -> bool {
    split_url(url).is_some_and(|u| {
        let secure = u.scheme == "https" || matches!(u.host.as_str(), "127.0.0.1" | "localhost");
        let path = u.path.to_ascii_lowercase();
        secure
            && u.host == host.to_ascii_lowercase()
            && !sign_in_paths
                .iter()
                .any(|p| path.starts_with(&p.to_ascii_lowercase()))
    })
}

/// `Ok` when every check passes against `snap`; otherwise `Err` with a plain
/// description of the first check that does not. The text names checks, never
/// values.
fn evaluate(checks: &[Check], snap: &Snapshot) -> std::result::Result<(), String> {
    for check in checks {
        match check {
            Check::PageReached {
                host,
                sign_in_paths,
                selector,
            } => {
                let past = snap
                    .url
                    .as_deref()
                    .is_some_and(|u| url_past_sign_in(u, host, sign_in_paths));
                if !past {
                    return Err(format!("the page is not yet past sign-in on {host}"));
                }
                if !snap.selectors.contains(selector) {
                    return Err(format!("the page has no element matching {selector}"));
                }
            }
            Check::CookiesPresent { url, names } => {
                let have = snap.cookies.get(url);
                if let Some(name) = names
                    .iter()
                    .find(|n| !have.is_some_and(|set| set.contains(*n)))
                {
                    return Err(format!("the cookie {name} is not set"));
                }
            }
            Check::StorageKey(key) => {
                if !snap.storage.contains(key) {
                    return Err(format!(
                        "the {} key {} is not set on {}",
                        key.area.js(),
                        key.key,
                        key.origin
                    ));
                }
            }
            Check::StorageMatch(m) => {
                if !snap.matched.contains(m) {
                    return Err(format!("no key is set among the {}", m.describe()));
                }
            }
        }
    }
    Ok(())
}

/// CDP reports a session cookie as `session: true` with `expires: -1`.
/// Anything not a real future-looking Unix time becomes `None`.
fn expires_from_cdp(session: bool, expires: f64) -> Option<f64> {
    (!session && expires.is_finite() && expires > 0.0).then_some(expires)
}

// ---------------------------------------------------------------- captured

/// A captured storage value. `Debug` hides the value.
#[derive(Clone, PartialEq, Eq)]
pub struct StorageValue {
    /// Where the key was.
    pub key: StorageKey,
    /// The value. Secret.
    pub value: String,
}

impl fmt::Debug for StorageValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StorageValue")
            .field("key", &self.key)
            .field("value", &"<redacted>")
            .finish()
    }
}

/// What a sign-in captured. The tool turns it into its own session.
/// `Debug` never prints a value.
#[derive(Clone, PartialEq, Default)]
pub struct Captured {
    /// The captured cookies, with session expiry as `None`.
    pub cookies: Vec<Cookie>,
    /// The captured storage values.
    pub storage: Vec<StorageValue>,
    /// True if every captured cookie and key was confirmed gone from the
    /// profile afterwards. False means a copy may remain on disk; tell the
    /// user.
    pub profile_cleared: bool,
}

impl Captured {
    /// The captured value of a storage key, if there is one.
    #[must_use]
    pub fn storage_value(&self, key: &StorageKey) -> Option<&str> {
        self.storage
            .iter()
            .find(|s| &s.key == key)
            .map(|s| s.value.as_str())
    }
}

impl fmt::Debug for Captured {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Captured")
            .field("cookies", &self.cookies)
            .field("storage", &self.storage)
            .field("profile_cleared", &self.profile_cleared)
            .finish()
    }
}

// ------------------------------------------------------------------ the flow

/// Why a run stopped before it captured anything.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stop {
    /// The window was closed.
    Closed,
    /// The wait ran out; holds what was still missing.
    TimedOut(String),
    /// A key the tool wanted was not set on its origin.
    KeyMissing(String),
    /// More entries matched than the kit captures; holds the match's words and
    /// the count, never a value.
    TooMany(String),
    /// Chrome could not be read or driven.
    Unreadable(String),
}

/// "5 minutes", "1 minute" or "30 seconds".
fn wait_text(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 60 {
        let m = secs.div_ceil(60);
        format!("{m} minute{}", if m == 1 { "" } else { "s" })
    } else {
        format!("{secs} second{}", if secs == 1 { "" } else { "s" })
    }
}

/// The error for a stopped run. `cleanup` is `Some((cleared, profile))` once
/// the kit has tried to clear the tool's cookies and keys from the profile:
/// the reason then says whether that worked. No text here holds a value.
fn stop_error(stop: &Stop, tool: &str, timeout: Duration, cleanup: Option<(bool, &Path)>) -> Error {
    let (base, next) = match stop {
        Stop::Closed => (
            "The Chrome window was closed before sign-in finished".to_owned(),
            format!(
                "Run `{tool} auth login` again and keep the window open until it says you \
                 are signed in."
            ),
        ),
        Stop::TimedOut(missing) => (
            format!(
                "Sign-in did not finish within {}: {missing}",
                wait_text(timeout)
            ),
            format!(
                "Run `{tool} auth login` again and finish signing in within {}.",
                wait_text(timeout)
            ),
        ),
        Stop::KeyMissing(what) => (
            format!("{what} after sign-in"),
            format!(
                "The app may have changed what it stores. Tell the user instead of \
                 guessing; `{tool} update` may have a fix."
            ),
        ),
        Stop::TooMany(what) => (
            format!("{what}, more than the {MAX_MATCHES_PER_PATTERN} the kit captures"),
            format!(
                "Capturing only some of them could drop the token the tool needs, so \
                 nothing was kept. Tell the user instead of guessing: the tool's match \
                 needs a narrower `contains` string; `{tool} update` may have a fix."
            ),
        ),
        Stop::Unreadable(why) => (
            format!("Chrome could not be read during sign-in: {why}"),
            format!(
                "Run `{tool} auth login` again. If it keeps failing, tell the user instead \
                 of guessing."
            ),
        ),
    };
    let tail = match cleanup {
        None => String::new(),
        Some((true, _)) => {
            " The cookies and storage keys the tool named were cleared from the Chrome profile."
                .to_owned()
        }
        Some((false, dir)) => format!(
            " They could not all be confirmed cleared from the Chrome profile at {}; treat \
             that folder as sensitive.",
            dir.display()
        ),
    };
    let reason = if tail.is_empty() {
        base
    } else {
        format!("{base}.{tail}")
    };
    Error::SignIn { reason, next }
}

/// Opens Chrome, waits for the user to sign in, captures what `spec` names,
/// clears it from the profile and closes Chrome.
///
/// `progress` is called with short status lines for the user; none holds a
/// captured value.
///
/// The whole wait, including every Chrome call in it, is bounded by one
/// timeout. When a run fails after Chrome started, the kit still clears the
/// cookies for [`Capture::cookie_urls`] and the named storage keys (through a
/// fresh blank tab if the first tab is gone), and the error's reason says
/// whether that worked.
///
/// # Errors
/// [`Error::Input`] for a `spec` that could not work. [`Error::Browser`]
/// when Chrome cannot be found, started or opened. [`Error::SignIn`] on a
/// timeout, when the user closes the window, when a named storage key is not
/// set on its origin, and for an unsafe profile folder; its `next` is the
/// step to take. [`Error::Io`] when the profile folder cannot be created.
pub async fn run(spec: &SignIn, options: &Options, progress: impl Fn(&str)) -> Result<Captured> {
    spec.validate()?;
    let dir = match &options.profile_dir {
        Some(dir) => dir.clone(),
        None => default_profile_dir(&spec.tool)?,
    };
    prepare_profile_dir(&dir, &spec.tool)?;
    let config = launch_config(&dir, options)?;
    let (mut browser, mut handler) = Browser::launch(config)
        .await
        .map_err(|e| Error::Browser(format!("could not start Chrome: {e}")))?;
    let events = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let result = match browser.new_page(spec.start_url.as_str()).await {
        Ok(page) => {
            progress("Sign in in the Chrome window that opened.");
            let missing = RefCell::new(String::from("no page was read"));
            let waited = tokio::time::timeout(
                options.timeout,
                wait_and_capture(&page, spec, &events, &progress, &missing),
            )
            .await;
            let outcome = waited.unwrap_or_else(|_| Err(Stop::TimedOut(missing.into_inner())));
            match outcome {
                Ok(mut captured) => {
                    captured.profile_cleared = forget(&page, &spec.capture).await;
                    Ok(captured)
                }
                Err(stop) => {
                    // Whatever stopped the run, clear what the tool named.
                    let first_tab_usable = !options.blank_tab_cleanup
                        && !events.is_finished()
                        && current_url(&page).await.is_some();
                    let cleared = if first_tab_usable {
                        forget(&page, &spec.capture).await
                    } else {
                        forget_in_blank_tab(&browser, &spec.capture).await
                    };
                    Err(stop_error(
                        &stop,
                        &spec.tool,
                        options.timeout,
                        Some((cleared, &dir)),
                    ))
                }
            }
        }
        Err(e) => Err(Error::Browser(format!(
            "could not open the sign-in page: {e}"
        ))),
    };

    let _ = browser.close().await;
    if tokio::time::timeout(EXIT_GRACE, browser.wait())
        .await
        .is_err()
    {
        let _ = browser.kill().await;
    }
    events.abort();

    if let Ok(captured) = &result {
        if captured.profile_cleared {
            progress("Signed in.");
        } else {
            progress("Signed in, but a copy of the sign-in may remain in the Chrome profile.");
        }
    }
    result
}

/// The Chrome launch settings, before Chrome is looked for: visible and
/// hardened for a real sign-in, or (test only) headless with chromiumoxide's
/// defaults.
fn launch_builder(dir: &Path, options: &Options) -> BrowserConfigBuilder {
    chrome_builder(dir, !options.headless_mock_keychain)
}

/// The launch settings both sign-in and the indexer use. `hardened` is a
/// visible window with [`CHROME_FLAGS`] (the real key store); otherwise
/// headless with chromiumoxide's defaults, including its mock keychain, which
/// is only for tests.
pub(crate) fn chrome_builder(dir: &Path, hardened: bool) -> BrowserConfigBuilder {
    let mut builder = BrowserConfig::builder()
        .user_data_dir(dir)
        .window_size(1000, 800);
    if hardened {
        builder = builder.with_head().disable_default_args();
        for flag in CHROME_FLAGS {
            builder = builder.arg(flag);
        }
    }
    builder
}

/// [`launch_builder`] with Chrome found.
fn launch_config(dir: &Path, options: &Options) -> Result<BrowserConfig> {
    launch_builder(dir, options).build().map_err(|e| {
        Error::Browser(format!(
            "could not find or configure Google Chrome ({e}); install Chrome and try again"
        ))
    })
}

/// Polls until the checks pass, then captures. Stops if the window closes.
/// The caller bounds the time; `missing` always holds the latest reason the
/// checks did not pass, for the timeout message.
async fn wait_and_capture(
    page: &Page,
    spec: &SignIn,
    events: &tokio::task::JoinHandle<()>,
    progress: &impl Fn(&str),
    missing: &RefCell<String>,
) -> std::result::Result<Captured, Stop> {
    let mut failures = 0;
    loop {
        if events.is_finished() {
            return Err(Stop::Closed);
        }
        match take_snapshot(page, &spec.signed_in.checks).await {
            None => {
                failures += 1;
                if failures >= LOST_AFTER {
                    return Err(Stop::Closed);
                }
            }
            Some(snap) => {
                failures = 0;
                match evaluate(&spec.signed_in.checks, &snap) {
                    Ok(()) => {
                        progress("Signed in; copying what the tool needs.");
                        return capture(page, &spec.capture).await;
                    }
                    Err(why) => *missing.borrow_mut() = why,
                }
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The tab's current URL, if it can be read.
async fn current_url(page: &Page) -> Option<String> {
    page.url().await.ok().flatten()
}

/// Reads the page state the checks need. `None` when the page cannot be
/// read at all (the window is probably gone).
async fn take_snapshot(page: &Page, checks: &[Check]) -> Option<Snapshot> {
    let url = page.url().await.ok()?;
    let mut snap = Snapshot {
        url: url.clone(),
        ..Snapshot::default()
    };
    for check in checks {
        match check {
            Check::PageReached {
                host,
                sign_in_paths,
                selector,
            } => {
                let past = url
                    .as_deref()
                    .is_some_and(|u| url_past_sign_in(u, host, sign_in_paths));
                if past && page.find_element(selector.as_str()).await.is_ok() {
                    snap.selectors.insert(selector.clone());
                }
            }
            Check::CookiesPresent { url, .. } => {
                if let Ok(cookies) = cookies_for(page, std::slice::from_ref(url)).await {
                    snap.cookies
                        .insert(url.clone(), cookies.into_iter().map(|c| c.name).collect());
                }
            }
            Check::StorageKey(key) => {
                if storage_get(page, key, url.as_deref()).await.is_some() {
                    snap.storage.insert(key.clone());
                }
            }
            Check::StorageMatch(m) => {
                if !matching_entries(page, m, url.as_deref(), 1)
                    .await
                    .is_empty()
                {
                    snap.matched.insert(m.clone());
                }
            }
        }
    }
    Some(snap)
}

/// The cookies Chrome would send to any of `urls`. This is a browser-wide
/// read (`Network.getCookies` with `urls`), so any tab can ask.
async fn cookies_for(
    page: &Page,
    urls: &[String],
) -> std::result::Result<Vec<chromiumoxide::cdp::browser_protocol::network::Cookie>, String> {
    let params = GetCookiesParams::builder()
        .urls(urls.iter().cloned())
        .build();
    page.execute(params)
        .await
        .map(|r| r.result.cookies)
        .map_err(|e| e.to_string())
}

/// A storage value, or `None` if the key is not set, storage cannot be read,
/// or the tab (at `url`) is not on the key's origin.
async fn storage_get(page: &Page, key: &StorageKey, url: Option<&str>) -> Option<String> {
    if !url.is_some_and(|u| url_on_origin(u, &key.origin)) {
        return None;
    }
    let name = serde_json::to_string(&key.key).ok()?;
    let js = format!(
        "(function(){{try{{return window.{}.getItem({name});}}catch(e){{return null;}}}})()",
        key.area.js()
    );
    page.evaluate(js).await.ok()?.into_value::<String>().ok()
}

/// Removes a storage key from the page, which must be on the key's origin.
/// True if the call ran.
async fn storage_remove(page: &Page, key: &StorageKey, url: Option<&str>) -> bool {
    if !url.is_some_and(|u| url_on_origin(u, &key.origin)) {
        return false;
    }
    let Ok(name) = serde_json::to_string(&key.key) else {
        return false;
    };
    let js = format!(
        "(function(){{try{{window.{}.removeItem({name});return true;}}catch(e){{return false;}}}})()",
        key.area.js()
    );
    match page.evaluate(js).await {
        Ok(r) => r.into_value::<bool>().unwrap_or(false),
        Err(_) => false,
    }
}

/// Every key in the match's storage area, or none if the tab (at `url`) is not
/// on the match's origin or storage cannot be read. Names only, no values.
async fn storage_keys(page: &Page, m: &StorageMatch, url: Option<&str>) -> Option<Vec<String>> {
    if !url.is_some_and(|u| url_on_origin(u, &m.origin)) {
        return None;
    }
    let js = format!(
        "(function(){{try{{var s=window.{};var o=[];for(var i=0;i<s.length;i++){{o.push(s.key(i));}}\
         return JSON.stringify(o);}}catch(e){{return null;}}}})()",
        m.area.js()
    );
    let text = page.evaluate(js).await.ok()?.into_value::<String>().ok()?;
    serde_json::from_str(&text).ok()
}

/// The keys of `m` that match, sorted so the order is stable.
async fn matching_keys(page: &Page, m: &StorageMatch, url: Option<&str>) -> Vec<String> {
    let mut keys: Vec<String> = storage_keys(page, m, url)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|k| m.matches_key(k))
        .collect();
    keys.sort();
    keys
}

/// Up to `limit` matching entries with a non-empty value.
async fn matching_entries(
    page: &Page,
    m: &StorageMatch,
    url: Option<&str>,
    limit: usize,
) -> Vec<StorageValue> {
    let mut found = Vec::new();
    for key in matching_keys(page, m, url).await {
        if found.len() >= limit {
            break;
        }
        let k = StorageKey {
            origin: m.origin.clone(),
            area: m.area,
            key,
        };
        if let Some(value) = storage_get(page, &k, url).await.filter(|v| !v.is_empty()) {
            found.push(StorageValue { key: k, value });
        }
    }
    found
}

/// Copies out the cookies and storage values the tool named.
async fn capture(page: &Page, what: &Capture) -> std::result::Result<Captured, Stop> {
    let mut captured = Captured::default();
    if !what.cookie_urls.is_empty() {
        let cookies = cookies_for(page, &what.cookie_urls)
            .await
            .map_err(|e| Stop::Unreadable(format!("the cookies could not be read ({e})")))?;
        let mut seen = HashSet::new();
        for c in cookies {
            if seen.insert((c.name.clone(), c.domain.clone(), c.path.clone())) {
                captured.cookies.push(Cookie {
                    expires: expires_from_cdp(c.session, c.expires),
                    name: c.name,
                    value: c.value,
                    domain: c.domain,
                    path: c.path,
                    secure: c.secure,
                });
            }
        }
    }
    let url = current_url(page).await;
    for key in &what.storage {
        let value = storage_get(page, key, url.as_deref())
            .await
            .ok_or_else(|| {
                Stop::KeyMissing(format!(
                    "The {} key {} was not set on {}",
                    key.area.js(),
                    key.key,
                    key.origin
                ))
            })?;
        captured.storage.push(StorageValue {
            key: key.clone(),
            value,
        });
    }
    for m in &what.storage_matches {
        let count = matching_keys(page, m, url.as_deref()).await.len();
        if count > MAX_MATCHES_PER_PATTERN {
            return Err(Stop::TooMany(format!(
                "{count} entries matched the {}",
                m.describe()
            )));
        }
        let found = matching_entries(page, m, url.as_deref(), MAX_MATCHES_PER_PATTERN).await;
        if found.is_empty() {
            return Err(Stop::KeyMissing(format!(
                "No key was set among the {}",
                m.describe()
            )));
        }
        captured.storage.extend(found);
    }
    Ok(captured)
}

/// Deletes every cookie Chrome would send to the capture's URLs and the
/// named storage keys, then checks they are gone. True only if everything is
/// confirmed gone. A storage key counts as not cleared unless the tab is on
/// the key's origin.
async fn forget(page: &Page, what: &Capture) -> bool {
    let mut all_gone = true;
    if !what.cookie_urls.is_empty() {
        if let Ok(cookies) = cookies_for(page, &what.cookie_urls).await {
            for c in cookies {
                let mut params = DeleteCookiesParams::new(c.name);
                params.domain = Some(c.domain);
                params.path = Some(c.path);
                if page.execute(params).await.is_err() {
                    all_gone = false;
                }
            }
        }
        match cookies_for(page, &what.cookie_urls).await {
            Ok(left) => all_gone &= left.is_empty(),
            Err(_) => all_gone = false,
        }
    }
    let url = current_url(page).await;
    for key in &what.storage {
        if !url
            .as_deref()
            .is_some_and(|u| url_on_origin(u, &key.origin))
        {
            all_gone = false;
        } else if storage_get(page, key, url.as_deref()).await.is_some() {
            let removed = storage_remove(page, key, url.as_deref()).await;
            all_gone &= removed && storage_get(page, key, url.as_deref()).await.is_none();
        }
    }
    for m in &what.storage_matches {
        if !url.as_deref().is_some_and(|u| url_on_origin(u, &m.origin)) {
            all_gone = false;
            continue;
        }
        // Every matching key goes, not only the ones that were captured.
        for key in matching_keys(page, m, url.as_deref()).await {
            let k = StorageKey {
                origin: m.origin.clone(),
                area: m.area,
                key,
            };
            all_gone &= storage_remove(page, &k, url.as_deref()).await;
        }
        all_gone &= matching_keys(page, m, url.as_deref()).await.is_empty();
    }
    all_gone
}

/// [`forget`] from a fresh `about:blank` tab, for when the first tab is
/// unusable. Cookies are browser-wide, so they can be cleared from there;
/// storage cannot, so any named key leaves the result false.
async fn forget_in_blank_tab(browser: &Browser, what: &Capture) -> bool {
    match browser.new_page("about:blank").await {
        Ok(blank) => {
            let cleared = forget(&blank, what).await;
            let _ = blank.close().await;
            cleared
        }
        Err(_) => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may panic; the crate denies it elsewhere
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // ---- pure parts

    const APP: &str = "https://app.example.com";

    fn page_check() -> Check {
        Check::PageReached {
            host: "app.example.com".into(),
            sign_in_paths: vec!["/login".into(), "/saml2".into()],
            selector: "#me".into(),
        }
    }

    fn snap(url: &str) -> Snapshot {
        Snapshot {
            url: Some(url.into()),
            ..Snapshot::default()
        }
    }

    #[test]
    fn page_check_needs_host_path_and_selector() {
        let checks = [page_check()];
        let mut s = snap("https://app.example.com/home?x=1");
        assert!(evaluate(&checks, &s).unwrap_err().contains("#me"));
        s.selectors.insert("#me".into());
        assert!(evaluate(&checks, &s).is_ok());

        for bad in [
            "https://app.example.com/login/step2",
            "https://app.example.com/saml2/acs",
            "https://app.example.com/Login/step2",
            "https://app.example.com/SAML2/acs",
            "http://app.example.com/home",
            "https://login.microsoftonline.com/home",
            "https://evil.com/@app.example.com/home",
            "https://app.example.com.evil.com/home",
            "about:blank",
        ] {
            let mut s = snap(bad);
            s.selectors.insert("#me".into());
            assert!(evaluate(&checks, &s).is_err(), "{bad} should not pass");
        }
        // Userinfo, port and case do not fool the host check.
        let mut s = snap("HTTPS://user:pw@APP.example.com:8443/home#frag");
        s.selectors.insert("#me".into());
        assert!(evaluate(&checks, &s).is_ok());
        assert!(evaluate(&checks, &Snapshot::default()).is_err());
    }

    #[test]
    fn http_is_accepted_only_for_localhost_names() {
        let none: [String; 0] = [];
        assert!(!url_past_sign_in(
            "http://app.example.com/",
            "app.example.com",
            &none
        ));
        assert!(url_past_sign_in(
            "https://app.example.com/",
            "app.example.com",
            &none
        ));
        assert!(url_past_sign_in(
            "http://127.0.0.1:8080/",
            "127.0.0.1",
            &none
        ));
        assert!(url_past_sign_in(
            "http://localhost:3000/x",
            "localhost",
            &none
        ));
        assert!(!url_past_sign_in(
            "http://127.0.0.1:8080/",
            "localhost",
            &none
        ));
    }

    #[test]
    fn origins_compare_by_scheme_host_and_port() {
        assert_eq!(
            origin_of("https://App.Example.com/a/b?q#f").as_deref(),
            Some("https://app.example.com")
        );
        // Default ports do not matter; other ports do.
        assert_eq!(
            origin_of("https://app.example.com:443/").as_deref(),
            Some("https://app.example.com")
        );
        assert_eq!(
            origin_of("http://app.example.com:80/").as_deref(),
            Some("http://app.example.com")
        );
        assert_eq!(
            origin_of("http://127.0.0.1:8080/x").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            origin_of("https://u:p@[::1]:9443/").as_deref(),
            Some("https://[::1]:9443")
        );
        assert_eq!(origin_of("about:blank"), None);
        assert_eq!(origin_of("file:///etc/passwd"), None);
        assert_eq!(origin_of("https:///nohost"), None);

        let app = "https://app.example.com";
        assert!(url_on_origin("https://app.example.com/home", app));
        assert!(url_on_origin("HTTPS://APP.example.com:443/x", app));
        assert!(!url_on_origin("http://app.example.com/home", app));
        assert!(!url_on_origin("https://app.example.com:8443/home", app));
        assert!(!url_on_origin("https://login.idp.example/home", app));
        assert!(!url_on_origin("https://app.example.com.evil.com/", app));
        assert!(!url_on_origin(
            "https://evil.com/?https://app.example.com",
            app
        ));
        assert!(!url_on_origin("about:blank", app));
        assert!(!url_on_origin(app, "not an origin"));
    }

    #[test]
    fn storage_keys_on_other_origins_are_different_keys() {
        let app = StorageKey::local("https://app.example.com", "token");
        let idp = StorageKey::local("https://idp.example.com", "token");
        assert_ne!(app, idp);
        let checks = [Check::StorageKey(app.clone())];
        let mut s = Snapshot::default();
        s.storage.insert(idp);
        let why = evaluate(&checks, &s).unwrap_err();
        assert!(why.contains("https://app.example.com"), "{why}");
        s.storage.insert(app);
        assert!(evaluate(&checks, &s).is_ok());
    }

    #[test]
    fn a_bad_storage_origin_is_refused() {
        let key = StorageKey::local("app.example.com", "k");
        let spec = SignIn::new(
            "tool",
            "https://app.example.com/",
            SignedIn::new().storage_key(key.clone()),
            Capture {
                storage: vec![key],
                ..Capture::default()
            },
        );
        assert!(matches!(spec.validate(), Err(Error::Input(_))));
    }

    #[test]
    fn a_match_needs_every_substring_and_is_case_sensitive() {
        let m = StorageMatch::session(APP, &["-accesstoken-", "t1"]);
        let key = "u1.t1-login.example.com-accesstoken-c1-t1-read";
        assert!(m.matches_key(key));
        // Partial: one of the two strings is missing.
        assert!(!m.matches_key("u1.t9-login.example.com-accesstoken-c1-read"));
        assert!(!m.matches_key("u1.t1-login.example.com-refreshtoken-c1-t1-read"));
        // Case matters.
        assert!(!m.matches_key("u1.t1-login.example.com-ACCESSTOKEN-c1-t1-read"));
        // An empty list matches nothing, and the spec is refused.
        let empty = StorageMatch::local(APP, &[]);
        assert!(!empty.matches_key("anything"));
        let spec = |m: StorageMatch| {
            SignIn::new(
                "tool",
                "https://a.example/",
                SignedIn::new().storage_match(m.clone()),
                Capture {
                    storage_matches: vec![m],
                    ..Capture::default()
                },
            )
        };
        assert!(matches!(spec(empty).validate(), Err(Error::Input(_))));
        assert!(matches!(
            spec(StorageMatch::local(APP, &["a", ""])).validate(),
            Err(Error::Input(_))
        ));
        assert!(matches!(
            spec(StorageMatch::local("app.example.com", &["a"])).validate(),
            Err(Error::Input(_))
        ));
        assert!(spec(m).validate().is_ok());
    }

    #[test]
    fn excludes_refuse_keys_that_contain_any_of_them() {
        let account = "u1.t1-login.example.com-t1";
        let token = "u1.t1-login.example.com-accesstoken-c1-t1-read";
        let m = StorageMatch::local(APP, &["-login.example.com-"]).excluding(&["-accesstoken-"]);
        assert!(m.matches_key(account));
        assert!(!m.matches_key(token));
        // Any one exclude is enough to refuse.
        let two =
            StorageMatch::local(APP, &["login"]).excluding(&["-refreshtoken-", "-accesstoken-"]);
        assert!(two.matches_key(account));
        assert!(!two.matches_key(token));
        assert!(!two.matches_key("u1-login-refreshtoken-x"));
        // Without excludes both match, as before.
        let plain = StorageMatch::local(APP, &["-login.example.com-"]);
        assert!(plain.matches_key(account) && plain.matches_key(token));
        assert!(m.describe().contains("but not \"-accesstoken-\""));
    }

    #[test]
    fn an_empty_exclude_is_refused() {
        let m = StorageMatch::local(APP, &["a"]).excluding(&["b", ""]);
        let spec = SignIn::new(
            "tool",
            "https://a.example/",
            SignedIn::new().storage_match(m.clone()),
            Capture {
                storage_matches: vec![m],
                ..Capture::default()
            },
        );
        assert!(matches!(spec.validate(), Err(Error::Input(_))));
    }

    #[test]
    fn a_storage_match_check_needs_one_matching_entry() {
        let m = StorageMatch::session(APP, &["-accesstoken-"]);
        let checks = [Check::StorageMatch(m.clone())];
        let mut s = Snapshot::default();
        let why = evaluate(&checks, &s).unwrap_err();
        assert!(why.contains("\"-accesstoken-\""), "{why}");
        assert!(why.contains(APP), "{why}");
        // The same strings in the other area are a different match.
        s.matched
            .insert(StorageMatch::local(APP, &["-accesstoken-"]));
        assert!(evaluate(&checks, &s).is_err());
        s.matched.insert(m);
        assert!(evaluate(&checks, &s).is_ok());
    }

    #[test]
    fn too_many_matches_fail_naming_the_strings_and_the_count() {
        let m = StorageMatch::local(APP, &["-accesstoken-", "t1"]);
        let (reason, next) = reason_and_next(stop_error(
            &Stop::TooMany(format!("{} entries matched the {}", 21, m.describe())),
            "mytool",
            Duration::from_secs(60),
            Some((true, Path::new("/p"))),
        ));
        assert!(reason.contains("21 entries"), "{reason}");
        assert!(reason.contains("\"-accesstoken-\" and \"t1\""), "{reason}");
        assert!(reason.contains("more than the 20"), "{reason}");
        assert!(reason.contains("were cleared"), "{reason}");
        assert!(next.contains("narrower"), "{next}");
    }

    #[test]
    fn a_missing_match_is_named_by_its_strings() {
        let m = StorageMatch::local(APP, &["-accesstoken-", "t1"]);
        let (reason, next) = reason_and_next(stop_error(
            &Stop::KeyMissing(format!("No key was set among the {}", m.describe())),
            "mytool",
            Duration::from_secs(60),
            None,
        ));
        assert!(reason.contains("\"-accesstoken-\" and \"t1\""), "{reason}");
        assert!(next.contains("`mytool update`"));
    }

    #[test]
    fn debug_hides_matched_values() {
        let captured = Captured {
            storage: vec![StorageValue {
                key: StorageKey::session(APP, "u1-accesstoken-c1"),
                value: "{\"secret\":\"MATCH-SECRET-3\"}".into(),
            }],
            ..Captured::default()
        };
        let text = format!("{captured:?}");
        assert!(!text.contains("MATCH-SECRET-3"));
        assert!(text.contains("<redacted>") && text.contains("u1-accesstoken-c1"));
    }

    fn reason_and_next(err: Error) -> (String, String) {
        let Error::SignIn { reason, next } = err else {
            panic!("expected a SignIn error, got {err:?}");
        };
        (reason, next)
    }

    #[test]
    fn failure_reasons_say_what_happened_and_whether_cleanup_worked() {
        let dir = Path::new("/p/chrome-profile");
        let five = Duration::from_secs(300);

        let (reason, next) = reason_and_next(stop_error(
            &Stop::TimedOut("the cookie sid is not set".into()),
            "mytool",
            five,
            Some((true, dir)),
        ));
        assert!(
            reason.contains("did not finish within 5 minutes"),
            "{reason}"
        );
        assert!(reason.contains("the cookie sid is not set"), "{reason}");
        assert!(
            reason.contains("were cleared from the Chrome profile"),
            "{reason}"
        );
        assert_eq!(
            next,
            "Run `mytool auth login` again and finish signing in within 5 minutes."
        );

        let (reason, next) = reason_and_next(stop_error(
            &Stop::Closed,
            "mytool",
            five,
            Some((false, dir)),
        ));
        assert!(reason.contains("window was closed"), "{reason}");
        assert!(
            reason.contains("could not all be confirmed cleared"),
            "{reason}"
        );
        assert!(reason.contains("/p/chrome-profile"), "{reason}");
        assert!(next.contains("`mytool auth login`"));

        let (reason, next) = reason_and_next(stop_error(
            &Stop::KeyMissing("The localStorage key k was not set on https://a.example".into()),
            "mytool",
            five,
            Some((true, dir)),
        ));
        assert!(
            reason.starts_with("The localStorage key k was not set on https://a.example after")
        );
        assert!(next.contains("`mytool update`"));

        let (reason, _) = reason_and_next(stop_error(
            &Stop::TimedOut("x".into()),
            "t",
            Duration::from_secs(30),
            None,
        ));
        assert!(reason.contains("within 30 seconds"), "{reason}");
        assert!(!reason.contains("profile"), "{reason}");
        assert_eq!(wait_text(Duration::from_secs(60)), "1 minute");
        assert_eq!(wait_text(Duration::from_secs(61)), "2 minutes");
        // No stop reason is the Chrome-not-installed advice.
        let f = Error::SignIn {
            reason: reason.clone(),
            next: String::new(),
        }
        .failure("t");
        assert_eq!(f.class, "sign_in");
    }

    #[test]
    fn cookie_and_storage_checks_need_every_item() {
        let checks = [
            Check::CookiesPresent {
                url: "https://a.example/".into(),
                names: vec!["sid".into(), "csrf".into()],
            },
            Check::StorageKey(StorageKey::local(APP, "jwt")),
        ];
        let mut s = Snapshot::default();
        s.cookies
            .insert("https://a.example/".into(), HashSet::from(["sid".into()]));
        assert!(evaluate(&checks, &s).unwrap_err().contains("csrf"));
        s.cookies
            .get_mut("https://a.example/")
            .map(|set| set.insert("csrf".into()));
        assert!(evaluate(&checks, &s).unwrap_err().contains("jwt"));
        // The same key in the other area does not count.
        s.storage.insert(StorageKey::session(APP, "jwt"));
        assert!(evaluate(&checks, &s).is_err());
        s.storage.insert(StorageKey::local(APP, "jwt"));
        assert!(evaluate(&checks, &s).is_ok());
    }

    #[test]
    fn all_checks_must_pass_and_none_means_refusal() {
        let two = [
            Check::StorageKey(StorageKey::local(APP, "a")),
            Check::StorageKey(StorageKey::local(APP, "b")),
        ];
        let mut s = Snapshot::default();
        s.storage.insert(StorageKey::local(APP, "a"));
        assert!(evaluate(&two, &s).unwrap_err().contains('b'));

        let spec = SignIn::new(
            "tool",
            "https://a.example/",
            SignedIn::new(),
            Capture {
                cookie_urls: vec!["https://a.example/".into()],
                ..Capture::default()
            },
        );
        assert!(matches!(spec.validate(), Err(Error::Input(_))));
    }

    #[test]
    fn validation_refuses_bad_specs() {
        let ok = SignIn::new(
            "tool",
            "https://a.example/",
            SignedIn::new().storage_key(StorageKey::local(APP, "k")),
            Capture {
                storage: vec![StorageKey::local(APP, "k")],
                ..Capture::default()
            },
        );
        assert!(ok.validate().is_ok());
        let mut bad = ok.clone();
        bad.start_url = "file:///etc/passwd".into();
        assert!(bad.validate().is_err());
        let mut bad = ok.clone();
        bad.tool = "../x".into();
        assert!(bad.validate().is_err());
        let mut bad = ok;
        bad.capture = Capture::default();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn profile_path_on_macos() {
        let p = profile_dir_from(
            "mytool",
            Os::Mac,
            Some(Path::new("/Users/sam")),
            Some(Path::new("/ignored")),
        )
        .unwrap();
        assert_eq!(
            p,
            Path::new("/Users/sam/Library/Application Support/mytool/chrome-profile")
        );
    }

    #[test]
    fn profile_path_on_linux() {
        let home = Some(Path::new("/home/sam"));
        let p = profile_dir_from("mytool", Os::Linux, home, Some(Path::new("/data"))).unwrap();
        assert_eq!(p, Path::new("/data/mytool/chrome-profile"));
        let p = profile_dir_from("mytool", Os::Linux, home, None).unwrap();
        assert_eq!(p, Path::new("/home/sam/.local/share/mytool/chrome-profile"));
        // An empty or relative XDG_DATA_HOME is ignored, as the spec says.
        for xdg in ["", "relative/dir"] {
            let p = profile_dir_from("mytool", Os::Linux, home, Some(Path::new(xdg))).unwrap();
            assert_eq!(p, Path::new("/home/sam/.local/share/mytool/chrome-profile"));
        }
    }

    #[test]
    fn profile_path_errors() {
        assert!(profile_dir_from("t", Os::Mac, None, None).is_err());
        assert!(profile_dir_from("t", Os::Linux, Some(Path::new("rel")), None).is_err());
        assert!(profile_dir_from("t", Os::Other, Some(Path::new("/h")), None).is_err());
        for name in ["", ".hidden", "a/b", "a\\b", "..", "a b"] {
            assert!(
                matches!(
                    profile_dir_from(name, Os::Linux, Some(Path::new("/h")), None),
                    Err(Error::Input(_))
                ),
                "{name:?} should be refused"
            );
        }
    }

    #[test]
    fn expiry_conversion() {
        assert_eq!(expires_from_cdp(true, -1.0), None);
        assert_eq!(expires_from_cdp(true, 1_800_000_000.0), None);
        assert_eq!(expires_from_cdp(false, -1.0), None);
        assert_eq!(expires_from_cdp(false, 0.0), None);
        assert_eq!(expires_from_cdp(false, f64::NAN), None);
        assert_eq!(
            expires_from_cdp(false, 1_800_000_000.5),
            Some(1_800_000_000.5)
        );
    }

    #[test]
    fn debug_never_prints_a_value() {
        let captured = Captured {
            cookies: vec![Cookie {
                name: "sid".into(),
                value: "COOKIE-SECRET-1".into(),
                domain: "a.example".into(),
                path: "/".into(),
                secure: true,
                expires: None,
            }],
            storage: vec![StorageValue {
                key: StorageKey::local(APP, "jwt"),
                value: "TOKEN-SECRET-2".into(),
            }],
            profile_cleared: true,
        };
        let text = format!("{captured:?} {:#?}", captured.storage);
        assert!(!text.contains("COOKIE-SECRET-1"));
        assert!(!text.contains("TOKEN-SECRET-2"));
        assert!(text.contains("<redacted>"));
        assert!(text.contains("jwt"));
    }

    #[test]
    fn real_launch_uses_the_real_key_store() {
        for flag in CHROME_FLAGS {
            assert!(!flag.contains("use-mock-keychain"));
            assert!(!flag.contains("password-store"));
        }
        // A stand-in executable path, so this needs no Chrome: the builder
        // only records it, and the launch arguments are what is checked.
        let dir = Path::new("/tmp/w2t-never-created");
        let config = launch_builder(dir, &Options::new())
            .chrome_executable("/usr/bin/true")
            .build()
            .expect("the config builds with an explicit executable");
        let text = format!("{config:?}");
        assert!(text.contains("disable_default_args: true"), "{text}");
        assert!(!text.contains("use-mock-keychain"), "{text}");
        assert!(!text.contains("password-store"), "{text}");
        assert!(text.contains("no-first-run"), "{text}");
        assert!(text.contains("enable-automation"), "{text}");
        // The test-only headless option is the one that keeps chromiumoxide's
        // defaults (the mock keychain), and it is off by default.
        let test_cfg = launch_builder(dir, &Options::new().headless_mock_keychain())
            .chrome_executable("/usr/bin/true")
            .build()
            .expect("builds");
        assert!(format!("{test_cfg:?}").contains("disable_default_args: false"));
    }

    #[cfg(unix)]
    #[test]
    fn profile_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = test_dir("perm");
        let dir = base.join("tool").join("chrome-profile");
        prepare_profile_dir(&dir, "mytool").unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        // Fine again when it already exists.
        prepare_profile_dir(&dir, "mytool").unwrap();
        // Group or other access is refused.
        for open in [0o750, 0o705, 0o755] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(open)).unwrap();
            let (reason, next) = reason_and_next(prepare_profile_dir(&dir, "mytool").unwrap_err());
            assert!(reason.contains("opened by other users"), "{reason}");
            assert_eq!(
                next,
                format!(
                    "Run `chmod 700 {}`, then run `mytool auth login` again.",
                    dir.display()
                )
            );
        }
        // A symlink is refused.
        let link = base.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let (reason, next) = reason_and_next(prepare_profile_dir(&link, "mytool").unwrap_err());
        assert!(reason.contains("symlink"), "{reason}");
        assert!(next.contains("mytool auth login"), "{next}");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn test_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let dir =
            std::env::temp_dir().join(format!("w2t-signin-{label}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // ---- real Chrome

    const SECRET_COOKIE: &str = "W2TCOOKIEVALUE0123456789";
    const SECRET_TOKEN: &str = "W2TTOKENVALUE9876543210";
    const SECRET_ACCESS: &str = "zq-a";
    const SECRET_REFRESH: &str = "zq-r";

    /// A tiny HTTP server on 127.0.0.1. `/` sets a cookie and a localStorage
    /// key; `/blank` sets nothing.
    struct Server {
        port: u16,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Server {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let thread = std::thread::spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0u8; 4096];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                            let (extra, body) = if request.starts_with("GET / ") {
                                (
                                    format!(
                                        "Set-Cookie: w2t_sid={SECRET_COOKIE}; Path=/; HttpOnly\r\n"
                                    ),
                                    format!(
                                        "<html><body><div id=\"signed-in\">ok</div><script>\
                                         localStorage.setItem(\"w2t_token\",\"{SECRET_TOKEN}\");\
                                         </script></body></html>"
                                    ),
                                )
                            } else if request.starts_with("GET /tokens ") {
                                (
                                    String::new(),
                                    format!(
                                        "<html><body><div id=\"t\">t</div><script>\
                                         var a=\"u1.t1-login.example.com-accesstoken-c1-t1-read\";\
                                         var r=\"u1.t1-login.example.com-refreshtoken-c1-t1-read\";\
                                         sessionStorage.setItem(a,'{{\"secret\":\"{SECRET_ACCESS}\"}}');\
                                         sessionStorage.setItem(r,'{{\"secret\":\"{SECRET_REFRESH}\"}}');\
                                         sessionStorage.setItem(\"unrelated\",\"keep\");\
                                         localStorage.setItem(a,'{{\"secret\":\"{SECRET_ACCESS}\"}}');\
                                         </script></body></html>"
                                    ),
                                )
                            } else if request.starts_with("GET /many ") {
                                (
                                    String::new(),
                                    "<html><body><div id=\"t\">t</div><script>\
                                     for(var i=0;i<21;i++){sessionStorage.setItem(\
                                     \"k\"+i+\"-many-x\",\"zq-many-value-\"+i);}\
                                     </script></body></html>"
                                        .into(),
                                )
                            } else if request.starts_with("GET /blank ") {
                                (
                                    String::new(),
                                    "<html><body><div id=\"b\">b</div><script>\
                                     var b=document.getElementById(\"b\");\
                                     b.setAttribute(\"data-token\",\
                                     String(localStorage.getItem(\"w2t_token\")));\
                                     b.setAttribute(\"data-access\",String(Object.keys(\
                                     localStorage).filter(function(k){return \
                                     k.indexOf(\"-accesstoken-\")>=0;}).length));\
                                     </script></body></html>"
                                        .into(),
                                )
                            } else {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                continue;
                            };
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{extra}\
                                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(response.as_bytes());
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            });
            Self {
                port,
                stop,
                thread: Some(thread),
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// Counts the files under `dir` whose bytes contain `needle`.
    fn files_containing(dir: &Path, needle: &str) -> usize {
        let mut count = 0;
        let Ok(entries) = std::fs::read_dir(dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                count += files_containing(&path, needle);
            } else if let Ok(bytes) = std::fs::read(&path)
                && bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
            {
                eprintln!("  match in {}", path.display());
                count += 1;
            }
        }
        count
    }

    /// A sign-in against the test server: `start` is a path, `selector` is
    /// the page element that proves it, and what is captured is the cookie
    /// URL plus any storage keys given.
    fn spec_for(server: &Server, start: &str, selector: &str, storage: &[StorageKey]) -> SignIn {
        let url = server.url(start);
        SignIn::new(
            "w2t-test",
            url.clone(),
            SignedIn::new().page_past_sign_in("127.0.0.1", &["/login"], selector),
            Capture {
                cookie_urls: vec![url],
                storage: storage.to_vec(),
                ..Capture::default()
            },
        )
    }

    fn run_blocking(
        runtime: &tokio::runtime::Runtime,
        spec: &SignIn,
        options: &Options,
    ) -> Result<Captured> {
        runtime.block_on(run(spec, options, |line| eprintln!("progress: {line}")))
    }

    /// Drives real headless Chrome (mock keychain, temporary profile,
    /// 127.0.0.1 only). Run with `cargo test -- --ignored`.
    #[test]
    #[ignore = "needs Google Chrome; run with --ignored"]
    fn real_chrome_captures_then_clears_the_profile() {
        let server = Server::start();
        let profile = test_dir("chrome").join("chrome-profile");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let origin = format!("http://127.0.0.1:{}", server.port);
        let token = StorageKey::local(&origin, "w2t_token");
        let options = Options::new()
            .timeout(Duration::from_secs(60))
            .profile_dir(&profile)
            .headless_mock_keychain();
        let short = Options::new()
            .timeout(Duration::from_secs(3))
            .profile_dir(&profile)
            .headless_mock_keychain();

        // 1. The whole flow: all three checks, capture, then clear.
        let home = server.url("/");
        let spec = SignIn::new(
            "w2t-test",
            home.clone(),
            SignedIn::new()
                .page_past_sign_in("127.0.0.1", &["/login"], "#signed-in")
                .cookies_present(&home, &["w2t_sid"])
                .storage_key(token.clone()),
            Capture {
                cookie_urls: vec![home.clone()],
                storage: vec![token.clone()],
                ..Capture::default()
            },
        );
        let captured = run_blocking(&runtime, &spec, &options).unwrap();
        eprintln!("captured: {captured:?}");
        assert_eq!(captured.cookies.len(), 1);
        assert_eq!(captured.cookies[0].name, "w2t_sid");
        assert_eq!(captured.cookies[0].value, SECRET_COOKIE);
        assert_eq!(captured.cookies[0].expires, None, "session cookie");
        assert_eq!(captured.storage_value(&token), Some(SECRET_TOKEN));
        assert!(captured.profile_cleared);

        // 2. A failed run, cleaned up from a fresh blank tab (as if the
        //    first tab were gone): the cookie is cleared and the error says
        //    so. A storage key cannot be cleared from there, so none is named.
        let never = spec_for(&server, "/", "#never-there", &[]);
        let err = run_blocking(&runtime, &never, &short.clone().blank_tab_cleanup()).unwrap_err();
        let (reason, next) = reason_and_next(err);
        eprintln!("blank-tab failure: {reason}");
        assert!(
            reason.contains("did not finish within 3 seconds"),
            "{reason}"
        );
        assert!(reason.contains("were cleared"), "{reason}");
        assert!(next.contains("`w2t-test auth login`"), "{next}");
        let after_blank =
            run_blocking(&runtime, &spec_for(&server, "/blank", "#b", &[]), &options).unwrap();
        assert!(
            after_blank.cookies.is_empty(),
            "cookie survived blank-tab cleanup"
        );

        // 3. A failed run cleaned up through the first tab, with a key.
        let never = spec_for(&server, "/", "#never-there", std::slice::from_ref(&token));
        let (reason, _) = reason_and_next(run_blocking(&runtime, &never, &short).unwrap_err());
        eprintln!("first-tab failure: {reason}");
        assert!(reason.contains("were cleared"), "{reason}");

        // 4. Reopened on a page that sets nothing, the page itself reports
        //    the key absent on this origin, and the cookie is gone.
        let blank = spec_for(&server, "/blank", "#b[data-token=\"null\"]", &[]);
        let second = run_blocking(&runtime, &blank, &options).unwrap();
        assert!(second.cookies.is_empty(), "cookie survived in the profile");

        // 5. A key on another origin neither satisfies a check nor gets
        //    cleared: the tab is on 127.0.0.1, the key names localhost.
        let wrong = StorageKey::local(format!("http://localhost:{}", server.port), "w2t_token");
        let wrong_spec = SignIn::new(
            "w2t-test",
            server.url("/"),
            SignedIn::new().storage_key(wrong.clone()),
            Capture {
                storage: vec![wrong],
                ..Capture::default()
            },
        );
        let (reason, _) = reason_and_next(run_blocking(&runtime, &wrong_spec, &short).unwrap_err());
        assert!(
            reason.contains("is not set on http://localhost"),
            "{reason}"
        );

        // 6. Pattern matches: the page keeps an access and a refresh token in
        //    sessionStorage (and the access one in localStorage too) under
        //    keys that hold ids. The sign-in names only the fixed parts.
        let tokens = server.url("/tokens");
        let access = StorageMatch::session(&origin, &["-accesstoken-"]);
        let refresh = StorageMatch::session(&origin, &["-refreshtoken-"]);
        let local_access = StorageMatch::local(&origin, &["-accesstoken-"]);
        let pattern_spec = SignIn::new(
            "w2t-test",
            tokens.clone(),
            SignedIn::new()
                .page_past_sign_in("127.0.0.1", &["/login"], "#t")
                .storage_match(access.clone()),
            Capture {
                storage_matches: vec![access.clone(), refresh.clone(), local_access.clone()],
                ..Capture::default()
            },
        );
        let got = run_blocking(&runtime, &pattern_spec, &options).unwrap();
        eprintln!("pattern captured: {got:?}");
        let key_a = StorageKey::session(&origin, "u1.t1-login.example.com-accesstoken-c1-t1-read");
        let key_r = StorageKey::session(&origin, "u1.t1-login.example.com-refreshtoken-c1-t1-read");
        let key_l = StorageKey::local(&origin, "u1.t1-login.example.com-accesstoken-c1-t1-read");
        assert_eq!(got.storage.len(), 3);
        assert_eq!(
            got.storage_value(&key_a),
            Some(format!("{{\"secret\":\"{SECRET_ACCESS}\"}}").as_str())
        );
        assert_eq!(
            got.storage_value(&key_r),
            Some(format!("{{\"secret\":\"{SECRET_REFRESH}\"}}").as_str())
        );
        assert!(got.storage_value(&key_l).is_some());
        assert!(got.profile_cleared, "matches were not confirmed cleared");
        let shown = format!("{got:?}");
        assert!(!shown.contains(SECRET_ACCESS) && !shown.contains(SECRET_REFRESH));
        // Afterwards the profile no longer has them: a page that reports how
        // many localStorage keys contain the pattern sees none.
        let gone = spec_for(&server, "/blank", "#b[data-access=\"0\"]", &[]);
        run_blocking(&runtime, &gone, &options).unwrap();

        // Excludes: the shared prefix with the access entries refused takes
        // only the refresh entry.
        let only_refresh =
            StorageMatch::session(&origin, &["login.example.com"]).excluding(&["-accesstoken-"]);
        let excl_spec = SignIn::new(
            "w2t-test",
            tokens.clone(),
            SignedIn::new().page_past_sign_in("127.0.0.1", &["/login"], "#t"),
            Capture {
                storage_matches: vec![only_refresh],
                ..Capture::default()
            },
        );
        let got = run_blocking(&runtime, &excl_spec, &options).unwrap();
        assert_eq!(got.storage.len(), 1);
        assert!(got.storage_value(&key_r).is_some());

        // More entries than the cap fail the sign-in, naming the strings and
        // the count, never a value; the entries are still cleared.
        let many = StorageMatch::session(&origin, &["-many-"]);
        let many_spec = SignIn::new(
            "w2t-test",
            server.url("/many"),
            SignedIn::new().page_past_sign_in("127.0.0.1", &["/login"], "#t"),
            Capture {
                storage_matches: vec![many],
                ..Capture::default()
            },
        );
        let (reason, _) = reason_and_next(run_blocking(&runtime, &many_spec, &short).unwrap_err());
        assert!(reason.contains("21 entries"), "{reason}");
        assert!(reason.contains("\"-many-\""), "{reason}");
        assert!(reason.contains("were cleared"), "{reason}");
        assert!(!reason.contains("zq-many-value"), "{reason}");

        // A match that finds nothing fails like a missing key, naming the
        // strings and no value.
        let nothing = StorageMatch::session(&origin, &["-nothing-"]);
        let missing_spec = SignIn::new(
            "w2t-test",
            tokens,
            SignedIn::new().page_past_sign_in("127.0.0.1", &["/login"], "#t"),
            Capture {
                storage_matches: vec![nothing],
                ..Capture::default()
            },
        );
        let (reason, _) =
            reason_and_next(run_blocking(&runtime, &missing_spec, &short).unwrap_err());
        assert!(reason.contains("\"-nothing-\""), "{reason}");
        assert!(!reason.contains(SECRET_ACCESS), "{reason}");

        // What is left on disk, for the report: Chrome encrypts cookie values,
        // and the HTTP cache keeps page bodies (this test's page embeds the token).
        eprintln!(
            "profile files holding the cookie value: {}",
            files_containing(&profile, SECRET_COOKIE)
        );
        eprintln!(
            "profile files holding the token value: {}",
            files_containing(&profile, SECRET_TOKEN)
        );
        let _ = std::fs::remove_dir_all(profile.parent().unwrap_or(&profile));
    }
}
