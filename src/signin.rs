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
//! URL), on the origin it is on when the checks pass. A sign-in that
//! finishes in a pop-up or another tab is not seen.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chromiumoxide::Page;
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::network::{DeleteCookiesParams, GetCookiesParams};
use futures::StreamExt;

use crate::error::{Error, Result};
use crate::session::Cookie;

/// How often to check whether sign-in has finished.
const POLL: Duration = Duration::from_millis(750);
/// After this many failed page reads in a row, the window is taken as closed.
const LOST_AFTER: u32 = 4;
/// How long a clean Chrome exit may take before the process is killed.
const EXIT_GRACE: Duration = Duration::from_secs(10);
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

/// One web storage key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StorageKey {
    /// Which storage area.
    pub area: StorageArea,
    /// The key's name.
    pub key: String,
}

impl StorageKey {
    /// A `localStorage` key.
    #[must_use]
    pub fn local(key: impl Into<String>) -> Self {
        Self {
            area: StorageArea::Local,
            key: key.into(),
        }
    }

    /// A `sessionStorage` key.
    #[must_use]
    pub fn session(key: impl Into<String>) -> Self {
        Self {
            area: StorageArea::Session,
            key: key.into(),
        }
    }
}

/// One thing that must be true before the user counts as signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// The page is on `host` (http or https), its path does not start with
    /// any of `sign_in_paths`, and an element matching `selector` exists.
    PageReached {
        /// The app's host, e.g. `app.example.com` (no port, no scheme).
        host: String,
        /// Path prefixes that are sign-in hand-offs, e.g. `/login`.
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
    /// The storage key exists on the page's origin.
    StorageKey(StorageKey),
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

    /// The checks, in the order they were added.
    #[must_use]
    pub fn checks(&self) -> &[Check] {
        &self.checks
    }
}

/// What to keep once the checks pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capture {
    /// Every cookie Chrome would send to each of these URLs is captured.
    pub cookie_urls: Vec<String>,
    /// These storage keys are captured. A key that is not set is an error.
    pub storage: Vec<StorageKey>,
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
        if self.capture.cookie_urls.is_empty() && self.capture.storage.is_empty() {
            return Err(Error::Input(
                "The sign-in captures nothing: name cookie URLs or storage keys".into(),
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
}

impl Default for Options {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            profile_dir: None,
            headless_mock_keychain: false,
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
            return Err(Error::Browser(
                "There is no default Chrome profile folder on this platform; pass one with \
                 Options::profile_dir"
                    .into(),
            ));
        }
    };
    Ok(base.join(tool).join("chrome-profile"))
}

fn no_home() -> Error {
    Error::Browser(
        "The home folder is not set, so there is no default Chrome profile folder; pass one \
         with Options::profile_dir"
            .into(),
    )
}

/// The default Chrome profile folder for `tool`, from `HOME` and
/// `XDG_DATA_HOME`. It is only a path; [`run`] creates it.
///
/// # Errors
/// [`Error::Input`] for a tool name that is not a plain folder name;
/// [`Error::Browser`] when the platform has no default or `HOME` is unset.
pub fn default_profile_dir(tool: &str) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    profile_dir_from(tool, Os::current(), home.as_deref(), xdg.as_deref())
}

/// Creates the profile folder owner-only (mode 0700) if it is missing, and
/// refuses one that is a symlink, is not a folder, or that group or others
/// can open.
fn prepare_profile_dir(dir: &Path) -> Result<()> {
    let io = |source| Error::Io {
        path: dir.to_path_buf(),
        source,
    };
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(Error::Browser(format!(
                    "The Chrome profile path {} is not a plain folder; remove it or choose another",
                    dir.display()
                )));
            }
            check_owner_only(&meta, dir)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            create_private_dir(dir).map_err(io)?;
            let meta = std::fs::symlink_metadata(dir).map_err(io)?;
            check_owner_only(&meta, dir)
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
fn check_owner_only(meta: &std::fs::Metadata, dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 == 0 {
        Ok(())
    } else {
        Err(Error::Browser(format!(
            "The Chrome profile folder {} can be opened by other users (mode {mode:o}); \
             run `chmod 700` on it, or remove it",
            dir.display()
        )))
    }
}

