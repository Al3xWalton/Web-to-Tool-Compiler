//! URL patterns: a URL reduced to its shape, so no id, token or query value
//! is ever kept.
//!
//! The URL is parsed by hand and fails closed, like `session::simple_url_host`:
//! http(s) only, ASCII only, no userinfo, no `\`, no whitespace or control
//! characters. A URL that doesn't parse gives `None`, and the caller counts it
//! and stores nothing.

/// The longest URL taken in. Anything longer is skipped, never truncated.
const MAX_URL_LEN: usize = 4096;

/// A query value, reduced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryValue {
    /// All digits.
    Int,
    /// Anything else that is not safe to keep.
    Str,
    /// A value that cannot carry data: a short lowercase word (`^[a-z_]{1,24}$`)
    /// on a key that is not on the free-text and secret list.
    Kept(String),
}

impl QueryValue {
    /// The text shown in the index: `{int}`, `{str}` or the kept word.
    pub fn display(&self) -> String {
        match self {
            QueryValue::Int => "{int}".into(),
            QueryValue::Str => "{str}".into(),
            QueryValue::Kept(v) => v.clone(),
        }
    }
}

/// The path text of a URL before it is reduced. It can hold ids, so it has no
/// `Debug` text and is only ever compared.
#[derive(Clone, PartialEq, Eq)]
struct RawPath(String);

impl std::fmt::Debug for RawPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RawPath(..)")
    }
}

/// A URL reduced to its pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    /// `scheme://host[:port]`, lowercase.
    pub origin: String,
    /// The path with ids and tokens replaced, always starting with `/`.
    pub path: String,
    /// The query pairs in their original order, repeats kept. The key is kept
    /// as written (or `{key}` if it could carry data); the value is reduced.
    pub query: Vec<(String, QueryValue)>,
    raw_path: RawPath,
}

impl Parsed {
    /// Whether the original path starts with `prefix`, ignoring case. The
    /// path itself is never exposed.
    pub fn path_starts_with(&self, prefix: &str) -> bool {
        self.raw_path
            .0
            .to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase())
    }

    /// Whether the original path is a sign-in path: see [`is_sign_in_path`].
    pub fn is_sign_in(&self, extra: &[String]) -> bool {
        is_sign_in_path(&self.raw_path.0, extra)
    }
}

/// Segments that mark a sign-in path when they match whole (lowercased).
const SIGN_IN_SEGMENTS: [&str; 13] = [
    "login", "logon", "signin", "sign-in", "sso", "saml", "saml2", "oidc", "oauth", "oauth2",
    "auth", "cas", "accounts",
];
/// Endings that mark a sign-in path segment, such as `acme_auth`.
const SIGN_IN_SUFFIXES: [&str; 4] = ["_auth", "-auth", "_login", "-login"];

/// Whether a URL path is a sign-in path. True when it starts with any of the
/// `extra` prefixes (the `--sign-in-path` values, ignoring case), when any of
/// its segments, lowercased, is one of `login`, `logon`, `signin`, `sign-in`,
/// `sso`, `saml`, `saml2`, `oidc`, `oauth`, `oauth2`, `auth`, `cas` or
/// `accounts`, or when a segment ends with `_auth`, `-auth`, `_login` or
/// `-login`. So `/x_auth/login` and `/accounts/` are, `/author/` and
/// `/notes/` are not. One rule decides "signed in", "never crawl here" and
/// "session ended".
pub fn is_sign_in_path(path: &str, extra: &[String]) -> bool {
    let lower = path.to_ascii_lowercase();
    if extra
        .iter()
        .any(|p| lower.starts_with(&p.to_ascii_lowercase()))
    {
        return true;
    }
    lower.split('/').any(|seg| {
        SIGN_IN_SEGMENTS.contains(&seg) || SIGN_IN_SUFFIXES.iter().any(|s| seg.ends_with(s))
    })
}

