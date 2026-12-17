//! Where a tool keeps the user's signed-in session, and the cookie type
//! sign-in and the app's client share.
//!
//! The session lives in the system key store (the macOS Keychain, or a
//! Secret Service keyring on Linux) as one JSON item per tool, with the
//! service named after the tool. There is no plain-file fallback: on a
//! platform with no real key store, saving fails with [`Error::NoKeyStore`].
//!
//! **For tests only; release builds never read it.** A debug build (one with
//! `debug_assertions`) whose environment sets `W2T_TEST_STORE_DIR` keeps the
//! session in plain files in that folder instead (`TestFileStore`), so an
//! end-to-end test can run a built tool without touching the real Keychain.
//! The code is compiled out of release builds, and the variable does nothing
//! when it is unset.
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

/// Whether the text of a keyring `PlatformFailure` says the D-Bus session or
/// the Secret Service is not there (as opposed to a failed read or write).
/// The texts come from the crates keyring 3.6.3 uses on Linux:
/// - dbus-secret-service 4.2.1 `src/error.rs:46`, `Error::Unavailable`:
///   "No DBus session or Secret Service provider found";
/// - libdbus (libdbus-sys 0.2.7 vendored) `bus/activation.c:1711`, when no
///   service file provides `org.freedesktop.secrets`:
///   "The name ... was not provided by any .service files";
/// - libdbus `dbus/dbus-sysdeps-unix.c:1002`, no session bus socket:
///   "Failed to connect to socket ...";
/// - libdbus `dbus/dbus-sysdeps-unix.c:4181`, no session bus to launch:
///   "Unable to autolaunch a dbus-daemon without a $DISPLAY for X11".
#[cfg(any(target_os = "linux", test))]
fn secret_service_missing(text: &str) -> bool {
    [
        "No DBus session or Secret Service provider found",
        "was not provided by any .service files",
        "Failed to connect to socket",
        "Unable to autolaunch a dbus-daemon",
    ]
    .iter()
    .any(|needle| text.contains(needle))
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
        // other failure becomes PlatformFailure (`platform_failure`, lines
        // 594-596), including a missing D-Bus or Secret Service, which
        // surfaces from `SecretService::connect` (line 144). Only those
        // missing-store cases mean "no key store"; see `secret_service_missing`.
        #[cfg(target_os = "linux")]
        keyring::Error::PlatformFailure(inner) if secret_service_missing(&inner.to_string()) => {
            Error::NoKeyStore
        }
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

/// Names the folder of the debug-only test store. See the module doc.
#[cfg(all(debug_assertions, unix))]
const TEST_STORE_ENV: &str = "W2T_TEST_STORE_DIR";

/// FOR TESTS ONLY, and compiled out of release builds: one plain file per
/// (service, account) in `dir`, so an end-to-end test never touches the real
/// Keychain. The file is `<service>__<account>` with any character outside
/// `A-Za-z0-9._-` as `_`, created owner-only (0600). The folder must already
/// exist and be owner-only (no group or other access), or every call refuses.
#[cfg(all(debug_assertions, unix))]
struct TestFileStore {
    dir: std::path::PathBuf,
}

#[cfg(all(debug_assertions, unix))]
impl TestFileStore {
    /// The item's file, once the folder is known to be safe.
    fn path(&self, service: &str, account: &str) -> Result<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(&self.dir).map_err(|source| Error::Io {
            path: self.dir.clone(),
            source,
        })?;
        if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(Error::Keychain(format!(
                "The test store folder {} must be a folder only its owner can open (mode 0700)",
                self.dir.display()
            )));
        }
        let clean = |s: &str| -> String {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        };
        Ok(self
            .dir
            .join(format!("{}__{}", clean(service), clean(account))))
    }
}

