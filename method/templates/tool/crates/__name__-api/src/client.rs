//! The HTTP client: one `reqwest` client and the app's reads.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{
    ACCEPT, AUTHORIZATION, CONTENT_TYPE, COOKIE, HeaderMap, HeaderName, HeaderValue, LINK,
    RETRY_AFTER, SERVER,
};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use w2t_kit::error::{Error, Result};
use w2t_kit::session::{Cookie, cookie_header};

/// Sent on every request. reqwest sends none of its own, and some apps' edges
/// answer 403 to a request without one.
const USER_AGENT: &str = concat!("__name__/", env!("CARGO_PKG_VERSION"));
/// Tries per GET, the first included, when the app says 429 or 503.
const MAX_ATTEMPTS: u32 = 3;
/// The longest `Retry-After` the tool waits for.
const RETRY_AFTER_CAP: Duration = Duration::from_secs(30);
/// The most pages `get_list` reads. A longer list is an error, not a cut-off.
const MAX_PAGES: usize = 50;
/// The largest page `get_html` reads. A bigger one is an error.
const HTML_LIMIT: usize = 5 * 1024 * 1024;
/// The largest settings JSON `get_public` reads. A bigger one is an error.
const SETTINGS_LIMIT: usize = 1024 * 1024;
/// How much of a refusal's body is read to describe it.
const REFUSAL_BODY_LIMIT: usize = 16 * 1024;
/// The longest any one fact in a refusal's reason may be.
const FACT_LIMIT: usize = 60;

/// Who is signed in. The name is third-party text, so a result that carries
/// it is marked untrusted.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Whoami {
    /// The display name the app gives the user.
    pub name: String,
}

/// How a request proves who is signed in: the app's cookies, or a bearer
/// token (a token app, `method/investigate.md`). Neither is ever shown.
#[derive(Clone, Copy)]
pub enum Auth<'a> {
    /// Send the cookies the kit's `cookie_header` picks for the app.
    Cookies(&'a [Cookie]),
    /// Send `Authorization: Bearer <token>`, and any [`SettingHeader`]s.
    Bearer(&'a str),
}

impl std::fmt::Debug for Auth<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cookies(_) => "Auth::Cookies(<redacted>)",
            Self::Bearer(_) => "Auth::Bearer(<redacted>)",
        })
    }
}

/// A header whose value is one field of the app's public settings JSON, read
/// when first needed and never typed in (a gateway key, say).
#[derive(Debug, Clone)]
pub struct SettingHeader {
    /// The header's name, e.g. `x-gateway-key`.
    pub header: &'static str,
    /// The settings JSON's URL.
    pub url: String,
    /// The dotted path to the value in it, e.g. `api.gatewayKey`.
    pub path: &'static str,
}

/// The client for one app. Reads go to the API base (the app's own origin
/// unless the API is elsewhere); the settings JSON is read only from the app's
/// origin. The session and the setting headers go only to the API origin.
pub struct Client {
    base: String,
    /// The origin the settings JSON may be read from.
    app_origin: String,
    http: reqwest::Client,
    /// Sent with a bearer token. Their values are read once, on first use.
    settings_headers: Vec<SettingHeader>,
    extra: tokio::sync::OnceCell<Vec<(HeaderName, HeaderValue)>>,
}

impl Client {
    /// A client whose reads go to `api_base` (it may have a path, such as
    /// `https://api.example.com/v2`), with no cookie jar of its own and no
    /// redirects followed (a redirect to a sign-in page means the session lapsed).
    /// The app's origin, where settings are read, starts as the API's own;
    /// [`Client::with_app`] sets it when they differ. It sends
    /// `User-Agent: __name__/<version>` and `Accept: application/json`.
    ///
    /// # Errors
    /// [`Error::Input`] if `api_base` is not https (http on 127.0.0.1 is
    /// allowed, for tests): the tool never sends a session over plain http.
    /// [`Error::Http`] if the HTTP client cannot be built.
    pub fn new(api_base: &str) -> Result<Self> {
        crate::token::require_secure(api_base)?;
        let base = api_base;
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
        let app_origin = origin_of(base)?;
        let base = base.trim_end_matches('/').to_owned();
        let settings_headers = Vec::new();
        Ok(Self {
            base,
            app_origin,
            http,
            settings_headers,
            extra: tokio::sync::OnceCell::new(),
        })
    }

