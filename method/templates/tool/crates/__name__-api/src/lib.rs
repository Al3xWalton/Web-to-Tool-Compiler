//! The client for __App__: the part of the tool that is specific to the app.
//!
//! The session type, one HTTP client, the sign-in the CLI's `auth login`
//! runs, and the one list of MCP tools that `mcp install` prints and the
//! server must serve. Cookies reach the app only through the kit's
//! `cookie_header`, a bearer token only through [`Auth::Bearer`], and no
//! error ever holds either.

mod client;
mod login;
mod token;

#[cfg(test)]
mod test_support;

use serde::{Deserialize, Serialize};
use w2t_kit::error::Result;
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
/// Where the app is, unless the `<NAME>_URL` variable (see [`base_url`]) says otherwise.
pub const DEFAULT_URL: &str = "__url__";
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

/// Where and how to renew this app's token. Read at run time from the app's
/// public settings, never typed in. A cookie app never calls it.
async fn refresh_spec(client: &Client) -> Result<RefreshSpec> {
    // TOKEN APP: the settings URL, the dotted paths of the sign-in
    // library's authority and client id (the index's value sources), the
    // scope the token was issued for, and the app's own origin.
    let settings = format!("{}/settings.json", base_url());
    let authority = read_setting(client, &settings, "auth.authority").await?;
    Ok(RefreshSpec {
        token_endpoint: format!("{}/oauth2/v2.0/token", authority.trim_end_matches('/')),
        client_id: read_setting(client, &settings, "auth.clientId").await?,
        scope: "TOKEN-APP-scope offline_access".into(),
        origin: Some(base_url()),
    })
}

/// The saved session. A token app's access token is renewed first if it has
/// under 5 minutes left, and the renewed session is saved back: the provider
/// may have rotated the refresh token, and the old one then no longer works.
/// Callers that renew run one at a time (the MCP server's lock).
///
/// # Errors
/// [`w2t_kit::error::Error::SessionExpired`] with no session or once renewal
/// has ended, and the errors of [`refresh`].
pub async fn load_session(store: &SessionStore, client: &Client) -> Result<Session> {
    let mut session: Session = store.load()?;
    if session
        .token
        .as_ref()
        .is_some_and(|t| needs_refresh(t, now_unix()))
    {
        let spec = refresh_spec(client).await?;
        session.renew(client, &spec).await?;
        store.save(&session)?;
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
    //     let origin = base_url();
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
    // (import `w2t_kit::signin::StorageMatch`; use the same matches in login.rs)
    Ok(Session::new(user, captured.cookies.clone()))
}

/// The app's base URL: the `<NAME>_URL` variable (the tool's name in capitals,
/// `-` as `_`), else [`DEFAULT_URL`].
#[must_use]
pub fn base_url() -> String {
    let var = format!("{}_URL", TOOL.to_uppercase().replace('-', "_"));
    std::env::var(var)
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| DEFAULT_URL.to_owned())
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
