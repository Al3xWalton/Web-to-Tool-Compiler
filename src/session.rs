//! Where a tool keeps the user's signed-in session, and the cookie type
//! sign-in and the app's client share.
//!
//! The session lives in the system key store (the macOS Keychain, or a
//! Secret Service keyring on Linux) as one JSON item per tool, with the
//! service named after the tool. There is no plain-file fallback: on a
//! platform with no real key store, saving fails with [`Error::NoKeyStore`].
//!
//! Nothing here logs or prints a stored value, and [`Cookie`] prints
//! `<redacted>` for its value in `Debug`.
//!
//! Cookie matching follows the usual browser rules (a cookie with an empty
//! domain matches nothing) but is stricter on host-only cookies: a domain
//! with no leading dot matches only that exact host, as in a browser.
//! The secure-only and expiry checks are the kit's own.

use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{Error, Result};

/// The key-store account a tool's session is kept under unless overridden.
const DEFAULT_ACCOUNT: &str = "browser-session";
/// Overrides the account, so tests and second profiles never touch the
/// user's real session.
const ACCOUNT_ENV: &str = "W2T_KEYCHAIN_ACCOUNT";

/// The three key-store calls the kit needs. Behind a trait so tests use an
/// in-memory store and never touch the real one.
trait KeyStore {
    /// The stored text, or `None` when there is no item.
    fn get(&self, service: &str, account: &str) -> Result<Option<String>>;
    /// Stores `value`, replacing any earlier item.
    fn set(&self, service: &str, account: &str, value: &str) -> Result<()>;
    /// Removes the item. A missing item is not an error.
    fn delete(&self, service: &str, account: &str) -> Result<()>;
}

/// The system key store, through `keyring`. Only built on platforms where
/// `Cargo.toml` enables a real store; elsewhere keyring would silently use
/// an in-memory mock, so it is not used at all.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct SystemStore;

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl SystemStore {
    fn entry(service: &str, account: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(service, account).map_err(map_keyring)
    }
}

/// Keyring's "no storage access" means the store is locked or missing;
/// anything else is a failure of the store itself. The text never holds the
/// stored value.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn map_keyring(e: keyring::Error) -> Error {
    match e {
        keyring::Error::NoStorageAccess(_) => Error::NoKeyStore,
        // On Linux keyring's secret_service.rs `decode_error` (lines 581-591)
        // maps only Locked, NoResult and Prompt to NoStorageAccess; every
        // other failure, including no D-Bus or no Secret Service daemon
        // running, becomes PlatformFailure (via `platform_failure`, lines
        // 594-596). The usual cause there is no key store, so say so.
        #[cfg(target_os = "linux")]
        keyring::Error::PlatformFailure(_) => Error::NoKeyStore,
        other => Error::Keychain(other.to_string()),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl KeyStore for SystemStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>> {
        match Self::entry(service, account)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(map_keyring(e)),
        }
    }

    fn set(&self, service: &str, account: &str, value: &str) -> Result<()> {
        Self::entry(service, account)?
            .set_password(value)
            .map_err(map_keyring)
    }

    fn delete(&self, service: &str, account: &str) -> Result<()> {
        match Self::entry(service, account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(map_keyring(e)),
        }
    }
}

/// Stand-in on platforms with no real key store: every call refuses.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
struct SystemStore;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl KeyStore for SystemStore {
    fn get(&self, _: &str, _: &str) -> Result<Option<String>> {
        Err(Error::NoKeyStore)
    }
    fn set(&self, _: &str, _: &str, _: &str) -> Result<()> {
        Err(Error::NoKeyStore)
    }
    fn delete(&self, _: &str, _: &str) -> Result<()> {
        Err(Error::NoKeyStore)
    }
}

/// The account to use: `override_account` when it is set and not empty,
/// otherwise `browser-session`. Takes the value so tests need not touch the
/// process environment.
fn account_from(override_account: Option<&str>) -> String {
    override_account
        .filter(|a| !a.is_empty())
        .unwrap_or(DEFAULT_ACCOUNT)
        .to_owned()
}

