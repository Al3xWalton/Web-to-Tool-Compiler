//! Token apps: a bearer token kept in browser storage by a sign-in library,
//! renewed over plain HTTPS with an OAuth2 `refresh_token` grant.
//!
//! Always compiled and tested; a cookie app never calls it. Nothing here
//! shows a token: [`TokenSession`]'s `Debug` hides them and every error says
//! the status and the error code only.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use w2t_kit::error::{Error, Result};
use w2t_kit::signin::{Captured, StorageMatch};

use crate::client::{Client, fact, read_capped};
use crate::{TOKEN_HOST, TOOL};

/// Renew when fewer seconds than this remain.
const RENEW_WITHIN_SECS: i64 = 300;
/// The most of the token endpoint's answer that is read.
const ANSWER_LIMIT: usize = 64 * 1024;
/// The longest lifetime a token answer may claim: a year, in seconds.
const MAX_LIFETIME_SECS: i64 = 366 * 24 * 3600;

/// The tokens a sign-in left: what the tool sends, and what renews it.
#[derive(Clone, Serialize, Deserialize)]
pub struct TokenSession {
    /// Sent as `Authorization: Bearer`. Secret.
    pub access_token: String,
    /// When the access token ends, Unix seconds.
    pub expires_at: i64,
    /// Swapped for a new access token. Secret.
    pub refresh_token: String,
    /// When renewal ends, Unix seconds; `None` if not known.
    #[serde(default)]
    pub refresh_expires_at: Option<i64>,
}

impl fmt::Debug for TokenSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSession")
            .field("access_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("refresh_token", &"<redacted>")
            .field("refresh_expires_at", &self.refresh_expires_at)
            .finish()
    }
}

/// Where and how to renew. None of it is secret, but the values come from
/// the app's settings at run time (`method/investigate.md`), not from code.
#[derive(Debug, Clone)]
pub struct RefreshSpec {
    /// The identity provider's token endpoint. Its host must be exactly
    /// [`TOKEN_HOST`] (https), or 127.0.0.1 over http in tests; [`refresh`]
    /// refuses any other before it sends anything.
    pub token_endpoint: String,
    /// The sign-in library's client id.
    pub client_id: String,
    /// The scope the token was issued for.
    pub scope: String,
    /// Sent as `Origin`: some providers accept a single-page app's refresh
    /// token only from the app's own origin.
    pub origin: Option<String>,
}

/// The current time, Unix seconds.
#[must_use]
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// True when the access token has fewer than 5 minutes left (or none).
#[must_use]
pub fn needs_refresh(token: &TokenSession, now: i64) -> bool {
    token.expires_at.saturating_sub(now) < RENEW_WITHIN_SECS
}

/// `url` must be https, or http on 127.0.0.1 (for tests).
pub(crate) fn require_secure(url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| Error::Input("That address is not a valid URL".into()))?;
    let ok = parsed.scheme() == "https"
        || (parsed.scheme() == "http" && parsed.host_str() == Some("127.0.0.1"));
    if ok {
        Ok(())
    } else {
        Err(Error::Input(
            "The tool only sends sign-in data over https".into(),
        ))
    }
}

/// The token endpoint must be the pinned identity provider: https on exactly
/// [`TOKEN_HOST`] with no user info, or http on 127.0.0.1 (for tests). The
/// endpoint can come from the app's settings, so it is checked as a
/// stranger's input: the refresh token must never go to another host.
pub(crate) fn require_token_host(url: &str) -> Result<()> {
    require_secure(url)?;
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| Error::Input("That address is not a valid URL".into()))?;
    let pinned = parsed.scheme() == "https"
        && parsed.host_str() == Some(TOKEN_HOST)
        && parsed.username().is_empty()
        && parsed.password().is_none();
    let local = parsed.scheme() == "http" && parsed.host_str() == Some("127.0.0.1");
    if pinned || local {
        Ok(())
    } else {
        Err(Error::Input(
            "The sign-in address is not the one this tool is built for, so the \
             renewal was not sent"
                .into(),
        ))
    }
}