    /// This client with the app at `app_url` (it may have a path; only its
    /// origin is kept): the one place settings are read from.
    ///
    /// # Errors
    /// [`Error::Input`] if `app_url` is not https (or http on 127.0.0.1).
    pub fn with_app(mut self, app_url: &str) -> Result<Self> {
        self.app_origin = origin_of(app_url)?;
        Ok(self)
    }

    /// This client, sending `header` (a field of the settings JSON) with every
    /// bearer request. For tests; the tool's own set is in [`Client::new`].
    #[must_use]
    pub fn with_setting_header(mut self, header: SettingHeader) -> Self {
        self.settings_headers.push(header);
        self
    }

    /// One GET of a public JSON `url` (settings, say), no session and no
    /// setting header sent. The URL must be https (or http on 127.0.0.1) and
    /// on the app's origin. Errors say the status only.
    pub(crate) async fn get_public(&self, url: &str) -> Result<serde_json::Value> {
        if origin_of(url)? != self.app_origin {
            return Err(Error::Input(
                "The tool reads settings only from the app's own address".into(),
            ));
        }
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| Error::Http(e.without_url().to_string()))?;
        let status = response.status().as_u16();
        if !(200..=299).contains(&status) {
            return Err(Error::Http(format!(
                "The settings answered with status {status}"
            )));
        }
        let body = read_capped(response, SETTINGS_LIMIT, "The settings").await?;
        serde_json::from_slice(&body).map_err(|_| Error::Decode {
            what: "the settings".into(),
            detail: "the answer was not the expected JSON".into(),
        })
    }

    /// One POST of a form body (already encoded) to `url`, with `Origin` if
    /// given. The response comes back unchecked, for the caller to read.
    pub(crate) async fn post_form(
        &self,
        url: &str,
        body: String,
        origin: Option<&str>,
    ) -> Result<reqwest::Response> {
        let mut request = self
            .http
            .post(url)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        request
            .send()
            .await
            .map_err(|e| Error::Http(e.without_url().to_string()))
    }

    /// The extra headers for a bearer request, read from the settings once.
    async fn extra_headers(&self) -> Result<&[(HeaderName, HeaderValue)]> {
        self.extra
            .get_or_try_init(|| async {
                let mut headers = Vec::new();
                for s in &self.settings_headers {
                    let value = crate::token::read_setting(self, &s.url, s.path).await?;
                    let mut value = HeaderValue::from_str(&value).map_err(|_| Error::Decode {
                        what: s.path.to_owned(),
                        detail: "the setting cannot be sent as a header".into(),
                    })?;
                    value.set_sensitive(true);
                    let name = HeaderName::from_bytes(s.header.as_bytes()).map_err(|_| {
                        Error::Input(format!("`{}` is not a header name", s.header))
                    })?;
                    headers.push((name, value));
                }
                Ok(headers)
            })
            .await
            .map(Vec::as_slice)
    }

    /// Who is signed in.
    ///
    /// This is the one example read. Replace it with the app's real reads,
    /// each one a method like this that calls [`Client::get`], or
    /// [`Client::get_list`] for a list.
    ///
    /// # Errors
    /// [`Error::SessionExpired`] on a 401 or redirect, [`Error::Refused`] on a 403,
    /// [`Error::Input`] on a 404, [`Error::Http`] on anything else,
    /// [`Error::Decode`] on a surprising answer.
    pub async fn whoami(&self, auth: Auth<'_>) -> Result<Whoami> {
        // FILL: the app's real "who am I" endpoint, and the field its answer
        // holds the display name in (change `Whoami` to match).
        self.get("/api/me", auth).await
    }

    /// One GET with the session's credentials; the answer decoded as `T`.
    ///
    /// Use this for a read that answers one JSON value: an object, or a list
    /// the app never splits into pages. Use [`Client::get_list`] for a list it
    /// pages with `Link: rel="next"`.
    ///
    /// # Errors
    /// As [`Client::whoami`].
    pub async fn get<T: DeserializeOwned>(&self, path: &str, auth: Auth<'_>) -> Result<T> {
        // FILL: the investigation says which reads answer one value (`get`)
        // and which answer a paged list (`get_list`); each read picks one.
        let response = self.fetch(&self.url_for(path)?, auth, None).await?;
        decode(response, path).await
    }

    /// One GET of a server-rendered page with the session's credentials; the HTML
    /// body as text. It sends `Accept: text/html` and otherwise behaves like
    /// [`Client::get`] (same User-Agent, status mapping and retry). A body
    /// over 5 MB, or one that is not UTF-8, is an error.
    ///
    /// Use this for a read whose row in the investigation names a page and
    /// its selectors; parse the result with `scraper` ([`Error::Decode`] if
    /// the page is not the expected one).
    ///
    /// # Errors
    /// As [`Client::whoami`]; also [`Error::Http`] if the body is over 5 MB and
    /// [`Error::Decode`] if it is not text.
    pub async fn get_html(&self, path: &str, auth: Auth<'_>) -> Result<String> {
        let mut response = self
            .fetch(&self.url_for(path)?, auth, Some("text/html"))
            .await?;
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    body.extend_from_slice(&chunk);
                    if body.len() > HTML_LIMIT {
                        return Err(Error::Http(
                            "The page is larger than this tool reads (5 MB)".into(),
                        ));
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(Error::Http(e.without_url().to_string())),
            }
        }
        String::from_utf8(body).map_err(|_| Error::Decode {
            what: path.to_owned(),
            detail: "the page was not UTF-8 text".into(),
        })
    }

    /// A paged list: GETs `path`, then follows each `Link: rel="next"` and joins
    /// the pages' items. A next link is followed only if its origin (scheme,
    /// host and port) is exactly the API base's, so the cookies never go
    /// anywhere else; any other link ends the list.
    ///
    /// Use this for every read whose answer is a JSON array the app pages with
    /// a `Link` header.
    ///
    /// # Errors
    /// As [`Client::whoami`]; also [`Error::Http`] if the list has more than
    /// 50 pages, which the tool will not silently cut short.
    pub async fn get_list<T: DeserializeOwned>(
        &self,
        path: &str,
        auth: Auth<'_>,
    ) -> Result<Vec<T>> {
        // FILL: if the app pages some other way (a cursor in the body, `?page=`
        // numbers), write that loop here instead of reading `Link`.
        let base_url = reqwest::Url::parse(&self.base)
            .map_err(|_| Error::Input("The app's base URL is not a valid URL".into()))?;
        let mut url = self.url_for(path)?;
        let mut items = Vec::new();
        for page in 1..=MAX_PAGES {
            let response = self.fetch(&url, auth, None).await?;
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

    /// One GET of `url` with the session's credentials; the response if the app
    /// answered with success. `accept` replaces the default `Accept` header
    /// when it is `Some`. On 429 or 503 it waits (the `Retry-After`
    /// seconds, at most 30, else 2 s then 4 s) and tries again, up to 3 tries.
    async fn fetch(
        &self,
        url: &str,
        auth: Auth<'_>,
        accept: Option<&'static str>,
    ) -> Result<reqwest::Response> {
        // The session goes only to the API's origin, whatever built `url`.
        let target = reqwest::Url::parse(url)
            .map_err(|_| Error::Input("That address is not a valid URL".into()))?;
        let base = reqwest::Url::parse(&self.base)
            .map_err(|_| Error::Input("The app's base URL is not a valid URL".into()))?;
        if target.origin() != base.origin() || !target.username().is_empty() {
            return Err(Error::Input(
                "The tool only sends its session to the API's own address".into(),
            ));
        }
        let headers = self.auth_headers(auth).await?;
        for attempt in 1..=MAX_ATTEMPTS {
            let mut request = self.http.get(url).headers(headers.clone());
            if let Some(accept) = accept {
                request = request.header(ACCEPT, accept);
            }
            let response = request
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

impl Client {
    /// The full URL of `path` on the app. A path must start with a single `/`
    /// and hold no backslash, so it can never change the host.
    fn url_for(&self, path: &str) -> Result<String> {
        if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
            return Err(Error::Input(
                "A path must start with a single `/` and stay on the app".into(),
            ));
        }
        Ok(format!("{}{path}", self.base))
    }

    /// The headers that carry the session: the cookie header, or the bearer
    /// token plus the settings headers. All are marked sensitive. No usable
    /// credentials is [`Error::SessionExpired`].
    async fn auth_headers(&self, auth: Auth<'_>) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        match auth {
            Auth::Cookies(cookies) => {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_secs_f64());
                let header =
                    cookie_header(cookies, &self.base, now).ok_or(Error::SessionExpired)?;
                headers.insert(COOKIE, sensitive(&header)?);
            }
            Auth::Bearer(token) => {
                if token.is_empty() {
                    return Err(Error::SessionExpired);
                }
                headers.insert(AUTHORIZATION, sensitive(&format!("Bearer {token}"))?);
                for (name, value) in self.extra_headers().await? {
                    headers.insert(name.clone(), value.clone());
                }
            }
        }
        Ok(headers)
    }
}

/// The origin (scheme, host, port) of `url`, which must be https (or http on
/// 127.0.0.1) and carry no user info.
pub(crate) fn origin_of(url: &str) -> Result<String> {
    crate::token::require_secure(url)?;
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| Error::Input("That address is not a valid URL".into()))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Error::Input("An address must not hold a user name".into()));
    }
    Ok(parsed.origin().ascii_serialization())
}

