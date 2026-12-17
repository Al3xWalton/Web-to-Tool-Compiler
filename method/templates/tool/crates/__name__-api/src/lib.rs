//! The client for __App__: the part of the tool that is specific to the app.
//!
//! The session type, one HTTP client, the sign-in the CLI's `auth login`
//! runs, and the one list of MCP tools that `mcp install` prints and the
//! server must serve. Cookies reach the app only through the kit's
//! `cookie_header`, and no error ever holds one.

mod client;
mod login;

use serde::{Deserialize, Serialize};
use w2t_kit::install::McpTool;
use w2t_kit::session::Cookie;

pub use client::{Client, Whoami};
pub use login::sign_in;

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

/// What `auth login` stores: who signed in, the captured cookies and when
/// the session runs out, so `auth status` can say.
#[derive(Debug, Serialize, Deserialize)]
pub struct Session {
    /// The display name the app gave; `None` if the app has no read that
    /// says who is signed in.
    #[serde(default)]
    pub user: Option<String>,
    /// The app's cookies, sent only through `cookie_header`.
    pub cookies: Vec<Cookie>,
    /// When the session ends, as Unix seconds; `None` if not known.
    #[serde(default)]
    pub expires_at: Option<i64>,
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
        }
    }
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