/// Parse and reduce a URL. `None` if it is not a plain http(s) URL.
pub fn parse(url: &str) -> Option<Parsed> {
    if url.len() > MAX_URL_LEN
        || !url.is_ascii()
        || url
            .chars()
            .any(|c| c.is_ascii_control() || c == '\\' || c.is_whitespace())
    {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    // The fragment is dropped before anything else is looked at.
    let rest = rest.split('#').next().unwrap_or_default();
    let (before_query, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let (authority, path) = match before_query.find('/') {
        Some(i) => before_query.split_at(i),
        None => (before_query, "/"),
    };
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
    if !host_ok {
        return None;
    }
    let mut origin = format!("{scheme}://{}", host.to_ascii_lowercase());
    if let Some(p) = port {
        origin.push(':');
        origin.push_str(p);
    }
    let pattern_path = path
        .split('/')
        .skip(1)
        .map(segment)
        .collect::<Vec<_>>()
        .join("/");
    Some(Parsed {
        origin,
        path: format!("/{pattern_path}"),
        query: query.map(parse_query).unwrap_or_default(),
        raw_path: RawPath(path.to_string()),
    })
}

/// Reduce one path segment: `{id}`, `{uuid}`, itself if it is a plain word, or
/// `{token}`. An empty segment (a trailing slash) stays empty.
pub fn segment(seg: &str) -> String {
    if seg.is_empty() {
        return String::new();
    }
    if seg.bytes().all(|b| b.is_ascii_digit()) {
        return "{id}".into();
    }
    if is_uuid(seg) {
        return "{uuid}".into();
    }
    if is_plain_word(seg) {
        return seg.to_string();
    }
    "{token}".into()
}

/// `^[a-z][a-z0-9_.-]*$`, at most 32 characters, at most 2 digits.
fn is_plain_word(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() <= 32
        && b.first().is_some_and(u8::is_ascii_lowercase)
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        })
        && b.iter().filter(|c| c.is_ascii_digit()).count() <= 2
}

/// 8-4-4-4-12 hexadecimal digits, either case.
pub fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

fn parse_query(q: &str) -> Vec<(String, QueryValue)> {
    q.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let decoded = percent_decode(k);
            let key = query_key(decoded.as_deref());
            // A value is only ever kept for a key that is shown and that
            // cannot carry free text or a secret.
            let keep = key != "{key}" && !decoded.as_deref().is_some_and(is_data_key);
            (key, query_value(v, keep))
        })
        .collect()
}

/// The query pairs of a URL whose value may be compared with the sources (see
/// [`super::sources`]): `(key, decoded value)` for each key that is shown as
/// itself and is not one of [`DATA_KEYS`] (free text or a secret). The values
/// are raw and exist only to be hashed at once; nothing keeps them. `None`
/// for a URL [`parse`] refuses.
pub fn query_pairs_for_hashing(url: &str) -> Option<Vec<(String, String)>> {
    parse(url)?;
    let rest = url.split_once("://")?.1.split('#').next()?;
    let query = rest.split_once('?')?.1;
    let mut out = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let Some(decoded) = percent_decode(k) else {
            continue;
        };
        if query_key(Some(&decoded)) == "{key}" || is_data_key(&decoded) {
            continue;
        }
        if let Some(value) = decode_value(v) {
            out.push((decoded, value));
        }
    }
    Some(out)
}

/// A query value with `+` as a space and `%XX` decoded (UTF-8). `None` on a
/// bad escape or invalid UTF-8.
fn decode_value(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Keys whose values are free text, names or secrets. Compared ignoring case
/// and any `[]`.
const DATA_KEYS: [&str; 29] = [
    "q",
    "query",
    "search",
    "term",
    "keyword",
    "name",
    "email",
    "user",
    "username",
    "login",
    "token",
    "access_token",
    "key",
    "api_key",
    "code",
    "state",
    "nonce",
    "sig",
    "signature",
    "session",
    "sid",
    "auth",
    "password",
    "redirect",
    "redirect_uri",
    "return_to",
    "next",
    "url",
    "callback",
];

fn is_data_key(decoded: &str) -> bool {
    let k = decoded.replace("[]", "").to_ascii_lowercase();
    DATA_KEYS.contains(&k.as_str())
}

/// A key is kept if it is a plain lowercase name (the path-segment rule),
/// with an optional `[]` suffix; anything else becomes `{key}`.
fn query_key(decoded: Option<&str>) -> String {
    match decoded {
        Some(k) if is_plain_word(k.strip_suffix("[]").unwrap_or(k)) => k.to_string(),
        _ => "{key}".into(),
    }
}

/// Decode `%XX` into ASCII. `None` on a bad escape or a non-ASCII result.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok().filter(u8::is_ascii)?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `{int}` for digits. A value is kept only if `keep` is true and it matches
/// `^[a-z_]{1,24}$`; everything else is `{str}`.
fn query_value(v: &str, keep: bool) -> QueryValue {
    if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
        return QueryValue::Int;
    }
    if keep && is_query_word(v) {
        return QueryValue::Kept(v.to_string());
    }
    QueryValue::Str
}