#[cfg(all(debug_assertions, unix))]
impl KeyStore for TestFileStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>> {
        let path = self.path(service, account)?;
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(Error::Io { path, source }),
        }
    }

    fn set(&self, service: &str, account: &str, value: &str) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let path = self.path(service, account)?;
        let io = |source| Error::Io {
            path: path.clone(),
            source,
        };
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(io)?;
        // `mode` applies only when the file is created; fix an older file.
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(io)?;
        file.write_all(value.as_bytes()).map_err(io)
    }

    fn delete(&self, service: &str, account: &str) -> Result<()> {
        let path = self.path(service, account)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(Error::Io { path, source }),
        }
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
        let account = account_from(over.as_deref());
        #[cfg(all(debug_assertions, unix))]
        if let Some(dir) = std::env::var_os(TEST_STORE_ENV).filter(|d| !d.is_empty()) {
            return Self::with_backend(tool, account, Box::new(TestFileStore { dir: dir.into() }));
        }
        Self::with_backend(tool, account, Box::new(SystemStore))
    }

    /// The store for `tool` kept in plain files in `dir`, as a binary run
    /// with `W2T_TEST_STORE_DIR=dir` keeps it. For tests only: it is absent
    /// from release builds and non-Unix targets. The account is the one
    /// [`SessionStore::new`] would use, so such a binary finds what is saved
    /// here. `dir` must exist and be mode 0700.
    #[cfg(all(debug_assertions, unix))]
    #[must_use]
    pub fn test_store(tool: &str, dir: &std::path::Path) -> Self {
        let over = std::env::var(ACCOUNT_ENV).ok();
        let account = account_from(over.as_deref());
        Self::with_backend(tool, account, Box::new(TestFileStore { dir: dir.into() }))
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
        // Encoding errors can quote a map key, so the text is not included.
        let json = serde_json::to_string(session).map_err(|e| {
            Error::Keychain(format!(
                "The session could not be encoded ({:?})",
                e.classify()
            ))
        })?;
        self.backend.set(&self.service, &self.account, &json)
    }

    /// Loads the saved session.
    ///
    /// # Errors
    /// [`Error::SessionExpired`] if none is saved,
    /// [`Error::NoKeyStore`] or [`Error::Keychain`] if the key store cannot
    /// be read, and [`Error::Keychain`] if the item is not the expected
    /// shape (the message holds only the error category and position, never
    /// any of the item).
    pub fn load<T: DeserializeOwned>(&self) -> Result<T> {
        let json = self
            .backend
            .get(&self.service, &self.account)?
            .ok_or(Error::SessionExpired)?;
        // Never put serde_json's own text in the message: a type error
        // quotes the offending value (`invalid type: string "..."`), and the
        // value is a secret. The category and position are safe.
        serde_json::from_str(&json).map_err(|e| {
            Error::Keychain(format!(
                "The saved session is not in the expected shape ({:?} error at line {}, column {})",
                e.classify(),
                e.line(),
                e.column()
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

    /// Whether a session is saved. This reads the item from the key store
    /// (keyring 3.6.3 has no metadata-only check), so it may trigger a
    /// key-store prompt, but it does not return the item.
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

/// The host of `url`, if `url` is strictly simple; otherwise `None`.
///
/// Fails closed so the kit and an HTTP client (WHATWG rules: `\\` also ends
/// the host, `@` starts a host after userinfo) can never read different
/// hosts from one URL. Accepts only an `http://` or `https://` scheme
/// (any case), no userinfo, no backslash, whitespace, control or non-ASCII
/// characters, a host of `[A-Za-z0-9.-]` that is not empty and does not
/// start or end with a dot, and an optional all-digit `:port`. IP literals in
/// brackets are refused. The bool is true for https.
fn simple_url_host(url: &str) -> Option<(bool, &str)> {
    if !url.is_ascii()
        || url
            .chars()
            .any(|c| c.is_ascii_control() || c == '\\' || c.is_whitespace())
    {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let https = if scheme.eq_ignore_ascii_case("https") {
        true
    } else if scheme.eq_ignore_ascii_case("http") {
        false
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if port.is_some_and(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let host_ok = !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    host_ok.then_some((https, host))
}

/// Whether `text` is safe inside a `Cookie` header: no `;` or `,` (which
/// would add or split cookies) and no control character (which would inject
/// a header line).
fn header_safe(text: &str) -> bool {
    !text.chars().any(|c| c == ';' || c == ',' || c.is_control())
}

/// Builds the value of a `Cookie` request header for `url`, or `None` if no
/// cookie applies.
///
/// A cookie is included when its domain matches the URL's host, it has not
/// expired at `now_unix`, it is not secure-only on a plain `http` URL, and
/// its name and value are safe in a header (a cookie with `;`, `,` or a
/// control character in either is skipped). Cookie paths are not checked:
/// the captured cookies are for the app's own hosts.
///
/// Returns `None` unless the URL is strictly simple: see the rules on
/// `simple_url_host`. Anything odd (userinfo, a backslash, an IP literal,
/// non-ASCII) gets no cookies rather than a guess.
#[must_use]
pub fn cookie_header(cookies: &[Cookie], url: &str, now_unix: f64) -> Option<String> {
    let (https, host) = simple_url_host(url)?;
    let pairs: Vec<String> = cookies
        .iter()
        .filter(|c| {
            !c.name.is_empty()
                && header_safe(&c.name)
                && header_safe(&c.value)
                && c.matches_host(host)
                && !c.is_expired(now_unix)
                && (https || !c.secure)
        })
        .map(|c| format!("{}={}", c.name, c.value))
        .collect();
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

/// Test seam for other modules: a store backed by memory, so a test never
/// touches the real key store.
#[cfg(test)]
pub(crate) mod testing {
    use super::{KeyStore, SessionStore};
    use crate::error::{Error, Result};
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Memory(Mutex<HashMap<(String, String), String>>);

    impl KeyStore for Memory {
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

    /// An empty in-memory store for the tool called `tool`.
    pub(crate) fn in_memory(tool: &str) -> SessionStore {
        SessionStore::with_backend(tool, "test".into(), Box::new(Memory::default()))
    }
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
    fn a_wrong_typed_field_does_not_leak_into_the_error() -> Result<()> {
        let mem = MemoryStore::default();
        mem.set(
            "mytool",
            "acct",
            r#"{"user": "u", "cookies": "TOPSECRET-FAKE"}"#,
        )?;
        let shown = store(&mem)
            .load::<Demo>()
            .err()
            .map(|e| format!("{e} {e:?}"))
            .unwrap_or_default();
        assert!(shown.contains("not in the expected shape"));
        assert!(!shown.contains("TOPSECRET-FAKE"));
        Ok(())
    }

    #[test]
    fn missing_secret_service_texts_are_recognised_and_others_are_not() {
        assert!(secret_service_missing(
            "No DBus session or Secret Service provider found"
        ));
        assert!(secret_service_missing(
            "DBus error: The name org.freedesktop.secrets was not provided by any .service files"
        ));
        assert!(secret_service_missing(
            "Failed to connect to socket /run/user/1000/bus: No such file or directory"
        ));
        assert!(secret_service_missing(
            "Unable to autolaunch a dbus-daemon without a $DISPLAY for X11"
        ));
        assert!(!secret_service_missing("Crypto error: bad padding"));
        assert!(!secret_service_missing(
            "Secrets must have MIME type text/plain"
        ));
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

    fn jar() -> Vec<Cookie> {
        vec![cookie(".example.com"), cookie("app.example.com")]
    }

    #[test]
    fn urls_that_an_http_client_could_read_differently_get_no_cookies() {
        let j = jar();
        // Backslash: reqwest connects to evil.com here.
        assert_eq!(
            cookie_header(&j, r"https://evil.com\@app.example.com/x", 0.0),
            None
        );
        assert_eq!(
            cookie_header(&j, "https://user@app.example.com/", 0.0),
            None
        );
        assert_eq!(
            cookie_header(&j, "https://evil.com@app.example.com/", 0.0),
            None
        );
        assert_eq!(cookie_header(&j, "https://app.example.com /x", 0.0), None);
        assert_eq!(cookie_header(&j, "https://app.example.com/\tx", 0.0), None);
        assert_eq!(cookie_header(&j, "https://app.exämple.com/", 0.0), None);
        assert_eq!(cookie_header(&j, "https://[::1]/", 0.0), None);
        assert_eq!(cookie_header(&j, "https://[::1]:8080/", 0.0), None);
        assert_eq!(cookie_header(&j, "https://.example.com/", 0.0), None);
        assert_eq!(cookie_header(&j, "https://app.example.com./", 0.0), None);
        assert_eq!(cookie_header(&j, "https://app.example.com:/", 0.0), None);
        assert_eq!(cookie_header(&j, "https://app.example.com:80a/", 0.0), None);
        assert_eq!(cookie_header(&j, "ftp://app.example.com/", 0.0), None);
        assert_eq!(cookie_header(&j, "app.example.com/", 0.0), None);
    }

    #[test]
    fn a_normal_url_with_a_port_and_any_scheme_case_gets_cookies() {
        let j = jar();
        let want = Some("sid=FAKE-VALUE-123; sid=FAKE-VALUE-123");
        assert_eq!(
            cookie_header(&j, "HTTPS://app.example.com:8443/a?b=c#d", 0.0).as_deref(),
            want
        );
        assert_eq!(
            cookie_header(&j, "http://app.example.com:80", 0.0).as_deref(),
            want
        );
    }

    #[test]
    fn cookies_that_could_inject_into_the_header_are_skipped() {
        let mut bad_value = cookie(".example.com");
        bad_value.value = "a; admin=1".into();
        let mut bad_comma = cookie(".example.com");
        bad_comma.value = "a,b".into();
        let mut bad_crlf = cookie(".example.com");
        bad_crlf.value = "a\r\nX-Evil: 1".into();
        let mut bad_name = cookie(".example.com");
        bad_name.name = "n;x".into();
        let mut empty_name = cookie(".example.com");
        empty_name.name = String::new();
        let mut good = cookie(".example.com");
        good.name = "good".into();
        let jar = [bad_value, bad_comma, bad_crlf, bad_name, empty_name, good];
        assert_eq!(
            cookie_header(&jar, "https://example.com/", 0.0).as_deref(),
            Some("good=FAKE-VALUE-123")
        );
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
    // ---- the debug-only test store

    /// A fresh owner-only folder under the system temp folder.
    #[cfg(unix)]
    fn private_dir(label: &str, mode: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "w2t-teststore-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).expect("create the test folder");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode))
            .expect("set the folder mode");
        dir
    }

    #[cfg(unix)]
    fn file_store(dir: &std::path::Path) -> SessionStore {
        SessionStore::with_backend(
            "mytool",
            "acct".into(),
            Box::new(TestFileStore { dir: dir.into() }),
        )
    }

    #[cfg(unix)]
    #[test]
    fn test_store_constructor_uses_the_new_account_and_the_folder() -> Result<()> {
        let dir = private_dir("ctor", 0o700);
        let s = SessionStore::test_store("mytool", &dir);
        assert_eq!(s.service(), "mytool");
        assert_eq!(s.account(), SessionStore::new("mytool").account());
        s.save(&serde_json::json!({"k": 1}))?;
        let file = dir.join(format!("mytool__{}", s.account()));
        assert!(file.exists(), "the item is a file named service__account");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_store_round_trips_and_deletes() -> Result<()> {
        let dir = private_dir("round", 0o700);
        let s = file_store(&dir);
        assert!(!s.exists()?);
        s.save(&demo())?;
        assert_eq!(s.load::<Demo>()?, demo());
        s.save(&Demo {
            user: "v".into(),
            cookies: vec![],
        })?;
        assert_eq!(s.load::<Demo>()?.user, "v", "a second save replaces");
        s.delete()?;
        assert!(matches!(s.load::<Demo>(), Err(Error::SessionExpired)));
        s.delete()?;
        std::fs::remove_dir_all(&dir).expect("clean up");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_store_files_are_owner_only() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir("mode", 0o700);
        let s = file_store(&dir);
        s.save(&demo())?;
        let file = dir.join("mytool__acct");
        let mode =
            |p: &std::path::Path| std::fs::metadata(p).expect("metadata").permissions().mode();
        assert_eq!(mode(&file) & 0o777, 0o600);
        // An older, looser file is tightened on the next save.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))
            .expect("loosen the file");
        s.save(&demo())?;
        assert_eq!(mode(&file) & 0o777, 0o600);
        std::fs::remove_dir_all(&dir).expect("clean up");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_store_refuses_a_group_or_world_accessible_folder() {
        for mode in [0o750, 0o705, 0o777] {
            let dir = private_dir("open", mode);
            let s = file_store(&dir);
            for result in [
                s.save(&demo()),
                s.load::<Demo>().map(|_| ()),
                s.delete(),
                s.exists().map(|_| ()),
            ] {
                assert!(
                    matches!(result, Err(Error::Keychain(_))),
                    "mode {mode:o} should be refused"
                );
            }
            assert!(!dir.join("mytool__acct").exists(), "nothing was written");
            std::fs::remove_dir_all(&dir).expect("clean up");
        }
    }

    #[cfg(unix)]
    #[test]
    fn test_store_keeps_items_apart_and_cleans_names() -> Result<()> {
        let dir = private_dir("names", 0o700);
        let a = SessionStore::with_backend(
            "a/b",
            "x".into(),
            Box::new(TestFileStore { dir: dir.clone() }),
        );
        let b = SessionStore::with_backend(
            "a/b",
            "y".into(),
            Box::new(TestFileStore { dir: dir.clone() }),
        );
        a.save(&demo())?;
        assert!(
            dir.join("a_b__x").exists(),
            "path separators never escape the folder"
        );
        assert!(!b.exists()?);
        std::fs::remove_dir_all(&dir).expect("clean up");
        Ok(())
    }
}