/// One tool's session in the system key store.
///
/// Holds no session itself, only where it is kept. `Debug` shows the
/// service and account names, never a value.
pub struct SessionStore {
    service: String,
    account: String,
    backend: Box<dyn KeyStore + Send + Sync>,
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionStore")
            .field("service", &self.service)
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl SessionStore {
    /// The store for the tool called `tool`, which is the key-store service
    /// name. The account is `browser-session`, or the value of the
    /// `W2T_KEYCHAIN_ACCOUNT` environment variable when it is set.
    #[must_use]
    pub fn new(tool: &str) -> Self {
        let over = std::env::var(ACCOUNT_ENV).ok();
        Self::with_backend(tool, account_from(over.as_deref()), Box::new(SystemStore))
    }

    fn with_backend(tool: &str, account: String, backend: Box<dyn KeyStore + Send + Sync>) -> Self {
        Self {
            service: tool.to_owned(),
            account,
            backend,
        }
    }

    /// The key-store service name (the tool's name).
    #[must_use]
    pub fn service(&self) -> &str {
        &self.service
    }

    /// The key-store account the session is kept under.
    #[must_use]
    pub fn account(&self) -> &str {
        &self.account
    }

    /// Saves `session` as one JSON item, replacing any earlier one.
    ///
    /// # Errors
    /// [`Error::NoKeyStore`] if there is no usable key store, and
    /// [`Error::Keychain`] if it refuses the write.
    pub fn save<T: Serialize>(&self, session: &T) -> Result<()> {
        // serde_json's error text describes the shape, never the values.
        let json = serde_json::to_string(session)
            .map_err(|e| Error::Keychain(format!("The session could not be encoded: {e}")))?;
        self.backend.set(&self.service, &self.account, &json)
    }

    /// Loads the saved session.
    ///
    /// # Errors
    /// [`Error::SessionExpired`] if none is saved,
    /// [`Error::NoKeyStore`] or [`Error::Keychain`] if the key store cannot
    /// be read, and [`Error::Keychain`] if the item is not the expected
    /// shape (the message never includes the item).
    pub fn load<T: DeserializeOwned>(&self) -> Result<T> {
        let json = self
            .backend
            .get(&self.service, &self.account)?
            .ok_or(Error::SessionExpired)?;
        // serde_json's error names the position and expected type, not the input.
        serde_json::from_str(&json).map_err(|e| {
            Error::Keychain(format!(
                "The saved session is not in the expected shape: {e}"
            ))
        })
    }

    /// Removes the saved session. Succeeds if there was none.
    ///
    /// # Errors
    /// [`Error::NoKeyStore`] or [`Error::Keychain`] if the key store
    /// refuses.
    pub fn delete(&self) -> Result<()> {
        self.backend.delete(&self.service, &self.account)
    }

    /// Whether a session is saved, without returning it.
    ///
    /// # Errors
    /// [`Error::NoKeyStore`] or [`Error::Keychain`] if the key store cannot
    /// be read.
    pub fn exists(&self) -> Result<bool> {
        Ok(self.backend.get(&self.service, &self.account)?.is_some())
    }
}

/// One cookie captured from the sign-in browser.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Cookie {
    /// Cookie name, e.g. `sessionid`.
    pub name: String,
    /// Cookie value. Secret.
    pub value: String,
    /// Domain as the browser reports it. With a leading dot (`.example.com`)
    /// the cookie goes to `example.com` and its subdomains; without one
    /// (`example.com`) it is host-only and goes to exactly that host.
    pub domain: String,
    /// Path the cookie applies to.
    pub path: String,
    /// Whether the cookie is only sent over https.
    #[serde(default)]
    pub secure: bool,
    /// Expiry as Unix seconds, or `None` for a browser-session cookie.
    pub expires: Option<f64>,
}

impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cookie")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("expires", &self.expires)
            .finish()
    }
}

impl Cookie {
    /// Whether this cookie would be sent to `host`.
    ///
    /// A domain with a leading dot (`.example.com`) matches `example.com`
    /// and its subdomains. A domain with no leading dot (`example.com`) is
    /// host-only and matches exactly that host, never a subdomain. Neither
    /// matches `evilexample.com`. An empty domain matches nothing. Case is
    /// ignored.
    #[must_use]
    pub fn matches_host(&self, host: &str) -> bool {
        let domain = self.domain.to_ascii_lowercase();
        let host = host.to_ascii_lowercase();
        match domain.strip_prefix('.') {
            Some("") => false,
            Some(bare) => host == bare || host.ends_with(&domain),
            None => !domain.is_empty() && host == domain,
        }
    }

