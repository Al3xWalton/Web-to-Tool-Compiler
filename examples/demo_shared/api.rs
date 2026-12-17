//! The demo app's client: what a built tool keeps in its `<name>-api` crate.
//!
//! One `reqwest` client, the session type, and the three reads. Cookies reach
//! the app only through [`cookie_header`]; no error ever holds one.

// `demo` and `demo-mcp` each use only part of this file.
#![allow(dead_code)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{ACCEPT, CONTENT_TYPE, COOKIE, HeaderValue, LINK, RETRY_AFTER, SERVER};
use rmcp::schemars;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use w2t_kit::build::BuildInfo;
use w2t_kit::error::{Error, Result};
use w2t_kit::session::{Cookie, cookie_header};

/// Sent on every request. reqwest sends none of its own, and some apps' edges
/// answer 403 to a request without one.
const USER_AGENT: &str = concat!("demo/", env!("CARGO_PKG_VERSION"));
/// Tries per GET, the first included, when the app says 429 or 503.
const MAX_ATTEMPTS: u32 = 3;
/// The longest `Retry-After` the tool waits for.
const RETRY_AFTER_CAP: Duration = Duration::from_secs(30);
/// The most pages `get_list` reads. A longer list is an error, not a cut-off.
const MAX_PAGES: usize = 50;
/// How much of a refusal's body is read to describe it.
const REFUSAL_BODY_LIMIT: usize = 16 * 1024;
/// The longest any one fact in a refusal's reason may be.
const FACT_LIMIT: usize = 60;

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
    /// A client for the app at `base`, with no cookie jar of its own and no
    /// redirects followed (a redirect to a sign-in page means the session lapsed).
    /// It sends `User-Agent: __name__/<version>` and `Accept: application/json`.
    ///
    /// # Errors
    /// [`Error::Http`] if the HTTP client cannot be built.
    pub fn new(base: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(
                [(ACCEPT, HeaderValue::from_static("application/json"))]
                    .into_iter()
                    .collect(),
            )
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
    /// [`Error::SessionExpired`] on a 401 or redirect, [`Error::Refused`] on a 403,
    /// or any other [`Error`] a read can fail with.
    pub async fn me(&self, cookies: &[Cookie]) -> Result<String> {
        let me: Me = self.get("/api/me", cookies).await?;
        Ok(me.name)
    }

    /// Every note. The app answers one list, so this uses `get`; an app that
    /// pages its lists would use `get_list`.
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

    /// One GET with the session's cookies; the answer decoded as `T`.
    ///
    /// Use this for a read that answers one JSON value: an object, or a list
    /// the app never splits into pages. Use [`Client::get_list`] for a list it
    /// pages with `Link: rel="next"`.
    ///
    /// # Errors
    /// As [`Client::me`].
    pub async fn get<T: DeserializeOwned>(&self, path: &str, cookies: &[Cookie]) -> Result<T> {
        let response = self.fetch(&format!("{}{path}", self.base), cookies).await?;
        decode(response, path).await
    }

    /// A paged list: GETs `path`, then follows each `Link: rel="next"` and joins
    /// the pages' items. A next link is followed only if its origin (scheme,
    /// host and port) is exactly the base URL's, so the cookies never go
    /// anywhere else; any other link ends the list.
    ///
    /// Use this for every read whose answer is a JSON array the app pages with
    /// a `Link` header.
    ///
    /// # Errors
    /// As [`Client::me`]; also [`Error::Http`] if the list has more than
    /// 50 pages, which the tool will not silently cut short.
    pub async fn get_list<T: DeserializeOwned>(
        &self,
        path: &str,
        cookies: &[Cookie],
    ) -> Result<Vec<T>> {
        let base_url = reqwest::Url::parse(&self.base)
            .map_err(|_| Error::Input("The app's base URL is not a valid URL".into()))?;
        let mut url = format!("{}{path}", self.base);
        let mut items = Vec::new();
        for page in 1..=MAX_PAGES {
            let response = self.fetch(&url, cookies).await?;
            let next = next_link(&response, &base_url);
            items.extend(decode::<Vec<T>>(response, path).await?);
            match next {
                None => return Ok(items),
                Some(_) if page == MAX_PAGES => break,
                Some(next) => url = next,
            }
        }
        Err(Error::Http(format!(
            "The list is longer than this tool reads ({MAX_PAGES} pages). \
             Narrow the request (a course, a date range or a filter) and try again"
        )))
    }

    /// One GET of `url` with the session's cookies; the response if the app
    /// answered with success. On 429 or 503 it waits (the `Retry-After`
    /// seconds, at most 30, else 2 s then 4 s) and tries again, up to 3 tries.
    async fn fetch(&self, url: &str, cookies: &[Cookie]) -> Result<reqwest::Response> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let header = cookie_header(cookies, &self.base, now).ok_or(Error::SessionExpired)?;
        for attempt in 1..=MAX_ATTEMPTS {
            let response = self
                .http
                .get(url)
                .header(COOKIE, header.clone())
                .send()
                .await
                .map_err(|e| Error::Http(e.without_url().to_string()))?;
            let status = response.status().as_u16();
            if status != 429 && status != 503 {
                return check(response).await;
            }
            if attempt < MAX_ATTEMPTS {
                tokio::time::sleep(wait_before_retry(&response, attempt)).await;
            }
        }
        Err(Error::Http(
            "The app is busy: it kept answering 429 or 503. Wait a minute, then try again".into(),
        ))
    }
}