/// Swaps the refresh token for a new access token.
///
/// A new refresh token replaces the old one; with none, the old one stays.
/// Redirects are not followed.
///
/// # Errors
/// [`Error::SessionExpired`] if the provider says `invalid_grant` or renewal
/// has ended; [`Error::Input`] if the endpoint is not https on [`TOKEN_HOST`];
/// [`Error::Http`] (status and error code only) or [`Error::Decode`] otherwise.
pub async fn refresh(
    client: &Client,
    spec: &RefreshSpec,
    session: &TokenSession,
) -> Result<TokenSession> {
    refresh_at(client, spec, session, now_unix()).await
}

async fn refresh_at(
    client: &Client,
    spec: &RefreshSpec,
    session: &TokenSession,
    now: i64,
) -> Result<TokenSession> {
    require_token_host(&spec.token_endpoint)?;
    if session.refresh_expires_at.is_some_and(|end| end <= now) {
        return Err(Error::SessionExpired);
    }
    // `Url`'s query encoder gives a correct form body without another crate.
    let mut form = reqwest::Url::parse("http://form.invalid/")
        .map_err(|_| Error::Input("Cannot build the request".into()))?;
    form.query_pairs_mut()
        .append_pair("grant_type", "refresh_token")
        .append_pair("client_id", &spec.client_id)
        .append_pair("refresh_token", &session.refresh_token)
        .append_pair("scope", &spec.scope);
    let body = form.query().unwrap_or_default().to_owned();
    let response = client
        .post_form(&spec.token_endpoint, body, spec.origin.as_deref())
        .await?;
    let status = response.status().as_u16();
    // A failed read or an answer over the cap is an error, not a short answer.
    let answer = read_capped(response, ANSWER_LIMIT, "The sign-in service").await?;
    let answer: Value = serde_json::from_slice(&answer).unwrap_or(Value::Null);
    if status != 200 {
        let code = answer
            .get("error")
            .and_then(Value::as_str)
            .map(fact)
            .filter(|c| !c.is_empty());
        if code.as_deref() == Some("invalid_grant") {
            return Err(Error::SessionExpired);
        }
        return Err(Error::Http(match code {
            Some(code) => format!("The sign-in service answered status {status}, error {code}"),
            None => format!("The sign-in service answered status {status}"),
        }));
    }
    let bad = |detail: &str| Error::Decode {
        what: "the token endpoint".into(),
        detail: detail.into(),
    };
    let access_token = answer
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| bad("no access token"))?;
    let lifetime = answer
        .get("expires_in")
        .and_then(as_seconds)
        .filter(|s| (1..=MAX_LIFETIME_SECS).contains(s))
        .ok_or_else(|| bad("no usable expires_in"))?;
    let new_refresh = answer
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty());
    let refresh_expires_at = match answer.get("refresh_token_expires_in") {
        None | Some(Value::Null) => session.refresh_expires_at,
        Some(v) => Some(
            as_seconds(v)
                .filter(|s| (1..=MAX_LIFETIME_SECS).contains(s))
                .map(|s| now.saturating_add(s))
                .ok_or_else(|| bad("no usable refresh_token_expires_in"))?,
        ),
    };
    Ok(TokenSession {
        access_token: access_token.to_owned(),
        expires_at: now.saturating_add(lifetime),
        refresh_token: new_refresh.unwrap_or(&session.refresh_token).to_owned(),
        refresh_expires_at,
    })
}

/// A JSON number or numeric string as whole seconds.
fn as_seconds(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The value at a dotted `path` (`api.gatewayKey`, `items.0.id`) in `value`.
fn json_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |cur, seg| match cur {
        Value::Array(items) => items.get(seg.parse::<usize>().ok()?),
        _ => cur.get(seg),
    })
}