    /// Whether the cookie has expired at `now_unix` (Unix seconds).
    #[must_use]
    pub fn is_expired(&self, now_unix: f64) -> bool {
        self.expires.is_some_and(|e| e <= now_unix)
    }
}

/// Builds the value of a `Cookie` request header for `url`, or `None` if no
/// cookie applies.
///
/// A cookie is included when its domain matches the URL's host, it has not
/// expired at `now_unix`, and it is not secure-only on a plain `http` URL.
/// Cookie paths are not checked: the captured cookies are for the app's own
/// hosts. Returns `None` for a URL that is not `http` or `https`.
#[must_use]
pub fn cookie_header(cookies: &[Cookie], url: &str, now_unix: f64) -> Option<String> {
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        (false, url.strip_prefix("http://")?)
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Drop any user info and port; an IPv6 literal is not a cookie host.
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = host_port.split(':').next().unwrap_or_default();
    if host.is_empty() {
        return None;
    }
    let pairs: Vec<String> = cookies
        .iter()
        .filter(|c| c.matches_host(host) && !c.is_expired(now_unix) && (https || !c.secure))
        .map(|c| format!("{}={}", c.name, c.value))
        .collect();
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    /// An in-memory key store shared between clones, like a real one.
    #[derive(Clone, Default)]
    struct MemoryStore(Arc<Mutex<HashMap<(String, String), String>>>);

    impl KeyStore for MemoryStore {
        fn get(&self, service: &str, account: &str) -> Result<Option<String>> {
            let map = self.0.lock().map_err(|_| Error::NoKeyStore)?;
            Ok(map.get(&(service.into(), account.into())).cloned())
        }
        fn set(&self, service: &str, account: &str, value: &str) -> Result<()> {
            let mut map = self.0.lock().map_err(|_| Error::NoKeyStore)?;
            map.insert((service.into(), account.into()), value.into());
            Ok(())
        }
        fn delete(&self, service: &str, account: &str) -> Result<()> {
            let mut map = self.0.lock().map_err(|_| Error::NoKeyStore)?;
            map.remove(&(service.into(), account.into()));
            Ok(())
        }
    }

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Demo {
        user: String,
        cookies: Vec<Cookie>,
    }

    fn cookie(domain: &str) -> Cookie {
        Cookie {
            name: "sid".into(),
            value: "FAKE-VALUE-123".into(),
            domain: domain.into(),
            path: "/".into(),
            secure: false,
            expires: None,
        }
    }

    fn demo() -> Demo {
        Demo {
            user: "u".into(),
            cookies: vec![cookie(".example.com")],
        }
    }

    fn store(backend: &MemoryStore) -> SessionStore {
        SessionStore::with_backend("mytool", "acct".into(), Box::new(backend.clone()))
    }

    #[test]
    fn save_then_load_round_trips() -> Result<()> {
        let s = store(&MemoryStore::default());
        s.save(&demo())?;
        assert_eq!(s.load::<Demo>()?, demo());
        Ok(())
    }

    #[test]
    fn load_with_nothing_stored_is_session_expired() {
        let s = store(&MemoryStore::default());
        assert!(matches!(s.load::<Demo>(), Err(Error::SessionExpired)));
    }

    #[test]
    fn delete_then_load_is_session_expired_and_delete_of_nothing_is_ok() -> Result<()> {
        let s = store(&MemoryStore::default());
        s.delete()?;
        s.save(&demo())?;
        s.delete()?;
        assert!(matches!(s.load::<Demo>(), Err(Error::SessionExpired)));
        Ok(())
    }

    #[test]
    fn exists_reports_both_cases() -> Result<()> {
        let s = store(&MemoryStore::default());
        assert!(!s.exists()?);
        s.save(&demo())?;
        assert!(s.exists()?);
        s.delete()?;
        assert!(!s.exists()?);
        Ok(())
    }

    #[test]
    fn items_are_kept_per_tool_and_account() -> Result<()> {
        let mem = MemoryStore::default();
        store(&mem).save(&demo())?;
        let other_tool = SessionStore::with_backend("other", "acct".into(), Box::new(mem.clone()));
        let other_account =
            SessionStore::with_backend("mytool", "second".into(), Box::new(mem.clone()));
        assert!(!other_tool.exists()?);
        assert!(!other_account.exists()?);
        Ok(())
    }

    #[test]
    fn a_wrongly_shaped_item_is_a_keychain_error_without_the_item() -> Result<()> {
        let mem = MemoryStore::default();
        mem.set("mytool", "acct", "{\"user\": \"FAKE-VALUE-123\"}")?;
        let err = store(&mem).load::<Demo>().err().map(|e| e.to_string());
        let shown = err.unwrap_or_default();
        assert!(shown.contains("not in the expected shape"));
        assert!(!shown.contains("FAKE-VALUE-123"));
        Ok(())
    }

    #[test]
    fn account_defaults_and_can_be_overridden() {
        assert_eq!(account_from(None), "browser-session");
        assert_eq!(account_from(Some("")), "browser-session");
        assert_eq!(account_from(Some("test-account")), "test-account");
    }

    #[test]
    fn debug_never_contains_values() {
        let c = cookie(".example.com");
        let shown = format!("{c:?} {:?}", demo());
        assert!(!shown.contains("FAKE-VALUE-123"));
        assert!(shown.contains("<redacted>"));
        let s = store(&MemoryStore::default());
        assert!(!format!("{s:?}").contains("FAKE-VALUE-123"));
    }

    #[test]
    fn host_matching() {
        let dotted = cookie(".example.com");
        assert!(dotted.matches_host("example.com"));
        assert!(dotted.matches_host("a.example.com"));
        assert!(dotted.matches_host("A.Example.COM"));
        assert!(!dotted.matches_host("evilexample.com"));
        assert!(!dotted.matches_host("other.org"));
        assert!(!cookie("").matches_host("example.com"));
        assert!(!cookie(".").matches_host("example.com"));
    }

    #[test]
    fn host_only_cookie_does_not_match_a_subdomain() {
        assert!(!cookie("example.com").matches_host("a.example.com"));
    }

    #[test]
    fn host_only_cookie_matches_its_exact_host() {
        assert!(cookie("example.com").matches_host("example.com"));
        assert!(cookie("app.example.com").matches_host("APP.example.com"));
        assert!(!cookie("app.example.com").matches_host("example.com"));
    }

    #[test]
    fn dotted_cookie_matches_a_subdomain_and_the_bare_parent() {
        assert!(cookie(".example.com").matches_host("a.b.example.com"));
        assert!(cookie(".example.com").matches_host("example.com"));
    }

    #[test]
    fn neither_form_matches_a_lookalike_host() {
        assert!(!cookie(".example.com").matches_host("evilexample.com"));
        assert!(!cookie("example.com").matches_host("evilexample.com"));
    }

    #[test]
    fn cookie_header_picks_only_what_applies() {
        let mut expired = cookie(".example.com");
        expired.name = "old".into();
        expired.expires = Some(50.0);
        let mut live = cookie(".example.com");
        live.name = "live".into();
        live.expires = Some(500.0);
        let mut secure = cookie(".example.com");
        secure.name = "sec".into();
        secure.secure = true;
        let mut other = cookie("other.org");
        other.name = "other".into();
        let jar = [expired, live, secure, other];

        let https = cookie_header(&jar, "https://a.example.com/x?y=1", 100.0);
        assert_eq!(
            https.as_deref(),
            Some("live=FAKE-VALUE-123; sec=FAKE-VALUE-123")
        );
        let http = cookie_header(&jar, "http://example.com:8080/", 100.0);
        assert_eq!(http.as_deref(), Some("live=FAKE-VALUE-123"));
        assert_eq!(cookie_header(&jar, "https://nope.net/", 100.0), None);
        assert_eq!(cookie_header(&jar, "ftp://example.com/", 100.0), None);
        assert_eq!(cookie_header(&jar, "https://", 100.0), None);
    }

    #[test]
    fn cookie_without_secure_field_deserializes_as_not_secure() -> Result<()> {
        let c: Cookie = serde_json::from_str(
            r#"{"name":"a","value":"b","domain":"x.com","path":"/","expires":null}"#,
        )
        .map_err(|e| Error::Input(e.to_string()))?;
        assert!(!c.secure);
        Ok(())
    }
}