/// How long to wait before try `attempt + 1`: the `Retry-After` seconds (at
/// most [`RETRY_AFTER_CAP`]), else 2 s after the first try and 4 s after the second.
fn wait_before_retry(response: &reqwest::Response, attempt: u32) -> Duration {
    response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or_else(
            || Duration::from_secs(2 * u64::from(attempt)),
            |secs| Duration::from_secs(secs).min(RETRY_AFTER_CAP),
        )
}

/// Maps a response to the response itself (success) or the right [`Error`].
/// 401 and redirects (none is followed, and one almost always goes to sign-in)
/// mean the session lapsed. A 403 is a refusal, which signing in again does
/// not fix. A 404 is bad input.
async fn check(response: reqwest::Response) -> Result<reqwest::Response> {
    match response.status().as_u16() {
        200..=299 => Ok(response),
        401 | 301 | 302 | 303 | 307 | 308 => Err(Error::SessionExpired),
        403 => {
            let reason = refusal_reason(response).await;
            Err(Error::Refused {
                status: 403,
                reason,
            })
        }
        404 => Err(Error::Input(
            "There is no note with that id. List the notes to see the real ids".into(),
        )),
        other => Err(Error::Http(format!("The app answered with status {other}"))),
    }
}

/// Describes a refusal from facts about the response only: the status, the
/// content type, the `server` header, a short `status` or `error` word from a
/// JSON body, or an HTML page's title. Each part is ASCII and cut to
/// [`FACT_LIMIT`]. Never a cookie, a request header, the URL or the rest of the body.
async fn refusal_reason(mut response: reqwest::Response) -> String {
    let status = response.status().as_u16();
    let header_fact = |name| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(fact)
            .filter(|f| !f.is_empty())
    };
    let content_type = header_fact(CONTENT_TYPE).map(|c| match c.split_once(';') {
        Some((media, _)) => media.trim().to_owned(),
        None => c,
    });
    let server = header_fact(SERVER);
    let mut body = Vec::new();
    while body.len() < REFUSAL_BODY_LIMIT {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            _ => break,
        }
    }
    let body = String::from_utf8_lossy(&body);
    let detail = json_word(&body)
        .map(|w| format!("error {w}"))
        .or_else(|| html_title(&body).map(|t| format!("title {t}")));
    let mut parts = vec![format!("status {status}")];
    parts.extend(content_type.map(|c| format!("content-type {c}")));
    parts.extend(server.map(|s| format!("server {s}")));
    parts.extend(detail);
    parts.join("; ")
}

