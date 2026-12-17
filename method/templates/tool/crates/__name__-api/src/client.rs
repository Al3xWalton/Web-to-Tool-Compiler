//! The HTTP client: one `reqwest` client and the app's reads.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use w2t_kit::error::{Error, Result};
use w2t_kit::session::{Cookie, cookie_header};

/// Who is signed in. The name is third-party text, so a result that carries
/// it is marked untrusted.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Whoami {
    /// The display name the app gives the user.
    pub name: String,
}

/// The client for one app URL.
pub struct Client {
    base: String,
    http: reqwest::Client,
}

impl Client {
    /// A client for the app at `base`, with no cookie jar of its own and no
    /// redirects followed (a redirect to a sign-in page means the session lapsed).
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

    /// Who is signed in.
    ///
    /// This is the one example read. Replace it with the app's real reads,
    /// each one a method like this that calls [`Client::get`].
    ///
    /// # Errors
    /// [`Error::SessionExpired`] on a 401, 403 or redirect, [`Error::Input`] on a 404,
    /// [`Error::Http`] on anything else, [`Error::Decode`] on a surprising answer.
    pub async fn whoami(&self, cookies: &[Cookie]) -> Result<Whoami> {
        // FILL: the app's real "who am I" endpoint, and the field its answer
        // holds the display name in (change `Whoami` to match).
        self.get("/api/me", cookies).await
    }

    /// One GET with the session's cookies; the answer decoded as `T`.
    async fn get<T: DeserializeOwned>(&self, path: &str, cookies: &[Cookie]) -> Result<T> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let header = cookie_header(cookies, &self.base, now).ok_or(Error::SessionExpired)?;
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .header(reqwest::header::COOKIE, header)
            .send()
            .await
            .map_err(|e| Error::Http(e.without_url().to_string()))?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err(Error::SessionExpired),
            // No redirects are followed, and a redirect on an API call almost
            // always goes to sign-in: the session has lapsed.
            301 | 302 | 303 | 307 | 308 => return Err(Error::SessionExpired),
            404 => {
                return Err(Error::Input(
                    "The app has nothing at that address. Check the arguments".into(),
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

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// A one-shot app on localhost that answers any request with `status` and `body`.
    async fn app(status: &str, body: &str) -> std::io::Result<String> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let reply = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        Ok(url)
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

    async fn whoami(status: &str, body: &str) -> Result<Whoami> {
        let url = app(status, body).await.expect("the test app starts");
        Client::new(&url)?.whoami(&cookies()).await
    }

    #[tokio::test]
    async fn a_good_answer_is_decoded() {
        let who = whoami("200 OK", r#"{"name":"Sam"}"#).await.expect("ok");
        assert_eq!(who.name, "Sam");
    }

    #[tokio::test]
    async fn statuses_map_to_errors_without_a_cookie_value() {
        for (status, class) in [
            ("401 Unauthorized", "session_expired"),
            ("403 Forbidden", "session_expired"),
            ("302 Found", "session_expired"),
            ("308 Permanent Redirect", "session_expired"),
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
    async fn no_cookie_for_the_app_means_signed_out() {
        let url = app("200 OK", "{}").await.expect("the test app starts");
        let err = Client::new(&url)
            .expect("client")
            .whoami(&[])
            .await
            .expect_err("no cookies");
        assert_eq!(err.class(), "session_expired");
    }
}
