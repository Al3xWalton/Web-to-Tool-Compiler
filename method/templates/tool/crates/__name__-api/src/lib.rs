//! The client for __App__: the part of the tool that is specific to the app.
//!
//! The session type, one HTTP client, the sign-in the CLI's `auth login`
//! runs, and the one list of MCP tools that `mcp install` prints and the
//! server must serve. Cookies reach the app only through the kit's
//! `cookie_header`, a bearer token only through [`Auth::Bearer`], and no
//! error ever holds either.

mod client;
pub mod json;
mod login;
mod token;

#[cfg(test)]
mod test_support;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use w2t_kit::error::{Error, Result};
use w2t_kit::install::McpTool;
use w2t_kit::session::{Cookie, SessionStore};
use w2t_kit::signin::Captured;

pub use client::{Auth, Client, SettingHeader, Whoami};
pub use login::sign_in;
pub use token::{
    RefreshSpec, TokenLayout, TokenSession, needs_refresh, now_unix, read_setting, refresh,
    storage_field,
};

/// The tool's name: the key-store service, and the command `auth login` is run as.
pub const TOOL: &str = "__name__";
/// The app's display name.
pub const APP: &str = "__App__";
/// Where the app is (it may have a path, such as `https://app.example.com/Section`),
/// unless the `<NAME>_URL` variable (see [`base_url`]) says otherwise. Its
/// origin ([`app_origin`]) owns the browser storage and the settings JSON.
pub const DEFAULT_URL: &str = "__url__";
/// The origin the API is on, if it is not the app's. `None` means the app's
/// origin. Reads, the bearer token and the setting headers go only here.
/// With `<NAME>_URL` set (a test's fake app) the constant is ignored, so a
/// test never reaches the real API; `<NAME>_API_URL` overrides it too.
// TOKEN APP: if the API is on another origin than the app, give it, e.g.
// `Some("https://api.example.com")` (a path such as `/v2` is allowed).
pub const API_URL: Option<&str> = None;
/// The identity provider's host, the only one a refresh token is ever sent
/// to. It is fixed here, never read from the app's settings or an override.
// TOKEN APP: the host of the token endpoint the index saw (its "Other
// origins" list, or the authority in the settings), e.g.
// `login.example.com`. A cookie app never uses it.
pub const TOKEN_HOST: &str = "login.example.com";
/// The guide, for `usage`, the server's instructions and the CLI's help.
pub const GUIDE: &str = include_str!("../guide.md");
/// What `UPDATE.md` says, built in as the steps `update` shows.
// The tool has no remote, so `update --apply` cannot work: these are the
// steps from UPDATE.md. With a remote, see method/handover.md.
pub const UPDATE_STEPS: &str = "1. Copy the new version of the folder over the folder the tool was built from, which stays on branch `main`.\n2. Run `make install` there.\n3. Reconnect the MCP server in your agent.";

/// Every MCP tool the server offers. All of them only read. `mcp install`
/// prints this list, and the server's own tests check that it serves exactly
/// these. Add a tool here when you add it to the server.
pub const READ_TOOLS: [&str; 4] = ["usage", "auth_status", "update", "whoami"];

/// [`READ_TOOLS`] as `mcp install` wants them.
#[must_use]
pub fn mcp_tools() -> Vec<McpTool> {
    READ_TOOLS.iter().map(|t| McpTool::new(t, true)).collect()
}

/// What `auth login` stores: who signed in, the captured cookies (or, for a
/// token app, the tokens) and when the session runs out, so `auth status` can say.
#[derive(Debug, Serialize, Deserialize)]
pub struct Session {
    /// The display name the app gave; `None` if the app has no read that
    /// says who is signed in.
    #[serde(default)]
    pub user: Option<String>,
    /// The app's cookies, sent only through `cookie_header`.
    pub cookies: Vec<Cookie>,
    /// When the session ends, as Unix seconds; `None` if not known. For a
    /// token app it is when renewal ends, the token's `refresh_expires_at`.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// A token app's tokens, renewed by [`load_session`]; `None` for a cookie app.
    #[serde(default)]
    pub token: Option<TokenSession>,
}

impl Session {
    /// A new session. It ends when the first of its cookies does.
    #[must_use]
    pub fn new(user: Option<String>, cookies: Vec<Cookie>) -> Self {
        // Cookies with no expiry (browser-session cookies) leave this `None`,
        // and `auth status` says the end is not known. FILL: if the app's
        // sessions have a fixed length, set `expires_at` to login time plus
        // that length instead; otherwise delete this comment.
        let expires_at = cookies
            .iter()
            .filter_map(|c| c.expires)
            .reduce(f64::min)
            .map(|e| e as i64);
        Self {
            user,
            cookies,
            expires_at,
            token: None,
        }
    }