/// `s` as a short fact: ASCII printable characters only, trimmed, at most
/// [`FACT_LIMIT`] of them.
fn fact(s: &str) -> String {
    let kept: String = s
        .chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control())
        .take(FACT_LIMIT)
        .collect();
    kept.trim().to_owned()
}

/// The `status` or `error` string of a JSON object body, as a short fact.
fn json_word(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    ["status", "error"]
        .iter()
        .find_map(|key| value.get(key)?.as_str())
        .map(fact)
        .filter(|f| !f.is_empty())
}

/// The `<title>` of an HTML body, as a short fact.
fn html_title(body: &str) -> Option<String> {
    let lower = body.to_ascii_lowercase();
    let open = lower.find("<title")?;
    let start = open + lower[open..].find('>')? + 1;
    let end = start + lower[start..].find("</title")?;
    Some(fact(body.get(start..end)?)).filter(|f| !f.is_empty())
}

/// The URL of the response's `Link: rel="next"`, if it has one on the same
/// origin as `base`. A relative link is resolved against `base`; a link to
/// any other origin is treated as no link, so the session never leaves the app.
fn next_link(response: &reqwest::Response, base: &reqwest::Url) -> Option<String> {
    for value in response.headers().get_all(LINK) {
        let Ok(value) = value.to_str() else { continue };
        for part in value.split(',') {
            let Some((target, params)) = part
                .trim()
                .strip_prefix('<')
                .and_then(|rest| rest.split_once('>'))
            else {
                continue;
            };
            let is_next = params
                .split(';')
                .filter_map(|p| p.trim().strip_prefix("rel="))
                .any(|rel| rel.trim_matches('"').split(' ').any(|r| r == "next"));
            if !is_next {
                continue;
            }
            let url = base.join(target).ok()?;
            return (url.origin() == base.origin()).then(|| url.to_string());
        }
    }
    None
}