/// `^[a-z_]{1,24}$`.
fn is_query_word(s: &str) -> bool {
    (1..=24).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(url: &str) -> Parsed {
        parse(url).expect("url should parse")
    }

    #[test]
    fn sign_in_paths_by_segment_and_suffix() {
        for yes in [
            "/login",
            "/x_auth/login",
            "/accounts/",
            "/a/SAML2/redirect",
            "/foo-login",
            "/my_login/x",
            "/oauth2/authorize",
            "/Sign-In",
            "/cas",
        ] {
            assert!(is_sign_in_path(yes, &[]), "{yes}");
        }
        for no in [
            "/author/",
            "/notes/",
            "/",
            "/loginfo",
            "/accounts-list",
            "/authors",
        ] {
            assert!(!is_sign_in_path(no, &[]), "{no}");
        }
        let extra = vec!["/enter".to_owned()];
        assert!(is_sign_in_path("/Enter/now", &extra));
        assert!(!is_sign_in_path("/entered", &[]));
        assert!(p("https://a.example.com/x_auth/login?n=1").is_sign_in(&[]));
        assert!(!p("https://a.example.com/notes").is_sign_in(&[]));
    }

    #[test]
    fn origin_path_and_fragment() {
        let a = p("HTTPS://App.Example.com:8443/api/v1/courses/123#frag");
        assert_eq!(a.origin, "https://app.example.com:8443");
        assert_eq!(a.path, "/api/v1/courses/{id}");
        assert!(a.query.is_empty());
        assert_eq!(p("http://a.test").path, "/");
        assert_eq!(p("http://a.test/x/").path, "/x/");
        assert_eq!(p("http://a.test?x=1").path, "/");
    }

    #[test]
    fn segments() {
        assert_eq!(segment("12345"), "{id}");
        assert_eq!(segment("123e4567-e89b-12d3-a456-426614174000"), "{uuid}");
        assert_eq!(segment("123E4567-E89B-12D3-A456-426614174000"), "{uuid}");
        for kept in ["api", "v1", "users", "self", "dashboard_cards", "a.b-c"] {
            assert_eq!(segment(kept), kept);
        }
        assert_eq!(segment("Users"), "{token}");
        assert_eq!(segment("v123"), "{token}");
        assert_eq!(segment(&"a".repeat(33)), "{token}");
        assert_eq!(segment(&"a".repeat(32)), "a".repeat(32));
        assert_eq!(segment("a%20b"), "{token}");
        assert_eq!(segment(".."), "{token}");
    }

    #[test]
    fn hex_hash_in_path_is_a_token() {
        let a = p(
            "https://a.test/files/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08/x",
        );
        assert_eq!(a.path, "/files/{token}/x");
        assert_eq!(p("https://a.test/f/sk_live_ABC123xyz").path, "/f/{token}");
        assert_eq!(p("https://a.test/a;jsessionid=x1").path, "/{token}");
    }

    #[test]
    fn query_values() {
        let a = p(
            "https://a.test/x?page=3&include[]=term&include[]=total_scores&flag=true&e=false&t=sk_live_ABC123xyz&n=Zelda&empty=&bare",
        );
        let q: Vec<_> = a
            .query
            .iter()
            .map(|(k, v)| (k.as_str(), v.display()))
            .collect();
        assert_eq!(
            q,
            vec![
                ("page", "{int}".to_string()),
                ("include[]", "term".into()),
                ("include[]", "total_scores".into()),
                ("flag", "true".into()),
                ("e", "false".into()),
                ("t", "{str}".into()),
                ("n", "{str}".into()),
                ("empty", "{str}".into()),
                ("bare", "{str}".into()),
            ]
        );
    }

    #[test]
    fn query_value_word_rules() {
        assert_eq!(query_value("a1", true), QueryValue::Str);
        assert_eq!(query_value("a-b", true), QueryValue::Str);
        assert_eq!(query_value("a.b", true), QueryValue::Str);
        assert_eq!(query_value("a[]", true), QueryValue::Str);
        assert_eq!(query_value("a_b", true), QueryValue::Kept("a_b".into()));
        assert_eq!(query_value("true", true), QueryValue::Kept("true".into()));
        assert_eq!(
            query_value(&"a".repeat(24), true),
            QueryValue::Kept("a".repeat(24))
        );
        assert_eq!(query_value(&"a".repeat(25), true), QueryValue::Str);
        assert_eq!(query_value("Abc", true), QueryValue::Str);
        assert_eq!(query_value("a b", true), QueryValue::Str);
        assert_eq!(query_value("42", true), QueryValue::Int);
        // A key that carries data never keeps a word.
        assert_eq!(query_value("alice", false), QueryValue::Str);
        assert_eq!(query_value("7", false), QueryValue::Int);
    }

    fn q(url: &str) -> Vec<(String, String)> {
        p(url)
            .query
            .iter()
            .map(|(k, v)| (k.clone(), v.display()))
            .collect()
    }

    #[test]
    fn free_text_and_secret_keys_never_keep_a_value() {
        for key in DATA_KEYS {
            for spelled in [
                key.to_string(),
                key.to_ascii_uppercase(),
                format!("{key}[]"),
            ] {
                let got = q(&format!("https://a.test/x?{spelled}=alice"));
                assert_eq!(got.len(), 1, "{spelled}");
                assert!(
                    !got[0].1.contains("alice") && got[0].1 == "{str}",
                    "{spelled} kept its value: {got:?}"
                );
            }
        }
        // The review's examples.
        assert_eq!(
            q("https://a.test/search?q=alice"),
            vec![("q".to_string(), "{str}".to_string())]
        );
        assert_eq!(
            q("https://a.test/x?tenant=acme-corp"),
            vec![("tenant".to_string(), "{str}".to_string())]
        );
        // A key that is not on the list keeps a plain word.
        assert_eq!(
            q("https://a.test/x?sort=updated_at&order=desc"),
            vec![
                ("sort".to_string(), "updated_at".to_string()),
                ("order".to_string(), "desc".to_string())
            ]
        );
    }

    #[test]
    fn query_keys_follow_the_path_segment_rule() {
        let keys = |url: &str| -> Vec<String> { q(url).into_iter().map(|(k, _)| k).collect() };
        assert_eq!(
            keys("https://a.test/x?per_page=1&include[]=a&a.b-c=1&Page=1&_x=1&x1=1&x123=1"),
            vec![
                "per_page",
                "include[]",
                "a.b-c",
                "{key}",
                "{key}",
                "x1",
                "{key}"
            ]
        );
        // A token-like key from the review, and a long key.
        assert_eq!(keys("https://a.test/x?Xk_fQmZpTHdhcGp=1"), vec!["{key}"]);
        assert_eq!(
            keys(&format!("https://a.test/x?{}=1", "a".repeat(33))),
            vec!["{key}"]
        );
        assert_eq!(
            keys(&format!("https://a.test/x?{}=1", "a".repeat(32))),
            vec!["a".repeat(32)]
        );
        // A key that is hidden never keeps a value, even a plain word.
        assert_eq!(
            q("https://a.test/x?Xk_fQmZpTHdhcGp=alice"),
            vec![("{key}".to_string(), "{str}".to_string())]
        );
    }

    #[test]
    fn a_username_as_a_path_word_is_a_known_residual() {
        // No rule can tell a lowercase username from API vocabulary; the
        // index's `limits` say so.
        assert_eq!(
            p("https://a.test/u/johnsmith/inbox").path,
            "/u/johnsmith/inbox"
        );
        assert_eq!(
            p("https://a.test/u/JohnSmith/inbox").path,
            "/u/{token}/inbox"
        );
        assert_eq!(
            p("https://a.test/u/john_smith420/inbox").path,
            "/u/{token}/inbox"
        );
    }

    #[test]
    fn hostile_urls_are_skipped() {
        for bad in [
            "https://user:pw@a.test/x",
            "https://user@a.test/x",
            "https://a.test/x\\y",
            "https://a.test\\@evil.test/",
            "https://a.test/x y",
            "https://a.test/x\n",
            "https://a.test/\u{e9}",
            "ftp://a.test/x",
            "javascript:alert(1)",
            "/relative/path",
            "https://",
            "https://:80/x",
            "https://a.test:/x",
            "https://a.test:80x/x",
            "https://[::1]/x",
            "https://.a.test/x",
            "https://a.test./x",
            "https://a_b.test/x",
        ] {
            assert!(parse(bad).is_none(), "{bad:?} should be skipped");
        }
        let long = format!("https://a.test/{}", "a".repeat(5000));
        assert!(parse(&long).is_none());
    }

    #[test]
    fn debug_hides_the_raw_path() {
        let a = p("https://a.test/secret-name-7777/x");
        assert!(!format!("{a:?}").contains("7777"));
        assert!(a.path_starts_with("/SECRET-name"));
        assert!(!a.path_starts_with("/login"));
    }
}
