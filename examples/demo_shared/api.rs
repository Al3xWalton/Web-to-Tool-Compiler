//! The demo app's client: what a built tool keeps in its `<name>-api` crate.
//!
//! One `reqwest` client, the session type, and the three reads. Cookies reach
//! the app only through [`cookie_header`]; no error ever holds one.

// `demo` and `demo-mcp` each use only part of this file.
#![allow(dead_code)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rmcp::schemars;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use w2t_kit::build::BuildInfo;
use w2t_kit::error::{Error, Result};
use w2t_kit::session::{Cookie, cookie_header};

/// The tool's name: the key-store service, and what `auth login` is run as.
pub const TOOL: &str = "demo";
/// The guide, for `usage`, the server's instructions and the CLI's help.
pub const GUIDE: &str = include_str!("guide.md");
/// Where the app is unless `DEMO_URL` says otherwise.
pub const DEFAULT_URL: &str = "http://127.0.0.1:8765";
/// The cookie that proves a sign-in.
pub const COOKIE_NAME: &str = "demo_sid";

/// The MCP tools the server offers, all read-only. `mcp install` lists them.
pub const READ_TOOLS: [&str; 5] = ["notes", "note", "auth_status", "update", "usage"];

/// The build. This crate has no `build.rs`, so the commit is empty and
/// `--version` shows only the version; a real tool's `build.rs` calls
/// `w2t_kit::build::stamp()` to fill it in.
pub static BUILD: BuildInfo = w2t_kit::build_info!();

/// What a real tool's UPDATE.md says, built in as the steps `update` shows.
pub const UPDATE_STEPS: &str =
    "1. Run `demo update --apply` in a terminal.\n2. Reconnect the MCP server in your agent.";

/// What `auth login` stores: who signed in, and the captured cookies.
#[derive(Debug, Serialize, Deserialize)]
pub struct DemoSession {
    /// The display name the app gave.
    pub user: String,
    /// The app's cookies, sent only through `cookie_header`.
    pub cookies: Vec<Cookie>,
}

/// A note. Its title and body are third-party text.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Note {
    /// The note's id.
    pub id: u32,
    /// Its title.
    pub title: String,
    /// Its text.
    pub body: String,
}

/// What the notes list returns.
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Notes {
    /// Every note.
    pub notes: Vec<Note>,
}

#[derive(Deserialize)]
struct Me {
    name: String,
}

/// The app's base URL: `DEMO_URL`, else [`DEFAULT_URL`].
#[must_use]
pub fn base_url() -> String {
    std::env::var("DEMO_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| DEFAULT_URL.to_owned())
}

/// The client for one app URL.
pub struct Client {
    base: String,
    http: reqwest::Client,
}

impl Client {
    /// A client for the app at `base`, with no cookie jar of its own.
    ///
    /// # Errors
    /// [`Error::Http`] if the HTTP client cannot be built.
    pub fn new(base: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| Error::Http(e.without_url().to_string()))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            http,
        })
    }

    /// The name the app shows for the signed-in user.
    ///
    /// # Errors
    /// [`Error::SessionExpired`] on a 401, or any other [`Error`] a read can fail with.
    pub async fn me(&self, cookies: &[Cookie]) -> Result<String> {
        let me: Me = self.get("/api/me", cookies).await?;
        Ok(me.name)
    }

    /// Every note.
    ///
    /// # Errors
    /// As [`Client::me`].
    pub async fn notes(&self, cookies: &[Cookie]) -> Result<Notes> {
        let notes: Vec<Note> = self.get("/api/notes", cookies).await?;
        Ok(Notes { notes })
    }

    /// One note.
    ///
    /// # Errors
    /// [`Error::Input`] if there is no note with this id; otherwise as [`Client::me`].
    pub async fn note(&self, cookies: &[Cookie], id: u32) -> Result<Note> {
        self.get(&format!("/api/notes/{id}"), cookies).await
    }

    async fn get<T: DeserializeOwned>(&self, path: &str, cookies: &[Cookie]) -> Result<T> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let header = cookie_header(cookies, &self.base, now).ok_or(Error::SessionExpired)?;
        let url = format!("{}{path}", self.base);
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::COOKIE, header)
            .send()
            .await
            .map_err(|e| Error::Http(e.without_url().to_string()))?;
        match response.status().as_u16() {
            200 => {}
            401 => return Err(Error::SessionExpired),
            // No redirects are followed, and a redirect on an API call almost
            // always goes to sign-in: the session has lapsed.
            301 | 302 | 303 | 307 | 308 => return Err(Error::SessionExpired),
            404 => {
                return Err(Error::Input(
                    "There is no note with that id. List the notes to see the real ids".into(),
                ));
            }
            other => return Err(Error::Http(format!("The app answered with status {other}"))),
        }
        response.json().await.map_err(|_| Error::Decode {
            what: path.to_owned(),
            detail: "the answer was not the expected JSON".into(),
        })
    }
}