/// One string (or number) from the app's public settings JSON at `url`, by a
/// dotted `path` from the index's value sources. For a gateway key, a client
/// id, an authority. Errors never hold the value.
///
/// # Errors
/// [`Error::Input`] if `url` is not https (or http on 127.0.0.1);
/// [`Error::Http`] on a bad status; [`Error::Decode`] if the path is missing.
pub async fn read_setting(client: &Client, url: &str, path: &str) -> Result<String> {
    let settings = client.get_public(url).await?;
    match json_path(&settings, path) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        _ => Err(Error::Decode {
            what: "the settings".into(),
            detail: format!("no value at `{}`", fact(path)),
        }),
    }
}

/// Where a sign-in library keeps its tokens, from the index's Browser
/// storage section: the entries to match and the JSON fields inside them.
#[derive(Debug, Clone)]
pub struct TokenLayout {
    /// The access-token entries (`-accesstoken-`).
    pub access: StorageMatch,
    /// The field holding the token, e.g. `secret`.
    pub access_secret: &'static str,
    /// The field holding when it ends (Unix seconds, number or string).
    pub access_expiry: &'static str,
    /// The refresh-token entries (`-refreshtoken-`).
    pub refresh: StorageMatch,
    /// The field holding the refresh token.
    pub refresh_secret: &'static str,
    /// The field holding when renewal ends, if the entry has one.
    pub refresh_expiry: Option<&'static str>,
    /// How long renewal lasts after sign-in, if the entry has no end and the
    /// app's sign-in is known to (about a day for a single-page app).
    pub refresh_lifetime_secs: Option<i64>,
}

/// The JSON of each captured entry matching `m`.
fn entries<'a>(captured: &'a Captured, m: &'a StorageMatch) -> impl Iterator<Item = Value> + 'a {
    captured
        .storage
        .iter()
        .filter(|s| s.key.origin == m.origin && s.key.area == m.area && m.matches_key(&s.key.key))
        .filter_map(|s| serde_json::from_str(&s.value).ok())
}

/// A Unix-seconds time, from seconds or milliseconds, number or string.
fn as_unix(v: &Value) -> Option<i64> {
    as_seconds(v).map(|t| if t > 100_000_000_000 { t / 1000 } else { t })
}