/// The response body decoded as `T`; anything else is a [`Error::Decode`].
async fn decode<T: DeserializeOwned>(response: reqwest::Response, path: &str) -> Result<T> {
    response.json().await.map_err(|_| Error::Decode {
        what: path.to_owned(),
        detail: "the answer was not the expected JSON".into(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// The requests an app has seen, each as its text up to the blank line.
    type Seen = Arc<Mutex<Vec<String>>>;

    /// A raw HTTP reply: `status`, extra header lines, and `body`.
    fn reply(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n{body}",
            body.len()
        )
    }

    /// A reply with a JSON body.
    fn json(status: &str, extra: &str, body: &str) -> String {
        reply(
            status,
            &format!("content-type: application/json\r\n{extra}"),
            body,
        )
    }

    /// An app on localhost. `answer(n, base, request)` gives the raw reply to
    /// the `n`th request (from 0); `base` is the app's own URL. It reads each
    /// request up to the blank line, not with one `read`, which can return
    /// half a request.
    async fn app<F>(answer: F) -> std::io::Result<(String, Seen)>
    where
        F: Fn(usize, &str, &str) -> String + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let seen = Seen::default();
        let (base, log) = (url.clone(), Arc::clone(&seen));
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (base, log, answer) = (base.clone(), Arc::clone(&log), Arc::clone(&answer));
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut buf = [0u8; 2048];
                    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => data.extend_from_slice(&buf[..n]),
                        }
                    }
                    let request = String::from_utf8_lossy(&data).into_owned();
                    let n = match log.lock() {
                        Ok(mut seen) => {
                            seen.push(request.clone());
                            seen.len() - 1
                        }
                        Err(_) => return,
                    };
                    let _ = socket
                        .write_all(answer(n, &base, &request).as_bytes())
                        .await;
                });
            }
        });
        Ok((url, seen))
    }

    fn cookies() -> Vec<Cookie> {
        vec![Cookie {
            name: "sid".into(),
            value: "secret-value".into(),
            domain: "127.0.0.1".into(),
            path: "/".into(),
            secure: false,
            expires: None,
        }]
    }

    /// An app that answers every request with `reply`.
    async fn always(reply: String) -> (Client, Seen) {
        let (url, seen) = app(move |_, _, _| reply.clone())
            .await
            .expect("the test app starts");
        (Client::new(&url).expect("client"), seen)
    }

    async fn me(status: &str, body: &str) -> Result<String> {
        let (client, _) = always(json(status, "", body)).await;
        client.me(&cookies()).await
    }

    fn count(seen: &Seen) -> usize {
        seen.lock().map(|s| s.len()).unwrap_or(0)
    }

    #[tokio::test]
    async fn a_good_answer_is_decoded() {
        let who = me("200 OK", r#"{"name":"Sam"}"#).await.expect("ok");
        assert_eq!(who, "Sam");
    }

    #[tokio::test]
    async fn every_request_sends_a_user_agent_and_accept() {
        let (client, seen) = always(json("200 OK", "", r#"{"name":"Sam"}"#)).await;
        client.me(&cookies()).await.expect("ok");
        let request = seen.lock().expect("lock")[0].to_ascii_lowercase();
        let agent = format!("user-agent: demo/{}", env!("CARGO_PKG_VERSION"));
        assert!(request.contains(&agent), "{request}");
        assert!(request.contains("accept: application/json"), "{request}");
    }

    #[tokio::test]
    async fn statuses_map_to_errors_without_a_cookie_value() {
        for (status, class) in [
            ("401 Unauthorized", "session_expired"),
            ("302 Found", "session_expired"),
            ("308 Permanent Redirect", "session_expired"),
            ("403 Forbidden", "refused"),
            ("404 Not Found", "input"),
            ("500 Server Error", "http"),
        ] {
            let err = me(status, "{}").await.expect_err(status);
            assert_eq!(err.class(), class, "{status}");
            let shown = format!("{err} {}", err.next("t"));
            assert!(!shown.contains("secret-value"), "{status}: {shown}");
        }
        let err = me("200 OK", "not json").await.expect_err("bad body");
        assert_eq!(err.class(), "decode");
    }

    #[tokio::test]
    async fn a_redirect_to_sign_in_is_an_expired_session() {
        let (client, _) = always(reply("302 Found", "location: /login\r\n", "")).await;
        let err = client.me(&cookies()).await.expect_err("redirect");
        assert_eq!(err.class(), "session_expired");
    }

    #[tokio::test]
    async fn a_403_is_refused_with_facts_and_no_cookie_value() {
        let page = "<html><head><TITLE>Access   Denied \u{2014} edge</TITLE></head>\
                    <body>secret-value</body></html>";
        let (client, _) = always(reply(
            "403 Forbidden",
            "content-type: text/html; charset=utf-8\r\nserver: testedge\r\nset-cookie: sid=secret-value\r\n",
            page,
        ))
        .await;
        let err = client.me(&cookies()).await.expect_err("refused");
        assert_eq!(err.class(), "refused");
        let shown = format!("{err} {}", err.next("t"));
        for fact in [
            "status 403",
            "content-type text/html",
            "server testedge",
            "title Access   Denied  edge",
        ] {
            assert!(shown.contains(fact), "{fact} missing from {shown}");
        }
        assert!(!shown.contains("secret-value"), "{shown}");
        assert!(!shown.contains("auth login"), "{shown}");
    }

    #[tokio::test]
    async fn a_403_with_json_gives_its_error_word_cut_short() {
        let long = "x".repeat(200);
        let body = format!(r#"{{"error":"{long}","other":"secret-value"}}"#);
        let err = me("403 Forbidden", &body).await.expect_err("refused");
        let Error::Refused { reason, .. } = &err else {
            panic!("not refused: {err}");
        };
        assert!(
            reason.contains(&format!("error {}", "x".repeat(60))),
            "{reason}"
        );
        assert!(!reason.contains(&"x".repeat(61)), "{reason}");
        assert!(!reason.contains("secret-value"), "{reason}");
    }

    #[tokio::test]
    async fn no_cookie_for_the_app_means_signed_out() {
        let (client, seen) = always(json("200 OK", "", "{}")).await;
        let err = client.me(&[]).await.expect_err("no cookies");
        assert_eq!(err.class(), "session_expired");
        assert_eq!(count(&seen), 0, "nothing is sent without a session");
    }

    #[tokio::test]
    async fn a_429_is_retried_after_retry_after() {
        let (url, seen) = app(|n, _, _| {
            if n == 0 {
                json("429 Too Many Requests", "retry-after: 0\r\n", "{}")
            } else {
                json("200 OK", "", r#"{"name":"Sam"}"#)
            }
        })
        .await
        .expect("the test app starts");
        let who = Client::new(&url)
            .expect("client")
            .me(&cookies())
            .await
            .expect("the retry works");
        assert_eq!(who, "Sam");
        assert_eq!(count(&seen), 2);
    }

    #[tokio::test]
    async fn a_busy_app_is_tried_three_times_then_an_http_error() {
        let (client, seen) = always(json("503 Unavailable", "retry-after: 0\r\n", "{}")).await;
        let err = client.me(&cookies()).await.expect_err("busy");
        assert_eq!(err.class(), "http");
        assert!(err.to_string().contains("busy"), "{err}");
        assert_eq!(count(&seen), 3);
    }

    /// An app with a list of `pages` pages, each linking to the next with
    /// `link(base, n)` for page `n` (from 1); page `n` holds the number `n`.
    async fn paged<L>(pages: usize, link: L) -> (Client, Seen)
    where
        L: Fn(&str, usize) -> String + Send + Sync + 'static,
    {
        let (url, seen) = app(move |n, base, _| {
            let page = n + 1;
            let extra = if page < pages {
                format!("link: {}\r\n", link(base, page + 1))
            } else {
                String::new()
            };
            json("200 OK", &extra, &format!("[{page}]"))
        })
        .await
        .expect("the test app starts");
        (Client::new(&url).expect("client"), seen)
    }

    fn next_to(base: &str, page: usize) -> String {
        format!("<{base}/api/items?page={page}>; rel=\"next\"")
    }

    #[tokio::test]
    async fn two_pages_are_followed() {
        let (client, seen) = paged(2, next_to).await;
        let items: Vec<u32> = client
            .get_list("/api/items", &cookies())
            .await
            .expect("both pages");
        assert_eq!(items, [1, 2]);
        assert_eq!(count(&seen), 2);
    }

    #[tokio::test]
    async fn an_off_origin_next_link_is_ignored() {
        let (client, seen) = paged(2, |_, _| {
            "<http://127.0.0.1:1/api/items?page=2>; rel=\"next\"".to_owned()
        })
        .await;
        let items: Vec<u32> = client
            .get_list("/api/items", &cookies())
            .await
            .expect("the first page");
        assert_eq!(items, [1]);
        assert_eq!(count(&seen), 1, "nothing else was requested");
    }

    #[tokio::test]
    async fn a_list_longer_than_the_page_cap_is_an_error() {
        let (client, seen) = paged(MAX_PAGES + 1, next_to).await;
        let err = client
            .get_list::<u32>("/api/items", &cookies())
            .await
            .expect_err("too long");
        assert_eq!(err.class(), "http");
        assert!(err.to_string().contains("longer than"), "{err}");
        assert_eq!(count(&seen), MAX_PAGES);
    }

    #[tokio::test]
    async fn a_list_of_exactly_the_cap_is_complete() {
        let (client, _) = paged(MAX_PAGES, next_to).await;
        let items: Vec<u32> = client
            .get_list("/api/items", &cookies())
            .await
            .expect("all pages");
        assert_eq!(items.len(), MAX_PAGES);
    }
}