#[cfg(not(unix))]
fn check_owner_only(_meta: &std::fs::Metadata, _dir: &Path) -> Result<()> {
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
}

/// Splits `http(s)://authority/path?query#fragment` into the lowercased
/// scheme, the lowercased host, and the path. `None` for any other scheme.
fn split_url(url: &str) -> Option<(String, String, &str)> {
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
    let path = if tail.starts_with('/') {
        tail.split(['?', '#']).next().unwrap_or("/")
    } else {
        "/"
    };
    Some((scheme, host.to_ascii_lowercase(), path))
}

/// True if `url` is an http(s) page on `host` whose path is not a sign-in
/// hand-off.
fn url_past_sign_in(url: &str, host: &str, sign_in_paths: &[String]) -> bool {
    split_url(url).is_some_and(|(_, h, path)| {
        h == host.to_ascii_lowercase() && !sign_in_paths.iter().any(|p| path.starts_with(p))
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
                    return Err(format!("the {} key {} is not set", key.area.js(), key.key));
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

/// Opens Chrome, waits for the user to sign in, captures what `spec` names,
/// clears it from the profile and closes Chrome.
///
/// `progress` is called with short status lines for the user; none holds a
/// captured value.
///
/// # Errors
/// [`Error::Input`] for a `spec` that could not work. [`Error::Browser`]
/// when Chrome cannot be found or started, when the user closes the window
/// before sign-in finishes, on a timeout, or when a named storage key is
/// not set. [`Error::Io`] when the profile folder cannot be created.
pub async fn run(spec: &SignIn, options: &Options, progress: impl Fn(&str)) -> Result<Captured> {
    spec.validate()?;
    let dir = match &options.profile_dir {
        Some(dir) => dir.clone(),
        None => default_profile_dir(&spec.tool)?,
    };
    prepare_profile_dir(&dir)?;
    let config = launch_config(&dir, options)?;
    let (mut browser, mut handler) = Browser::launch(config)
        .await
        .map_err(|e| Error::Browser(format!("could not start Chrome: {e}")))?;
    let events = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let page = browser
        .new_page(spec.start_url.as_str())
        .await
        .map_err(|e| Error::Browser(format!("could not open the sign-in page: {e}")));
    let result = match &page {
        Ok(page) => {
            progress("Sign in in the Chrome window that opened.");
            let outcome = wait_and_capture(page, spec, options.timeout, &events, &progress).await;
            // Whatever happened, leave nothing the tool captured in the
            // profile. A failed or timed-out run clears what was set so far.
            let cleared = forget(page, &spec.capture).await;
            outcome.map(|mut captured| {
                captured.profile_cleared = cleared;
                captured
            })
        }
        Err(e) => Err(Error::Browser(e.to_string())),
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

/// The Chrome launch settings: visible and hardened for a real sign-in, or
/// (test only) headless with chromiumoxide's defaults.
fn launch_config(dir: &Path, options: &Options) -> Result<BrowserConfig> {
    let mut builder = BrowserConfig::builder()
        .user_data_dir(dir)
        .window_size(1000, 800);
    if !options.headless_mock_keychain {
        builder = builder.with_head().disable_default_args();
        for flag in CHROME_FLAGS {
            builder = builder.arg(flag);
        }
    }
    builder.build().map_err(|e| {
        Error::Browser(format!(
            "could not find or configure Google Chrome ({e}); install Chrome and try again"
        ))
    })
}

/// Polls until the checks pass, then captures. Fails if the window closes
/// or the time runs out.
async fn wait_and_capture(
    page: &Page,
    spec: &SignIn,
    timeout: Duration,
    events: &tokio::task::JoinHandle<()>,
    progress: &impl Fn(&str),
) -> Result<Captured> {
    let start = Instant::now();
    let mut failures = 0;
    let mut missing = String::from("no page was read");
    loop {
        if events.is_finished() {
            return Err(closed());
        }
        match take_snapshot(page, &spec.signed_in.checks).await {
            None => {
                failures += 1;
                if failures >= LOST_AFTER {
                    return Err(closed());
                }
            }
            Some(snap) => {
                failures = 0;
                match evaluate(&spec.signed_in.checks, &snap) {
                    Ok(()) => {
                        progress("Signed in; copying what the tool needs.");
                        return capture(page, &spec.capture).await;
                    }
                    Err(why) => missing = why,
                }
            }
        }
        if start.elapsed() > timeout {
            return Err(Error::Browser(format!(
                "timed out after {}s waiting for sign-in: {missing}",
                timeout.as_secs()
            )));
        }
        tokio::time::sleep(POLL).await;
    }
}

fn closed() -> Error {
    Error::Browser("the Chrome window was closed before sign-in finished".into())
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
                if storage_get(page, key).await.is_some() {
                    snap.storage.insert(key.clone());
                }
            }
        }
    }
    Some(snap)
}

/// The cookies Chrome would send to any of `urls`.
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

/// A storage value, or `None` if the key is not set or storage cannot be
/// read on this page.
async fn storage_get(page: &Page, key: &StorageKey) -> Option<String> {
    let name = serde_json::to_string(&key.key).ok()?;
    let js = format!(
        "(function(){{try{{return window.{}.getItem({name});}}catch(e){{return null;}}}})()",
        key.area.js()
    );
    page.evaluate(js).await.ok()?.into_value::<String>().ok()
}

/// Removes a storage key. True if the call ran.
async fn storage_remove(page: &Page, key: &StorageKey) -> bool {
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

/// Copies out the cookies and storage values the tool named.
async fn capture(page: &Page, what: &Capture) -> Result<Captured> {
    let mut captured = Captured::default();
    if !what.cookie_urls.is_empty() {
        let cookies = cookies_for(page, &what.cookie_urls)
            .await
            .map_err(|e| Error::Browser(format!("could not read the cookies: {e}")))?;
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
    for key in &what.storage {
        let value = storage_get(page, key).await.ok_or_else(|| {
            Error::Browser(format!(
                "the {} key {} was not set after sign-in",
                key.area.js(),
                key.key
            ))
        })?;
        captured.storage.push(StorageValue {
            key: key.clone(),
            value,
        });
    }
    Ok(captured)
}

/// Deletes the named cookies and storage keys from the profile, then checks
/// they are gone. True only if everything is confirmed gone.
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
    for key in &what.storage {
        // A key that was never set needs no removal, and a page where
        // storage cannot be read has nothing of ours.
        if storage_get(page, key).await.is_some() {
            let removed = storage_remove(page, key).await;
            all_gone &= removed && storage_get(page, key).await.is_none();
        }
    }
    all_gone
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
    fn cookie_and_storage_checks_need_every_item() {
        let checks = [
            Check::CookiesPresent {
                url: "https://a.example/".into(),
                names: vec!["sid".into(), "csrf".into()],
            },
            Check::StorageKey(StorageKey::local("jwt")),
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
        s.storage.insert(StorageKey::session("jwt"));
        assert!(evaluate(&checks, &s).is_err());
        s.storage.insert(StorageKey::local("jwt"));
        assert!(evaluate(&checks, &s).is_ok());
    }

    #[test]
    fn all_checks_must_pass_and_none_means_refusal() {
        let two = [
            Check::StorageKey(StorageKey::local("a")),
            Check::StorageKey(StorageKey::local("b")),
        ];
        let mut s = Snapshot::default();
        s.storage.insert(StorageKey::local("a"));
        assert!(evaluate(&two, &s).unwrap_err().contains('b'));

        let spec = SignIn::new(
            "tool",
            "https://a.example/",
            SignedIn::new(),
            Capture {
                cookie_urls: vec!["https://a.example/".into()],
                storage: vec![],
            },
        );
        assert!(matches!(spec.validate(), Err(Error::Input(_))));
    }

    #[test]
    fn validation_refuses_bad_specs() {
        let ok = SignIn::new(
            "tool",
            "https://a.example/",
            SignedIn::new().storage_key(StorageKey::local("k")),
            Capture {
                cookie_urls: vec![],
                storage: vec![StorageKey::local("k")],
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
                key: StorageKey::local("jwt"),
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
        let dir = Path::new("/tmp/w2t-never-created");
        let config = launch_config(dir, &Options::new());
        // Chrome may be missing on this machine; then there is nothing to check.
        if let Ok(config) = config {
            let text = format!("{config:?}");
            assert!(text.contains("disable_default_args: true"), "{text}");
            assert!(!text.contains("use-mock-keychain"), "{text}");
            assert!(!text.contains("password-store"), "{text}");
            assert!(text.contains("no-first-run"), "{text}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn profile_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let base = test_dir("perm");
        let dir = base.join("tool").join("chrome-profile");
        prepare_profile_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        // Fine again when it already exists.
        prepare_profile_dir(&dir).unwrap();
        // Group or other access is refused.
        for open in [0o750, 0o705, 0o755] {
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(open)).unwrap();
            assert!(matches!(prepare_profile_dir(&dir), Err(Error::Browser(_))));
        }
        // A symlink is refused.
        let link = base.join("link");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        assert!(prepare_profile_dir(&link).is_err());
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
                            } else if request.starts_with("GET /blank ") {
                                (
                                    String::new(),
                                    "<html><body><div id=\"blank\">b</div></body></html>".into(),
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
        let home = server.url("/");
        let token = StorageKey::local("w2t_token");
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
            },
        );
        let options = Options::new()
            .timeout(Duration::from_secs(60))
            .profile_dir(&profile)
            .headless_mock_keychain();

        let captured = runtime
            .block_on(run(&spec, &options, |line| eprintln!("progress: {line}")))
            .unwrap();
        eprintln!("captured: {captured:?}");
        assert_eq!(captured.cookies.len(), 1);
        assert_eq!(captured.cookies[0].name, "w2t_sid");
        assert_eq!(captured.cookies[0].value, SECRET_COOKIE);
        assert_eq!(captured.cookies[0].expires, None, "session cookie");
        assert_eq!(captured.storage_value(&token), Some(SECRET_TOKEN));
        assert!(captured.profile_cleared);

        // Chrome is closed: reopen the same profile on a page that sets
        // nothing. The cookie is gone...
        let blank = server.url("/blank");
        let again = SignIn::new(
            "w2t-test",
            blank.clone(),
            SignedIn::new().page_past_sign_in("127.0.0.1", &["/login"], "#blank"),
            Capture {
                cookie_urls: vec![blank.clone()],
                storage: vec![],
            },
        );
        let second = runtime.block_on(run(&again, &options, |_| {})).unwrap();
        assert!(second.cookies.is_empty(), "cookie survived in the profile");

        // ...and so is the storage key.
        let key_gone = SignIn::new(
            "w2t-test",
            blank,
            SignedIn::new().storage_key(token),
            Capture {
                cookie_urls: vec![],
                storage: vec![StorageKey::local("w2t_token")],
            },
        );
        let quick = Options::new()
            .timeout(Duration::from_secs(3))
            .profile_dir(&profile)
            .headless_mock_keychain();
        let err = runtime
            .block_on(run(&key_gone, &quick, |_| {}))
            .unwrap_err();
        assert!(
            err.to_string().contains("timed out"),
            "the key was still set: {err}"
        );

        // What is left on disk, for the report: Chrome encrypts cookie values
        // and the HTTP cache keeps page bodies (this test's page embeds the token).
        let cookie_files = files_containing(&profile, SECRET_COOKIE);
        let token_files = files_containing(&profile, SECRET_TOKEN);
        eprintln!("profile files holding the cookie value: {cookie_files}");
        eprintln!("profile files holding the token value: {token_files}");
        let _ = std::fs::remove_dir_all(profile.parent().unwrap_or(&profile));
    }
}