/// A text field of the first captured entry matching `m` that has one, e.g.
/// `name` of an account or id-token entry, for a who-am-I with no request.
#[must_use]
pub fn storage_field(captured: &Captured, m: &StorageMatch, field: &str) -> Option<String> {
    entries(captured, m)
        .find_map(|e| {
            json_path(&e, field)
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .filter(|s| !s.is_empty())
}

impl TokenSession {
    /// The session a sign-in captured, read through `layout`. If several
    /// access entries match, the one that lasts longest wins.
    ///
    /// # Errors
    /// [`Error::SignIn`] if no matching entry has the fields (the storage
    /// layout may have changed). It names the field, never a value.
    pub fn from_captured(captured: &Captured, layout: &TokenLayout, now: i64) -> Result<Self> {
        let missing = |what: &str| Error::SignIn {
            reason: format!("The sign-in left no usable {what} entry"),
            next: format!(
                "Run `{TOOL} auth login` again. If it keeps failing the app's storage layout \
                 may have changed: tell the user."
            ),
        };
        let (access_token, expires_at) = entries(captured, &layout.access)
            .filter_map(|e| {
                let token = json_path(&e, layout.access_secret)?.as_str()?.to_owned();
                let end = as_unix(json_path(&e, layout.access_expiry)?)?;
                (!token.is_empty()).then_some((token, end))
            })
            .max_by_key(|(_, end)| *end)
            .ok_or_else(|| missing("access token"))?;
        let (refresh_token, entry_end) = entries(captured, &layout.refresh)
            .find_map(|e| {
                let token = json_path(&e, layout.refresh_secret)?.as_str()?.to_owned();
                let end = layout
                    .refresh_expiry
                    .and_then(|f| json_path(&e, f))
                    .and_then(as_unix);
                (!token.is_empty()).then_some((token, end))
            })
            .ok_or_else(|| missing("refresh token"))?;
        Ok(Self {
            access_token,
            expires_at,
            refresh_token,
            refresh_expires_at: entry_end
                .or(layout.refresh_lifetime_secs.map(|s| now.saturating_add(s))),
        })
    }
}

#[cfg(test)]
mod tests {
    use w2t_kit::signin::{StorageArea, StorageKey, StorageValue};

    use super::*;
    use crate::test_support::{Seen, app, json};

    const NOW: i64 = 1_800_000_000;
    const OLD_ACCESS: &str = "old-access-secret";
    const OLD_REFRESH: &str = "old-refresh-secret";

    fn session() -> TokenSession {
        TokenSession {
            access_token: OLD_ACCESS.into(),
            expires_at: NOW - 10,
            refresh_token: OLD_REFRESH.into(),
            refresh_expires_at: Some(NOW + 3600),
        }
    }

    fn spec(token_endpoint: String) -> RefreshSpec {
        RefreshSpec {
            token_endpoint,
            client_id: "client-1".into(),
            scope: "api://x/.default offline_access".into(),
            origin: Some("https://app.example.com".into()),
        }
    }

    /// A token endpoint on localhost answering every request with `reply`.
    async fn endpoint(reply: String) -> (String, Seen) {
        let (url, seen) = app(move |_, _, _| reply.clone())
            .await
            .expect("the test endpoint starts");
        (format!("{url}/token"), seen)
    }

    fn client() -> Client {
        Client::new("http://127.0.0.1:1").expect("client")
    }

    fn hidden(text: &str) {
        for secret in [
            OLD_ACCESS,
            OLD_REFRESH,
            "new-access-secret",
            "new-refresh-secret",
        ] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    #[tokio::test]
    async fn a_renewal_sends_the_grant_and_keeps_the_new_tokens() {
        let body = r#"{"access_token":"new-access-secret","expires_in":3599,"refresh_token":"new-refresh-secret","refresh_token_expires_in":86400}"#;
        let (url, seen) = endpoint(json("200 OK", "", body)).await;
        let renewed = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect("renewed");
        assert_eq!(renewed.access_token, "new-access-secret");
        assert_eq!(renewed.expires_at, NOW + 3599);
        assert_eq!(renewed.refresh_token, "new-refresh-secret");
        assert_eq!(renewed.refresh_expires_at, Some(NOW + 86400));
        let request = seen.lock().expect("lock")[0].clone();
        assert!(request.starts_with("POST /token "), "{request}");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("origin: https://app.example.com")
        );
        for part in [
            "grant_type=refresh_token",
            "client_id=client-1",
            "refresh_token=old-refresh-secret",
            "scope=api%3A%2F%2Fx%2F.default+offline_access",
        ] {
            assert!(request.contains(part), "{part} missing");
        }
    }

    #[tokio::test]
    async fn the_old_refresh_token_stays_when_none_is_sent() {
        let body = r#"{"access_token":"new-access-secret","expires_in":"3600"}"#;
        let (url, _) = endpoint(json("200 OK", "", body)).await;
        let renewed = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect("renewed");
        assert_eq!(renewed.refresh_token, OLD_REFRESH);
        assert_eq!(renewed.refresh_expires_at, Some(NOW + 3600));
        assert_eq!(renewed.expires_at, NOW + 3600);
    }

    #[tokio::test]
    async fn invalid_grant_and_a_finished_renewal_are_expired() {
        let (url, _) = endpoint(json(
            "400 Bad Request",
            "",
            r#"{"error":"invalid_grant","error_description":"old-refresh-secret"}"#,
        ))
        .await;
        let err = refresh_at(&client(), &spec(url.clone()), &session(), NOW)
            .await
            .expect_err("expired");
        assert_eq!(err.class(), "session_expired");
        let mut over = session();
        over.refresh_expires_at = Some(NOW);
        let (url, seen) = endpoint(json("200 OK", "", "{}")).await;
        let err = refresh_at(&client(), &spec(url), &over, NOW)
            .await
            .expect_err("over");
        assert_eq!(err.class(), "session_expired");
        assert!(seen.lock().expect("lock").is_empty(), "nothing was sent");
    }

    #[tokio::test]
    async fn other_failures_say_status_and_code_only() {
        let body = r#"{"error":"server_error","error_description":"old-refresh-secret new-access-secret"}"#;
        let (url, _) = endpoint(json("500 Server Error", "", body)).await;
        let err = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect_err("failed");
        assert_eq!(err.class(), "http");
        let shown = format!("{err} {err:?} {}", err.next("t"));
        assert!(
            shown.contains("status 500") && shown.contains("server_error"),
            "{shown}"
        );
        hidden(&shown);
        let (url, _) = endpoint(json("200 OK", "", r#"{"expires_in":5}"#)).await;
        let err = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect_err("no token");
        assert_eq!(err.class(), "decode");
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let (url, seen) = endpoint(crate::test_support::reply(
            "302 Found",
            "location: http://127.0.0.1:1/elsewhere\r\n",
            "",
        ))
        .await;
        let err = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect_err("redirect");
        assert_eq!(err.class(), "http");
        assert_eq!(seen.lock().expect("lock").len(), 1);
    }

    #[tokio::test]
    async fn a_plain_http_endpoint_is_refused_before_anything_is_sent() {
        for url in [
            "http://login.example.com/token",
            "ftp://127.0.0.1/token",
            "nonsense",
        ] {
            let err = refresh_at(&client(), &spec(url.into()), &session(), NOW)
                .await
                .expect_err(url);
            assert_eq!(err.class(), "input", "{url}");
            hidden(&format!("{err}"));
        }
        assert!(require_secure("https://login.example.com/token").is_ok());
        assert!(require_secure("http://127.0.0.1:9/token").is_ok());
    }

    #[tokio::test]
    async fn a_token_endpoint_on_another_host_is_refused_before_sending() {
        let (url, seen) = endpoint(json("200 OK", "", "{}")).await;
        let port = url
            .rsplit(':')
            .next()
            .expect("port")
            .trim_end_matches("/token");
        for bad in [
            "https://evil.example.com/token".to_owned(),
            "https://login.example.com.evil.example.net/token".to_owned(),
            "https://login.example.com@evil.example.net/token".to_owned(),
            "https://evil.example.net/login.example.com/token".to_owned(),
            // The exception is 127.0.0.1 exactly, over http.
            format!("http://localhost:{port}/token"),
            format!("http://127.0.0.2:{port}/token"),
            format!("https://127.0.0.1:{port}.evil.example.net/token"),
        ] {
            let err = refresh_at(&client(), &spec(bad.clone()), &session(), NOW)
                .await
                .expect_err(&bad);
            assert_eq!(err.class(), "input", "{bad}");
            hidden(&format!("{err}"));
        }
        assert!(seen.lock().expect("lock").is_empty(), "nothing was sent");
        assert!(require_token_host(&format!("https://{TOKEN_HOST}/t/oauth2/v2.0/token")).is_ok());
        assert!(require_token_host(&format!("http://{TOKEN_HOST}/token")).is_err());
        assert!(require_token_host("http://127.0.0.1:9/token").is_ok());
    }

    #[tokio::test]
    async fn an_unreasonable_lifetime_is_a_decode_error() {
        for lifetime in [
            "0",
            "-5",
            "31622401",
            "9223372036854775807",
            "1e300",
            "\"abc\"",
        ] {
            let body = format!(r#"{{"access_token":"new-access-secret","expires_in":{lifetime}}}"#);
            let (url, _) = endpoint(json("200 OK", "", &body)).await;
            let err = refresh_at(&client(), &spec(url), &session(), NOW)
                .await
                .expect_err(lifetime);
            assert_eq!(err.class(), "decode", "{lifetime}");
            hidden(&format!("{err}"));
        }
        let body =
            r#"{"access_token":"new-access-secret","expires_in":60,"refresh_token_expires_in":-1}"#;
        let (url, _) = endpoint(json("200 OK", "", body)).await;
        let err = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect_err("bad refresh lifetime");
        assert_eq!(err.class(), "decode");
        // A huge clock cannot overflow either.
        let body = r#"{"access_token":"new-access-secret","expires_in":31536000}"#;
        let (url, _) = endpoint(json("200 OK", "", body)).await;
        let renewed = refresh_at(&client(), &spec(url), &session(), i64::MAX - 5)
            .await
            .expect_err("the old session has ended by then");
        assert_eq!(renewed.class(), "session_expired");
        let mut open_ended = session();
        open_ended.refresh_expires_at = None;
        let (url, _) = endpoint(json("200 OK", "", body)).await;
        let renewed = refresh_at(&client(), &spec(url), &open_ended, i64::MAX - 5)
            .await
            .expect("saturates");
        assert_eq!(renewed.expires_at, i64::MAX);
    }

    #[test]
    fn expiry_arithmetic_saturates() {
        let mut s = session();
        s.expires_at = i64::MIN;
        assert!(needs_refresh(&s, i64::MAX));
        s.expires_at = i64::MAX;
        assert!(!needs_refresh(&s, i64::MIN));
        let mut l = layout();
        l.refresh_lifetime_secs = Some(i64::MAX);
        let t = TokenSession::from_captured(&captured(), &l, NOW).expect("built");
        assert_eq!(t.refresh_expires_at, Some(i64::MAX));
    }

    #[tokio::test]
    async fn a_torn_or_oversized_answer_is_an_error() {
        let torn =
            "HTTP/1.1 200 OK\r\ncontent-length: 500\r\nconnection: close\r\n\r\n{\"acc".to_owned();
        let (url, _) = endpoint(torn).await;
        let err = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect_err("torn");
        assert_eq!(err.class(), "http");
        // Exactly the cap is read; one byte more is an error.
        let pad = |n: usize| format!(r#"{{"error":"x","pad":"{}"}}"#, "p".repeat(n));
        let fixed = pad(0).len();
        let (url, _) = endpoint(json("500 Server Error", "", &pad(ANSWER_LIMIT - fixed))).await;
        let err = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect_err("status");
        assert!(format!("{err}").contains("status 500"), "{err}");
        let (url, _) = endpoint(json("500 Server Error", "", &pad(ANSWER_LIMIT - fixed + 1))).await;
        let err = refresh_at(&client(), &spec(url), &session(), NOW)
            .await
            .expect_err("over the cap");
        assert!(
            format!("{err}").contains("more than this tool reads"),
            "{err}"
        );
    }

    #[test]
    fn needs_refresh_flips_at_five_minutes() {
        let mut s = session();
        s.expires_at = NOW + 300;
        assert!(!needs_refresh(&s, NOW), "exactly 5 minutes left");
        s.expires_at = NOW + 299;
        assert!(needs_refresh(&s, NOW));
        s.expires_at = NOW - 1;
        assert!(needs_refresh(&s, NOW), "already ended");
        s.expires_at = NOW + 3600;
        assert!(!needs_refresh(&s, NOW));
    }

    #[test]
    fn debug_hides_every_token() {
        let shown = format!("{:?}", session());
        hidden(&shown);
        assert!(shown.contains("<redacted>"), "{shown}");
        let stored = serde_json::to_string(&session()).expect("serializes");
        let back: TokenSession = serde_json::from_str(&stored).expect("round trip");
        assert_eq!(back.refresh_token, OLD_REFRESH);
    }

    #[tokio::test]
    async fn a_setting_is_read_by_its_dotted_path() {
        let (url, seen) = app(|_, _, _| {
            json(
                "200 OK",
                "",
                r#"{"api":{"gatewayKey":"k-123","n":7},"list":[{"id":"a"}]}"#,
            )
        })
        .await
        .expect("app");
        let c = Client::new(&url).expect("client");
        let url = format!("{url}/settings.json");
        assert_eq!(
            read_setting(&c, &url, "api.gatewayKey").await.expect("key"),
            "k-123"
        );
        assert_eq!(read_setting(&c, &url, "api.n").await.expect("n"), "7");
        assert_eq!(read_setting(&c, &url, "list.0.id").await.expect("id"), "a");
        let err = read_setting(&c, &url, "api.missing")
            .await
            .expect_err("missing");
        assert_eq!(err.class(), "decode");
        let request = seen.lock().expect("lock")[0].to_ascii_lowercase();
        assert!(
            !request.contains("authorization") && !request.contains("cookie"),
            "{request}"
        );
        let err = read_setting(&c, "http://login.example.com/s.json", "a")
            .await
            .expect_err("http");
        assert_eq!(err.class(), "input");
    }

    const ORIGIN: &str = "https://app.example.com";

    fn layout() -> TokenLayout {
        TokenLayout {
            access: StorageMatch::session(ORIGIN, &["-accesstoken-"]),
            access_secret: "secret",
            access_expiry: "expiresOn",
            refresh: StorageMatch::session(ORIGIN, &["-refreshtoken-"]),
            refresh_secret: "secret",
            refresh_expiry: None,
            refresh_lifetime_secs: Some(86_400),
        }
    }

    fn entry(key: &str, value: &str) -> StorageValue {
        StorageValue {
            key: StorageKey::session(ORIGIN, key),
            value: value.into(),
        }
    }

    fn captured() -> Captured {
        Captured {
            storage: vec![
                entry(
                    "u.t-login.example.com-accesstoken-c-s1",
                    r#"{"secret":"short","expiresOn":"1800000100"}"#,
                ),
                entry(
                    "u.t-login.example.com-accesstoken-c-s2",
                    r#"{"secret":"long","expiresOn":1800003600}"#,
                ),
                entry(
                    "u.t-login.example.com-refreshtoken-c-",
                    r#"{"secret":"r-1"}"#,
                ),
                entry(
                    "u.t-login.example.com-account-",
                    r#"{"name":"Sam Example"}"#,
                ),
                StorageValue {
                    key: StorageKey {
                        origin: "https://other.example.com".into(),
                        area: StorageArea::Session,
                        key: "x-accesstoken-".into(),
                    },
                    value: r#"{"secret":"wrong","expiresOn":1900000000}"#.into(),
                },
            ],
            ..Captured::default()
        }
    }

    #[test]
    fn a_session_is_built_from_the_captured_entries() {
        let t = TokenSession::from_captured(&captured(), &layout(), NOW).expect("built");
        assert_eq!(
            t.access_token, "long",
            "the longest-lasting entry, on the right origin"
        );
        assert_eq!(t.expires_at, 1_800_003_600);
        assert_eq!(t.refresh_token, "r-1");
        assert_eq!(t.refresh_expires_at, Some(NOW + 86_400));
        let account = StorageMatch::session(ORIGIN, &["-account-"]);
        assert_eq!(
            storage_field(&captured(), &account, "name").as_deref(),
            Some("Sam Example")
        );
        assert_eq!(storage_field(&captured(), &account, "nope"), None);
    }

    #[test]
    fn a_missing_entry_is_a_sign_in_failure_without_values() {
        let mut l = layout();
        l.access_secret = "nope";
        let err = TokenSession::from_captured(&captured(), &l, NOW).expect_err("no field");
        assert_eq!(err.class(), "sign_in");
        let shown = format!("{err} {}", err.next("t"));
        assert!(!shown.contains("long") && !shown.contains("r-1"), "{shown}");
        let err =
            TokenSession::from_captured(&Captured::default(), &layout(), NOW).expect_err("none");
        assert_eq!(err.class(), "sign_in");
    }
}