    /// A token app's session: no cookies, and it ends when renewal does.
    #[must_use]
    pub fn with_token(user: Option<String>, token: TokenSession) -> Self {
        Self {
            user,
            cookies: Vec::new(),
            expires_at: token.refresh_expires_at,
            token: Some(token),
        }
    }

    /// What a request sends: the bearer token if the session has one, else the cookies.
    #[must_use]
    pub fn auth(&self) -> Auth<'_> {
        match &self.token {
            Some(t) => Auth::Bearer(&t.access_token),
            None => Auth::Cookies(&self.cookies),
        }
    }

    /// Swaps the access token for a new one using the refresh token, and
    /// updates when the session ends.
    ///
    /// # Errors
    /// As [`refresh`]; a session with no token is [`w2t_kit::error::Error::SessionExpired`].
    pub async fn renew(&mut self, client: &Client, spec: &RefreshSpec) -> Result<()> {
        let old = self
            .token
            .as_ref()
            .ok_or(w2t_kit::error::Error::SessionExpired)?;
        let new = refresh(client, spec, old).await?;
        self.expires_at = new.refresh_expires_at;
        self.token = Some(new);
        Ok(())
    }
}

/// Where and how to renew this app's token. The client id and the tenant
/// path come from the app's public settings at run time, never typed in; the
/// host is [`TOKEN_HOST`] and nothing else. A cookie app never calls it.
async fn refresh_spec(client: &Client) -> Result<RefreshSpec> {
    let app = app_origin()?;
    // TOKEN APP: the settings URL, the dotted paths of the sign-in
    // library's authority and client id (the index's value sources), the
    // scope the token was issued for, and the app's own origin.
    let settings = format!("{app}/settings.json");
    let authority = read_setting(client, &settings, "auth.authority").await?;
    Ok(RefreshSpec {
        token_endpoint: token_endpoint(&authority)?,
        client_id: read_setting(client, &settings, "auth.clientId").await?,
        scope: "TOKEN-APP-scope offline_access".into(),
        origin: Some(app),
    })
}

/// The token endpoint for an `authority` read from the settings: only its path
/// (a tenant, say) is used, on [`TOKEN_HOST`]. The host the settings name is
/// ignored, so a changed settings file cannot move the refresh token.
fn token_endpoint(authority: &str) -> Result<String> {
    let bad = || Error::Decode {
        what: "the settings".into(),
        detail: "the authority is not a usable address".into(),
    };
    let url = reqwest::Url::parse(authority).map_err(|_| bad())?;
    let segments: Vec<&str> = url
        .path_segments()
        .map(|p| p.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let plain = |s: &&str| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            && *s != "."
            && *s != ".."
    };
    if !segments.iter().all(plain) {
        return Err(bad());
    }
    let tenant: String = segments.iter().map(|s| format!("/{s}")).collect();
    Ok(format!("https://{TOKEN_HOST}{tenant}/oauth2/v2.0/token"))
}

/// The folder for the tool's own lock file: the parent of the Chrome profile
/// folder, `<data>/<tool>/`, created owner-only.
fn lock_dir() -> Result<PathBuf> {
    let profile = w2t_kit::signin::default_profile_dir(TOOL)?;
    let dir = profile
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::Input("There is no folder for the tool's lock file".into()))?;
    create_private_dir(&dir)?;
    Ok(dir)
}

fn create_private_dir(dir: &Path) -> Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })
}

/// How long a renewal waits for another process's renewal to finish.
const LOCK_WAIT: Duration = Duration::from_secs(60);

/// An exclusive advisory lock on `dir/session.lock`, released on drop (and
/// by the system if the process dies).
struct RenewLock(std::fs::File);

impl RenewLock {
    async fn take(dir: &Path) -> Result<Self> {
        let path = dir.join("session.lock");
        let io = |source| Error::Io {
            path: path.clone(),
            source,
        };
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&path).map_err(io)?;
        let started = Instant::now();
        // `try_lock` and a short sleep, so waiting never blocks the runtime.
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if started.elapsed() > LOCK_WAIT {
                        return Err(Error::Http(
                            "Another copy of the tool is renewing the sign-in and did not \
                             finish. Try again in a minute"
                                .into(),
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(io(e)),
            }
        }
    }
}