/// `value` as a header value that debug output hides. A value that cannot be
/// one means the saved session is damaged, which signing in again fixes.
fn sensitive(value: &str) -> Result<HeaderValue> {
    let mut v = HeaderValue::from_str(value).map_err(|_| Error::SessionExpired)?;
    v.set_sensitive(true);
    Ok(v)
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
            // FILL: say what an id here means in the app, e.g. "There is no note with that id".
            "The app has nothing at that address. Check the arguments".into(),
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
pub(crate) fn fact(s: &str) -> String {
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

/// The whole body of `response`, if it is at most `limit` bytes. A longer
/// body, or a read that fails part way, is an error, never a short answer.
pub(crate) async fn read_capped(
    mut response: reqwest::Response,
    limit: usize,
    what: &str,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > limit {
                    return Err(Error::Http(format!(
                        "{what} answered with more than this tool reads ({limit} bytes)"
                    )));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(e) => return Err(Error::Http(e.without_url().to_string())),
        }
    }
}

/// The response body decoded as `T`; anything else is a [`Error::Decode`].
pub(crate) async fn decode<T: DeserializeOwned>(
    response: reqwest::Response,
    path: &str,
) -> Result<T> {
    response.json().await.map_err(|_| Error::Decode {
        what: path.to_owned(),
        detail: "the answer was not the expected JSON".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Seen, app, json, reply};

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

    async fn whoami(status: &str, body: &str) -> Result<Whoami> {
        let (client, _) = always(json(status, "", body)).await;
        client.whoami(Auth::Cookies(&cookies())).await
    }

    fn count(seen: &Seen) -> usize {
        seen.lock().map(|s| s.len()).unwrap_or(0)
    }

    #[tokio::test]
    async fn a_plain_http_base_is_refused_but_localhost_is_not() {
        for base in ["http://app.example.com", "ftp://127.0.0.1", "nonsense"] {
            let err = Client::new(base).err().expect(base);
            assert_eq!(err.class(), "input", "{base}");
        }
        assert!(Client::new("https://app.example.com/").is_ok());
        assert!(Client::new("http://127.0.0.1:9").is_ok());
    }

    #[tokio::test]
    async fn a_path_that_could_change_the_host_is_refused_before_sending() {
        let (client, seen) = always(json("200 OK", "", r#"{"name":"Sam"}"#)).await;
        for path in ["@evil.com/x", "//evil.com/x", "api/me", "/a\\b", ""] {
            let err = client
                .get::<Whoami>(path, Auth::Cookies(&cookies()))
                .await
                .expect_err(path);
            assert_eq!(err.class(), "input", "{path}");
            let err = client
                .get_html(path, Auth::Cookies(&cookies()))
                .await
                .expect_err(path);
            assert_eq!(err.class(), "input", "{path}");
            let err = client
                .get_list::<Whoami>(path, Auth::Cookies(&cookies()))
                .await
                .expect_err(path);
            assert_eq!(err.class(), "input", "{path}");
        }
        assert_eq!(count(&seen), 0, "nothing was sent");
    }

    #[tokio::test]
    async fn a_url_off_the_base_origin_is_refused_before_sending() {
        let (client, seen) = always(json("200 OK", "", "{}")).await;
        let own = format!("{}/x", client.base);
        for url in [
            "http://127.0.0.1:9/x",
            "https://evil.example.com/x",
            "http://evil.example.com@127.0.0.1:9/x",
        ] {
            let err = client
                .fetch(url, Auth::Bearer("t"), None)
                .await
                .expect_err(url);
            assert_eq!(err.class(), "input", "{url}");
        }
        assert_eq!(count(&seen), 0, "nothing was sent");
        client
            .fetch(&own, Auth::Bearer("t"), None)
            .await
            .expect("the app's own origin");
        assert_eq!(count(&seen), 1);
    }

    #[tokio::test]
    async fn the_settings_read_has_a_size_cap() {
        let big = format!(r#"{{"pad":"{}"}}"#, "x".repeat(SETTINGS_LIMIT));
        let (client, _) = always(json("200 OK", "", &big)).await;
        let url = format!("{}/settings.json", client.base);
        let err = client.get_public(&url).await.expect_err("too big");
        assert_eq!(err.class(), "http");
        let (client, _) = always(json("200 OK", "", r#"{"a":1}"#)).await;
        let url = format!("{}/settings.json", client.base);
        assert!(client.get_public(&url).await.is_ok());
    }

    #[tokio::test]
    async fn a_failed_read_is_an_error_not_a_short_answer() {
        let torn =
            "HTTP/1.1 200 OK\r\ncontent-length: 500\r\nconnection: close\r\n\r\n{\"a\"".to_owned();
        let (client, _) = always(torn).await;
        let url = format!("{}/settings.json", client.base);
        assert!(client.get_public(&url).await.is_err());
    }

    #[tokio::test]
    async fn a_good_answer_is_decoded() {
        let who = whoami("200 OK", r#"{"name":"Sam"}"#).await.expect("ok");
        assert_eq!(who.name, "Sam");
    }

    #[tokio::test]
    async fn every_request_sends_a_user_agent_and_accept() {
        let (client, seen) = always(json("200 OK", "", r#"{"name":"Sam"}"#)).await;
        client.whoami(Auth::Cookies(&cookies())).await.expect("ok");
        let request = seen.lock().expect("lock")[0].to_ascii_lowercase();
        let agent = format!("user-agent: __name__/{}", env!("CARGO_PKG_VERSION"));
        assert!(request.contains(&agent), "{request}");
        assert!(request.contains("accept: application/json"), "{request}");
    }

    /// A reply with an HTML body.
    fn html(status: &str, body: &str) -> String {
        reply(status, "content-type: text/html; charset=utf-8\r\n", body)
    }

    #[tokio::test]
    async fn get_html_returns_the_body_and_asks_for_html() {
        let page = "<table id=\"t\"><tr><td>1</td></tr></table>";
        let (client, seen) = always(html("200 OK", page)).await;
        let body = client
            .get_html("/page/", Auth::Cookies(&cookies()))
            .await
            .expect("ok");
        assert_eq!(body, page);
        let request = seen.lock().expect("lock")[0].to_ascii_lowercase();
        assert!(request.contains("accept: text/html"), "{request}");
        assert!(!request.contains("application/json"), "{request}");
        let agent = format!("user-agent: __name__/{}", env!("CARGO_PKG_VERSION"));
        assert!(request.contains(&agent), "{request}");
    }

    #[tokio::test]
    async fn get_html_maps_403_to_refused_and_a_redirect_to_expired() {
        let (client, _) = always(html("403 Forbidden", "<title>No</title>")).await;
        let err = client
            .get_html("/p", Auth::Cookies(&cookies()))
            .await
            .expect_err("403");
        assert_eq!(err.class(), "refused");
        let (client, _) = always(reply("302 Found", "location: /login\r\n", "")).await;
        let err = client
            .get_html("/p", Auth::Cookies(&cookies()))
            .await
            .expect_err("302");
        assert_eq!(err.class(), "session_expired");
    }

    #[tokio::test]
    async fn get_html_refuses_a_page_over_the_size_cap() {
        let big = "a".repeat(HTML_LIMIT + 1);
        let (client, _) = always(html("200 OK", &big)).await;
        let err = client
            .get_html("/p", Auth::Cookies(&cookies()))
            .await
            .expect_err("big");
        assert_eq!(err.class(), "http");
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
            let err = whoami(status, "{}").await.expect_err(status);
            assert_eq!(err.class(), class, "{status}");
            let shown = format!("{err} {}", err.next("t"));
            assert!(!shown.contains("secret-value"), "{status}: {shown}");
        }
        let err = whoami("200 OK", "not json").await.expect_err("bad body");
        assert_eq!(err.class(), "decode");
    }

    #[tokio::test]
    async fn a_redirect_to_sign_in_is_an_expired_session() {
        let (client, _) = always(reply("302 Found", "location: /login\r\n", "")).await;
        let err = client
            .whoami(Auth::Cookies(&cookies()))
            .await
            .expect_err("redirect");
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
        let err = client
            .whoami(Auth::Cookies(&cookies()))
            .await
            .expect_err("refused");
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
        let err = whoami("403 Forbidden", &body).await.expect_err("refused");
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
        let err = client
            .whoami(Auth::Cookies(&[]))
            .await
            .expect_err("no cookies");
        assert_eq!(err.class(), "session_expired");
        assert_eq!(count(&seen), 0, "nothing is sent without a session");
    }

    /// A token app's API: answers `/api/me` for the right bearer token and
    /// gateway key, and serves the settings JSON the key comes from.
    async fn token_app() -> (Client, Seen) {
        let (url, seen) = app(|_, _, request| {
            let request = request.to_ascii_lowercase();
            if request.starts_with("get /settings.json") {
                json("200 OK", "", r#"{"api":{"gatewayKey":"gw-secret"}}"#)
            } else if request.contains("authorization: bearer tok-secret")
                && request.contains("x-gateway-key: gw-secret")
            {
                json("200 OK", "", r#"{"name":"Sam"}"#)
            } else {
                json(
                    "403 Forbidden",
                    "",
                    r#"{"error":"denied","detail":"tok-secret gw-secret"}"#,
                )
            }
        })
        .await
        .expect("the test app starts");
        let key = SettingHeader {
            header: "x-gateway-key",
            url: format!("{url}/settings.json"),
            path: "api.gatewayKey",
        };
        (
            Client::new(&url).expect("client").with_setting_header(key),
            seen,
        )
    }

    #[tokio::test]
    async fn a_bearer_request_sends_the_token_and_the_settings_header_not_cookies() {
        let (client, seen) = token_app().await;
        let who = client.whoami(Auth::Bearer("tok-secret")).await.expect("ok");
        assert_eq!(who.name, "Sam");
        client
            .whoami(Auth::Bearer("tok-secret"))
            .await
            .expect("again");
        let seen = seen.lock().expect("lock");
        let settings = seen
            .iter()
            .filter(|r| r.starts_with("GET /settings.json"))
            .count();
        assert_eq!(settings, 1, "the settings are read once");
        let api = seen
            .iter()
            .find(|r| r.starts_with("GET /api/me"))
            .expect("a read");
        assert!(!api.to_ascii_lowercase().contains("cookie:"), "{api}");
        assert!(
            !settings_request_has_token(&seen),
            "the settings read sends no token"
        );
    }

    fn settings_request_has_token(seen: &[String]) -> bool {
        seen.iter()
            .filter(|r| r.starts_with("GET /settings.json"))
            .any(|r| r.to_ascii_lowercase().contains("authorization"))
    }

    /// A token app whose API and settings are on two different origins: the
    /// API answers `/v2/api/me`, the app answers `/Section/settings.json`.
    /// Returns the client and what each side saw.
    async fn split_origins() -> (Client, Seen, Seen) {
        let (api, api_seen) = app(|_, _, request| {
            let request = request.to_ascii_lowercase();
            if request.contains("authorization: bearer tok-secret")
                && request.contains("x-gateway-key: gw-secret")
            {
                json("200 OK", "", r#"{"name":"Sam"}"#)
            } else {
                json("403 Forbidden", "", r#"{"error":"denied"}"#)
            }
        })
        .await
        .expect("the api starts");
        let (app_url, app_seen) =
            app(|_, _, _| json("200 OK", "", r#"{"api":{"gatewayKey":"gw-secret"}}"#))
                .await
                .expect("the app starts");
        let key = SettingHeader {
            header: "x-gateway-key",
            url: format!("{app_url}/Section/settings.json"),
            path: "api.gatewayKey",
        };
        let client = Client::new(&format!("{api}/v2"))
            .expect("client")
            .with_app(&format!("{app_url}/Section"))
            .expect("app")
            .with_setting_header(key);
        (client, api_seen, app_seen)
    }

    #[tokio::test]
    async fn a_base_url_with_a_path_is_kept_for_reads() {
        let (client, api, _) = split_origins().await;
        client
            .get::<Whoami>("/api/me", Auth::Bearer("tok-secret"))
            .await
            .expect("ok");
        let seen = api.lock().expect("lock");
        assert!(seen[0].starts_with("GET /v2/api/me "), "{}", seen[0]);
        // The app's path is dropped to its origin.
        assert!(!client.app_origin.contains("Section"));
    }

    #[tokio::test]
    async fn a_bearer_token_is_never_sent_to_the_app_origin() {
        let (client, api, app_side) = split_origins().await;
        client
            .get::<Whoami>("/api/me", Auth::Bearer("tok-secret"))
            .await
            .expect("ok");
        // Even a URL built on the app's origin is refused before sending.
        let off = format!("{}/Section/x", client.app_origin);
        let err = client
            .fetch(&off, Auth::Bearer("tok-secret"), None)
            .await
            .expect_err("the app origin is not the API");
        assert_eq!(err.class(), "input");
        assert_eq!(count(&api), 1, "the API got the read");
        for request in app_side.lock().expect("lock").iter() {
            let request = request.to_ascii_lowercase();
            assert!(!request.contains("authorization"), "{request}");
            assert!(!request.contains("tok-secret"), "{request}");
        }
        assert_eq!(count(&app_side), 1, "the app saw only the settings read");
    }

    #[tokio::test]
    async fn setting_headers_are_never_sent_to_the_app_origin() {
        let (client, api, app_side) = split_origins().await;
        client
            .get::<Whoami>("/api/me", Auth::Bearer("tok-secret"))
            .await
            .expect("ok");
        let app_seen = app_side.lock().expect("lock");
        assert!(app_seen[0].starts_with("GET /Section/settings.json "));
        for request in app_seen.iter() {
            assert!(
                !request.to_ascii_lowercase().contains("x-gateway-key"),
                "{request}"
            );
        }
        assert!(
            api.lock().expect("lock")[0]
                .to_ascii_lowercase()
                .contains("x-gateway-key: gw-secret")
        );
    }

    #[tokio::test]
    async fn settings_are_read_only_from_the_app_origin() {
        let (client, api, _) = split_origins().await;
        let url = format!("{}/settings.json", client.base);
        let err = client.get_public(&url).await.expect_err("the API origin");
        assert_eq!(err.class(), "input");
        assert_eq!(count(&api), 0, "nothing was sent");
    }

    #[tokio::test]
    async fn a_bearer_failure_shows_no_token_or_key() {
        let (client, _) = token_app().await;
        let err = client
            .whoami(Auth::Bearer("wrong"))
            .await
            .expect_err("refused");
        assert_eq!(err.class(), "refused");
        let shown = format!("{err} {err:?} {}", err.next("t"));
        assert!(
            !shown.contains("wrong") && !shown.contains("gw-secret"),
            "{shown}"
        );
        assert!(!format!("{:?}", Auth::Bearer("tok-secret")).contains("tok-secret"));
        let err = client.whoami(Auth::Bearer("")).await.expect_err("no token");
        assert_eq!(err.class(), "session_expired");
    }

    #[tokio::test]
    async fn a_401_with_a_token_is_an_expired_session() {
        let (client, _) = always(json("401 Unauthorized", "", "{}")).await;
        let err = client
            .whoami(Auth::Bearer("tok-secret"))
            .await
            .expect_err("401");
        assert_eq!(err.class(), "session_expired");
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
            .whoami(Auth::Cookies(&cookies()))
            .await
            .expect("the retry works");
        assert_eq!(who.name, "Sam");
        assert_eq!(count(&seen), 2);
    }

    #[tokio::test]
    async fn a_busy_app_is_tried_three_times_then_an_http_error() {
        let (client, seen) = always(json("503 Unavailable", "retry-after: 0\r\n", "{}")).await;
        let err = client
            .whoami(Auth::Cookies(&cookies()))
            .await
            .expect_err("busy");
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
            .get_list("/api/items", Auth::Cookies(&cookies()))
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
            .get_list("/api/items", Auth::Cookies(&cookies()))
            .await
            .expect("the first page");
        assert_eq!(items, [1]);
        assert_eq!(count(&seen), 1, "nothing else was requested");
    }

    #[tokio::test]
    async fn a_list_longer_than_the_page_cap_is_an_error() {
        let (client, seen) = paged(MAX_PAGES + 1, next_to).await;
        let err = client
            .get_list::<u32>("/api/items", Auth::Cookies(&cookies()))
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
            .get_list("/api/items", Auth::Cookies(&cookies()))
            .await
            .expect("all pages");
        assert_eq!(items.len(), MAX_PAGES);
    }
}