impl Drop for RenewLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// The saved session. A token app's access token is renewed first if it has
/// under 5 minutes left, and the renewed session is saved back: the provider
/// may have rotated the refresh token, and the old one then no longer works.
/// The CLI and the MCP server are separate processes, so the load, renewal and
/// save run under a lock file in the tool's data folder, and the session is
/// loaded again once the lock is held: the other process may have renewed it.
///
/// # Errors
/// [`w2t_kit::error::Error::SessionExpired`] with no session or once renewal
/// has ended, and the errors of [`refresh`].
pub async fn load_session(store: &SessionStore, client: &Client) -> Result<Session> {
    let session: Session = store.load()?;
    if !renewal_due(&session) {
        return Ok(session);
    }
    load_session_in(store, client, &lock_dir()?, refresh_spec).await
}

fn renewal_due(session: &Session) -> bool {
    session
        .token
        .as_ref()
        .is_some_and(|t| needs_refresh(t, now_unix()))
}

/// [`load_session`] with the lock folder and the way to find the
/// [`RefreshSpec`] given, so a test can run it against a fake endpoint.
async fn load_session_in<'a, F, Fut>(
    store: &SessionStore,
    client: &'a Client,
    dir: &Path,
    spec: F,
) -> Result<Session>
where
    F: FnOnce(&'a Client) -> Fut,
    Fut: std::future::Future<Output = Result<RefreshSpec>>,
{
    let _lock = RenewLock::take(dir).await?;
    let mut session: Session = store.load()?;
    if !renewal_due(&session) {
        return Ok(session);
    }
    let spec = spec(client).await?;
    session.renew(client, &spec).await?;
    // The provider may have rotated the refresh token: the old one is now
    // dead, so a failed save is tried once more, then reported.
    if store.save(&session).is_err() && store.save(&session).is_err() {
        return Err(Error::SignIn {
            reason: "The sign-in was renewed but could not be saved".into(),
            next: format!(
                "Run `{TOOL} auth login` again: the old session may no longer work. \
                 Check that the key store is unlocked and writable."
            ),
        });
    }
    Ok(session)
}

/// The session a finished sign-in captured; `auth login` saves it, after it
/// adds the user's name.
///
/// # Errors
/// [`w2t_kit::error::Error::SignIn`] if a token app's entries are missing.
pub fn session_from_capture(captured: &Captured, user: Option<String>) -> Result<Session> {
    // TOKEN APP: replace the line below with the tokens, and say where
    // the fields are from the index's Browser storage section:
    //
    //     let origin = app_origin()?;
    //     let layout = TokenLayout {
    //         access: StorageMatch::session(&origin, &["-accesstoken-"]),
    //         access_secret: "secret",
    //         access_expiry: "expiresOn",
    //         refresh: StorageMatch::session(&origin, &["-refreshtoken-"]),
    //         refresh_secret: "secret",
    //         refresh_expiry: None,
    //         refresh_lifetime_secs: Some(86_400),
    //     };
    //     let token = TokenSession::from_captured(captured, &layout, now_unix())?;
    //     Ok(Session::with_token(user, token))
    //
    // A name from the account entry: `storage_field` with a
    // `StorageMatch::<area>(&origin, &[..]).excluding(&["-accesstoken-", ..])`
    // (method/build.md).
    //
    // (import `w2t_kit::signin::StorageMatch`; use the same matches in login.rs)
    Ok(Session::new(user, captured.cookies.clone()))
}

/// The app's URL (it may have a path): the `<NAME>_URL` variable (the tool's
/// name in capitals, `-` as `_`), else [`DEFAULT_URL`].
#[must_use]
pub fn base_url() -> String {
    env_url("URL").unwrap_or_else(|| DEFAULT_URL.to_owned())
}

fn env_url(suffix: &str) -> Option<String> {
    let var = format!("{}_{suffix}", TOOL.to_uppercase().replace('-', "_"));
    std::env::var(var).ok().filter(|u| !u.is_empty())
}

/// The origin of [`base_url`]: scheme, host and port, no path. Browser storage
/// and the settings JSON belong to it.
///
/// # Errors
/// [`Error::Input`] if the URL is not https (or http on 127.0.0.1).
pub fn app_origin() -> Result<String> {
    client::origin_of(&base_url())
}

/// Where reads go: see [`API_URL`].
///
/// # Errors
/// [`Error::Input`] if the chosen URL is not https (or http on 127.0.0.1).
pub fn api_base() -> Result<String> {
    pick_api_base(env_url("API_URL"), env_url("URL"), API_URL, DEFAULT_URL)
}

/// [`api_base`]'s rule, apart from the environment so tests need none: the
/// API override; else, if the app's URL was overridden, that origin (never the
/// constant, so a fake app is never bypassed); else the constant; else the
/// app's own origin.
fn pick_api_base(
    api_env: Option<String>,
    app_env: Option<String>,
    api_default: Option<&str>,
    app_default: &str,
) -> Result<String> {
    if let Some(api) = api_env {
        return Ok(api);
    }
    if let Some(app) = app_env {
        return client::origin_of(&app);
    }
    match api_default {
        Some(api) => Ok(api.to_owned()),
        None => client::origin_of(app_default),
    }
}

/// The client every read uses: reads go to [`api_base`], settings come only
/// from [`app_origin`].
///
/// # Errors
/// [`Error::Input`] if either address is not https (or http on 127.0.0.1).
pub fn connect() -> Result<Client> {
    let client = Client::new(&api_base()?)?.with_app(&base_url())?;
    // TOKEN APP: the headers the API wants besides the token, each read from
    // the public settings JSON (on the app's origin) at run time, e.g.
    //
    //     Ok(client.with_setting_header(SettingHeader {
    //         header: "x-gateway-key",
    //         url: format!("{}/settings.json", app_origin()?),
    //         path: "api.gatewayKey",
    //     }))
    //
    // A cookie app has none.
    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(expires: Option<f64>) -> Cookie {
        Cookie {
            name: "sid".into(),
            value: "secret".into(),
            domain: "127.0.0.1".into(),
            path: "/".into(),
            secure: false,
            expires,
        }
    }

    #[test]
    fn a_session_ends_with_its_first_cookie() {
        let s = Session::new(None, vec![cookie(Some(2000.0)), cookie(Some(1000.5))]);
        assert_eq!(s.expires_at, Some(1000));
        assert_eq!(Session::new(None, vec![cookie(None)]).expires_at, None);
    }

    #[test]
    fn a_cookie_session_has_no_token_and_sends_cookies() {
        let s = Session::new(None, vec![cookie(None)]);
        assert!(s.token.is_none());
        assert!(matches!(s.auth(), Auth::Cookies(c) if c.len() == 1));
    }

    fn token(refresh_end: Option<i64>) -> TokenSession {
        TokenSession {
            access_token: "old-access-secret".into(),
            expires_at: 10,
            refresh_token: "old-refresh-secret".into(),
            refresh_expires_at: refresh_end,
        }
    }

    #[test]
    fn a_token_session_sends_the_token_and_ends_with_renewal() {
        let s = Session::with_token(None, token(Some(99)));
        assert!(matches!(s.auth(), Auth::Bearer("old-access-secret")));
        assert_eq!(s.expires_at, Some(99));
        let shown = format!("{s:?}");
        assert!(!shown.contains("secret"), "{shown}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_renewed_session_keeps_the_new_end_and_survives_the_store() {
        use crate::test_support::{app, json};
        let body = r#"{"access_token":"new-access-secret","expires_in":3600,"refresh_token":"new-refresh-secret","refresh_token_expires_in":7200}"#;
        let (url, _) = app(move |_, _, _| json("200 OK", "", body))
            .await
            .expect("endpoint");
        let spec = RefreshSpec {
            token_endpoint: format!("{url}/token"),
            client_id: "c".into(),
            scope: "s".into(),
            origin: None,
        };
        let client = Client::new(&url).expect("client");
        let mut s = Session::with_token(Some("Sam".into()), token(Some(now_unix() + 60)));
        s.renew(&client, &spec).await.expect("renewed");
        let now = now_unix();
        assert!(
            s.expires_at.is_some_and(|e| e > now + 7000),
            "{:?}",
            s.expires_at
        );
        let dir = std::env::temp_dir().join(format!("w2t-api-session-{}", std::process::id()));
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .expect("a private folder");
        }
        let store = SessionStore::test_store("t", &dir);
        store.save(&s).expect("saved");
        let back: Session = store.load().expect("loaded");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(back.user.as_deref(), Some("Sam"));
        assert!(matches!(back.auth(), Auth::Bearer("new-access-secret")));
        assert!(
            Session::new(None, vec![])
                .renew(&client, &spec)
                .await
                .is_err()
        );
    }

    #[test]
    fn the_token_endpoint_takes_only_a_path_from_the_settings() {
        assert_eq!(
            token_endpoint("https://evil.example.net/tenant-1/").expect("ok"),
            format!("https://{TOKEN_HOST}/tenant-1/oauth2/v2.0/token")
        );
        assert_eq!(
            token_endpoint("https://anything.example.net").expect("ok"),
            format!("https://{TOKEN_HOST}/oauth2/v2.0/token")
        );
        for bad in [
            "nonsense",
            "https://x.example.net/a%2f..%2fb",
            "https://x.example.net/../x",
            "https://x.example.net/a b",
            "https://x.example.net/a?b=c@evil.example.net",
        ] {
            let got = token_endpoint(bad);
            assert!(
                got.as_ref()
                    .map_or(true, |u| u.starts_with(&format!("https://{TOKEN_HOST}/"))
                        && !u.contains('?')
                        && !u.contains('@')),
                "{bad}: {got:?}"
            );
        }
        assert!(token_endpoint("https://x.example.net/a b").is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn two_renewals_at_once_make_one_grant() {
        use crate::test_support::{app, json};
        let body = r#"{"access_token":"new-access-secret","expires_in":3600,"refresh_token":"new-refresh-secret","refresh_token_expires_in":7200}"#;
        let (url, seen) = app(move |_, _, _| json("200 OK", "", body))
            .await
            .expect("endpoint");
        let dir = std::env::temp_dir().join(format!("w2t-api-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        create_private_dir(&dir).expect("a private folder");
        let store = SessionStore::test_store("t", &dir);
        let mut old = Session::with_token(Some("Sam".into()), token(Some(now_unix() + 9000)));
        old.token.as_mut().expect("token").expires_at = now_unix() - 10;
        store.save(&old).expect("saved");
        let client = Client::new(&url).expect("client");
        let make_spec = |_: &Client| {
            let endpoint = format!("{url}/token");
            async move {
                Ok(RefreshSpec {
                    token_endpoint: endpoint,
                    client_id: "c".into(),
                    scope: "s".into(),
                    origin: None,
                })
            }
        };
        let (a, b) = tokio::join!(
            load_session_in(&store, &client, &dir, make_spec),
            load_session_in(&store, &client, &dir, make_spec),
        );
        let (a, b) = (a.expect("first"), b.expect("second"));
        let grants = seen.lock().expect("lock").len();
        let saved: Session = store.load().expect("loaded");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(grants, 1, "exactly one renewal");
        assert!(matches!(a.auth(), Auth::Bearer("new-access-secret")));
        assert!(matches!(b.auth(), Auth::Bearer("new-access-secret")));
        assert!(matches!(saved.auth(), Auth::Bearer("new-access-secret")));
        assert_eq!(
            saved.token.map(|t| t.refresh_token).as_deref(),
            Some("new-refresh-secret")
        );
    }

    #[test]
    fn the_api_base_defaults_to_the_app_origin_and_drops_its_path() {
        let app = "https://app.example.com/Section";
        assert_eq!(
            pick_api_base(None, None, None, app).expect("ok"),
            "https://app.example.com"
        );
        assert_eq!(
            pick_api_base(None, None, Some("https://api.example.com/v2"), app).expect("ok"),
            "https://api.example.com/v2"
        );
        assert!(pick_api_base(None, None, None, "http://app.example.com").is_err());
    }

    #[test]
    fn a_test_override_of_the_app_never_reaches_the_api_constant() {
        let fake = Some("http://127.0.0.1:5/Section".to_owned());
        let real = Some("https://api.example.com");
        assert_eq!(
            pick_api_base(None, fake, real, "https://app.example.com").expect("ok"),
            "http://127.0.0.1:5"
        );
        let api = Some("http://127.0.0.1:6".to_owned());
        assert_eq!(
            pick_api_base(api, None, real, "https://app.example.com").expect("ok"),
            "http://127.0.0.1:6"
        );
    }

    #[test]
    fn a_session_may_have_no_name() {
        let stored = r#"{"cookies":[],"expires_at":null}"#;
        let s: Session = serde_json::from_str(stored).expect("a session with no user");
        assert_eq!(s.user, None);
    }

    #[test]
    fn the_tool_list_matches_what_install_prints() {
        let names: Vec<_> = mcp_tools().into_iter().map(|t| t.name).collect();
        assert_eq!(names, READ_TOOLS);
        assert!(mcp_tools().iter().all(|t| t.read_only));
    }
}
