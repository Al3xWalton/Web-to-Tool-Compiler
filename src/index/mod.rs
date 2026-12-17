//! The indexer's pure half: observed web requests in, an index of the app's
//! API out.
//!
//! The index holds URL patterns and JSON layouts, never values. A response
//! body is reduced to a [`Shape`] the moment it is handed to
//! [`IndexBuilder::request`] and the body is not kept; query values and path
//! ids become placeholders (see [`pattern`]); requests to origins other than
//! the app's are only counted. So the agent that reads `index.json` and
//! `index.md` cannot see a secret or the user's data.
//!
//! [`pattern`] and [`shape`] drive no browser. [`record`] is the Chrome half
//! that feeds the builder, and [`run`] is the whole `w2t-index` flow around it.

pub mod flow;
pub mod pattern;
pub mod record;
pub mod shape;

pub use flow::{Options, Summary, run};

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

pub use shape::Shape;

use crate::error::{Error, Result};

/// Characters of one shape shown in `index.md` before it is cut with `…`.
const SHAPE_CAP: usize = 600;
/// Most distinct endpoints kept; more are counted in `dropped_endpoints`.
const MAX_ENDPOINTS: usize = 5000;
/// Most kept query values per key.
const MAX_QUERY_VALUES: usize = 10;
/// Most selector candidates kept.
const MAX_SELECTORS: usize = 10;
/// Keys that make an object look like a person or account.
const NAME_KEYS: [&str; 9] = [
    "name",
    "display_name",
    "short_name",
    "sortable_name",
    "full_name",
    "username",
    "login_id",
    "email",
    "primary_email",
];

/// What the index promises, written into both outputs.
pub const LIMITS: [&str; 3] = [
    "Values are never recorded: only URL patterns and JSON layouts.",
    "Only what you browsed: an endpoint that was not requested is not listed.",
    "Requests to origins other than the app's are counted, nothing more.",
];

/// One query key of an endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QueryParam {
    /// The key as written (or `{key}` if it could carry data).
    pub key: String,
    /// Placeholders seen for its value: `{int}`, `{str}`.
    pub types: Vec<String>,
    /// Values that cannot carry data (`true`, `term`), at most 10.
    pub values: Vec<String>,
}

/// One endpoint: a method, an origin, a path pattern and a set of query keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Endpoint {
    /// Upper-case HTTP method.
    pub method: String,
    /// `scheme://host[:port]`.
    pub origin: String,
    /// The path pattern, such as `/api/v1/courses/{id}`.
    pub path: String,
    /// The query keys in the order first seen.
    pub query: Vec<QueryParam>,
    /// How many requests matched.
    pub count: u64,
    /// The statuses seen, ascending.
    pub statuses: Vec<u16>,
    /// The resource types seen (`XHR`, `Fetch`).
    pub resource_types: Vec<String>,
    /// The MIME types seen, without parameters.
    pub content_types: Vec<String>,
    /// The merged layout of its JSON responses, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape: Option<Shape>,
    /// The page pattern open when it was first seen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_page: Option<String>,
}

impl Endpoint {
    /// `origin/path?key&key`, for the table.
    fn display(&self) -> String {
        let mut s = format!("{}{}", self.origin, self.path);
        for (i, q) in self.query.iter().enumerate() {
            s.push(if i == 0 { '?' } else { '&' });
            s.push_str(&q.key);
        }
        s
    }
}

/// A page pattern that was loaded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Page {
    /// `origin/path` pattern.
    pub pattern: String,
    /// Loads seen.
    pub count: u64,
    /// The statuses seen, ascending.
    pub statuses: Vec<u16>,
    /// Whether its path starts with a sign-in path.
    pub sign_in: bool,
}

/// A GET JSON endpoint that looks like "who am I".
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WhoAmI {
    /// `scheme://host[:port]`.
    pub origin: String,
    /// The path pattern.
    pub path: String,
    /// Higher is likelier.
    pub score: u32,
}

/// An origin that is not the app's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OtherOrigin {
    /// `scheme://host[:port]`.
    pub origin: String,
    /// Requests seen.
    pub count: u64,
}

/// The finished index. Serializes to `index.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Index {
    /// Format version of this file.
    pub version: u32,
    /// What the index does and does not hold.
    pub limits: Vec<String>,
    /// The app's origins.
    pub app_origins: Vec<String>,
    /// When the first request was seen, RFC 3339 UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<String>,
    /// When the last request was seen, RFC 3339 UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
    /// URLs that did not parse and were skipped.
    pub skipped_urls: u64,
    /// Requests not kept because the endpoint cap was reached.
    pub dropped_endpoints: u64,
    /// The page patterns loaded.
    pub pages: Vec<Page>,
    /// The app's endpoints.
    pub endpoints: Vec<Endpoint>,
    /// Who-am-I candidates, likeliest first.
    pub who_am_i: Vec<WhoAmI>,
    /// Selectors on every signed-in page and on no sign-in page, plainest
    /// first.
    pub selectors: Vec<String>,
    /// Requests to other origins, counted only.
    pub other_origins: Vec<OtherOrigin>,
}

#[derive(Default)]
struct QueryAcc {
    types: BTreeSet<String>,
    values: Vec<String>,
}

struct EndpointAcc {
    query_order: Vec<String>,
    query: BTreeMap<String, QueryAcc>,
    count: u64,
    statuses: BTreeSet<u16>,
    resource_types: BTreeSet<String>,
    content_types: BTreeSet<String>,
    shape: Option<Shape>,
    first_page: Option<String>,
}

#[derive(Default)]
struct PageAcc {
    count: u64,
    statuses: BTreeSet<u16>,
    sign_in: bool,
}

/// Method, origin, path pattern, sorted query keys.
type EndpointKey = (String, String, String, Vec<String>);

/// Collects observed requests and reduces them as they arrive.
pub struct IndexBuilder {
    app_origins: BTreeSet<String>,
    sign_in_paths: Vec<String>,
    endpoints: BTreeMap<EndpointKey, EndpointAcc>,
    other: BTreeMap<String, u64>,
    pages: BTreeMap<String, PageAcc>,
    current_page: Option<String>,
    /// Per `landmarks` call: whether it was a sign-in page, and its selectors.
    landmarks: Vec<(bool, BTreeSet<String>)>,
    skipped: u64,
    dropped: u64,
    first: Option<u64>,
    last: Option<u64>,
}

impl IndexBuilder {
    /// A builder for an app. `app_origins` are URLs or origins of the app
    /// (an entry that does not parse is dropped, which leaves nothing
    /// counting as the app). `sign_in_paths` are path prefixes of sign-in
    /// pages, compared ignoring case.
    pub fn new(app_origins: Vec<String>, sign_in_paths: Vec<String>) -> Self {
        IndexBuilder {
            app_origins: app_origins
                .iter()
                .filter_map(|o| pattern::parse(o))
                .map(|p| p.origin)
                .collect(),
            sign_in_paths,
            endpoints: BTreeMap::new(),
            other: BTreeMap::new(),
            pages: BTreeMap::new(),
            current_page: None,
            landmarks: Vec::new(),
            skipped: 0,
            dropped: 0,
            first: None,
            last: None,
        }
    }

    fn touch(&mut self) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.first.get_or_insert(now);
        self.last = Some(now);
    }

    fn is_sign_in(&self, parsed: &pattern::Parsed) -> bool {
        self.sign_in_paths
            .iter()
            .any(|p| parsed.path_starts_with(p))
    }

    /// A page load. On an app origin it becomes the current page that later
    /// requests are first seen on.
    pub fn document(&mut self, url: &str, status: u16) {
        self.touch();
        let Some(parsed) = pattern::parse(url) else {
            self.skipped += 1;
            return;
        };
        if !self.app_origins.contains(&parsed.origin) {
            *self.other.entry(parsed.origin).or_default() += 1;
            return;
        }
        let page = format!("{}{}", parsed.origin, parsed.path);
        let sign_in = self.is_sign_in(&parsed);
        let acc = self.pages.entry(page.clone()).or_default();
        acc.count += 1;
        acc.statuses.insert(status);
        acc.sign_in = sign_in;
        self.current_page = Some(page);
    }

    /// One request. `json` is reduced to a layout at once and not kept.
    /// Requests to other origins keep only the origin's count.
    pub fn request(
        &mut self,
        method: &str,
        url: &str,
        resource_type: &str,
        status: u16,
        content_type: Option<&str>,
        json: Option<&Value>,
    ) {
        self.touch();
        let Some(parsed) = pattern::parse(url) else {
            self.skipped += 1;
            return;
        };
        if !self.app_origins.contains(&parsed.origin) {
            *self.other.entry(parsed.origin).or_default() += 1;
            return;
        }
        let Some(method) = clean_method(method) else {
            self.skipped += 1;
            return;
        };
        let mut keys: Vec<String> = parsed.query.iter().map(|(k, _)| k.clone()).collect();
        keys.sort();
        keys.dedup();
        let key = (method, parsed.origin.clone(), parsed.path.clone(), keys);
        if !self.endpoints.contains_key(&key) && self.endpoints.len() >= MAX_ENDPOINTS {
            self.dropped += 1;
            return;
        }
        let first_page = self.current_page.clone();
        let acc = self.endpoints.entry(key).or_insert_with(|| {
            let mut order = Vec::new();
            for (k, _) in &parsed.query {
                if !order.contains(k) {
                    order.push(k.clone());
                }
            }
            EndpointAcc {
                query_order: order,
                query: BTreeMap::new(),
                count: 0,
                statuses: BTreeSet::new(),
                resource_types: BTreeSet::new(),
                content_types: BTreeSet::new(),
                shape: None,
                first_page,
            }
        });
        acc.count += 1;
        acc.statuses.insert(status);
        acc.resource_types.insert(clean_token(resource_type));
        if let Some(mime) = content_type.map(clean_mime) {
            acc.content_types.insert(mime);
        }
        for (k, v) in &parsed.query {
            let q = acc.query.entry(k.clone()).or_default();
            match v {
                pattern::QueryValue::Kept(word) => {
                    if q.values.len() < MAX_QUERY_VALUES && !q.values.contains(word) {
                        q.values.push(word.clone());
                    }
                }
                other => {
                    q.types.insert(other.display());
                }
            }
        }
        if let Some(value) = json {
            let new = Shape::of(value);
            acc.shape = Some(match acc.shape.take() {
                None => new,
                Some(old) => shape::merge(&old, &new),
            });
        }
    }

    /// The CSS selectors seen on a page. Only pages on an app origin count;
    /// a selector that is not a plain selector (odd characters, over 120
    /// characters) is dropped.
    pub fn landmarks(&mut self, page_url: &str, selectors: Vec<String>) {
        let Some(parsed) = pattern::parse(page_url) else {
            self.skipped += 1;
            return;
        };
        if !self.app_origins.contains(&parsed.origin) {
            return;
        }
        let sign_in = self.is_sign_in(&parsed);
        let set = selectors.into_iter().filter(|s| selector_ok(s)).collect();
        self.landmarks.push((sign_in, set));
    }

    /// Finish: sort everything and pick the candidates.
    pub fn finish(self) -> Index {
        let selectors = self.selector_candidates();
        let mut endpoints: Vec<Endpoint> = Vec::new();
        for ((method, origin, path, _), acc) in self.endpoints {
            let query = acc
                .query_order
                .iter()
                .map(|k| {
                    let q = acc.query.get(k);
                    QueryParam {
                        key: k.clone(),
                        types: q
                            .map(|q| q.types.iter().cloned().collect())
                            .unwrap_or_default(),
                        values: q.map(|q| q.values.clone()).unwrap_or_default(),
                    }
                })
                .collect();
            endpoints.push(Endpoint {
                method,
                origin,
                path,
                query,
                count: acc.count,
                statuses: acc.statuses.into_iter().collect(),
                resource_types: acc.resource_types.into_iter().collect(),
                content_types: acc.content_types.into_iter().collect(),
                shape: acc.shape,
                first_page: acc.first_page,
            });
        }
        let mut who: Vec<(u64, WhoAmI)> = endpoints
            .iter()
            .filter(|e| e.method == "GET")
            .filter_map(|e| {
                let fields = e.shape.as_ref()?.object_fields()?;
                let has_id = fields.contains_key("id");
                let has_name = NAME_KEYS.iter().any(|k| fields.contains_key(*k));
                (has_id && has_name).then(|| {
                    (
                        e.count,
                        WhoAmI {
                            origin: e.origin.clone(),
                            path: e.path.clone(),
                            score: who_score(&e.path),
                        },
                    )
                })
            })
            .collect();
        who.sort_by(|(ca, a), (cb, b)| {
            b.score
                .cmp(&a.score)
                .then(cb.cmp(ca))
                .then_with(|| a.path.cmp(&b.path))
        });
        let pages = self
            .pages
            .into_iter()
            .map(|(pattern, p)| Page {
                pattern,
                count: p.count,
                statuses: p.statuses.into_iter().collect(),
                sign_in: p.sign_in,
            })
            .collect();
        Index {
            version: 1,
            limits: LIMITS.iter().map(|s| (*s).to_string()).collect(),
            app_origins: self.app_origins.into_iter().collect(),
            first_seen: self.first.map(rfc3339),
            last_seen: self.last.map(rfc3339),
            skipped_urls: self.skipped,
            dropped_endpoints: self.dropped,
            pages,
            endpoints,
            who_am_i: who.into_iter().map(|(_, w)| w).collect(),
            selectors,
            other_origins: self
                .other
                .into_iter()
                .map(|(origin, count)| OtherOrigin { origin, count })
                .collect(),
        }
    }

    /// On every signed-in page seen and on no sign-in page; at most 10,
    /// plainest first.
    fn selector_candidates(&self) -> Vec<String> {
        let signed: Vec<&BTreeSet<String>> = self
            .landmarks
            .iter()
            .filter(|(sign_in, _)| !sign_in)
            .map(|(_, s)| s)
            .collect();
        let Some((first, rest)) = signed.split_first() else {
            return Vec::new();
        };
        let mut out: Vec<String> = first
            .iter()
            .filter(|s| rest.iter().all(|set| set.contains(*s)))
            .filter(|s| {
                !self
                    .landmarks
                    .iter()
                    .any(|(sign_in, set)| *sign_in && set.contains(*s))
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| (plainness(a), a.len(), a).cmp(&(plainness(b), b.len(), b)));
        out.truncate(MAX_SELECTORS);
        out
    }
}

/// Upper-case letters only, at most 10 of them.
fn clean_method(m: &str) -> Option<String> {
    (!m.is_empty() && m.len() <= 10 && m.bytes().all(|b| b.is_ascii_alphabetic()))
        .then(|| m.to_ascii_uppercase())
}

/// A resource type as one safe word (`XHR`, `Fetch`), else `other`.
fn clean_token(t: &str) -> String {
    if !t.is_empty()
        && t.len() <= 32
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        t.to_string()
    } else {
        "other".into()
    }
}

/// The MIME type of a `Content-Type` value, without parameters; `other` if it
/// is not `type/subtype`.
fn clean_mime(ct: &str) -> String {
    let mime = ct
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let ok = mime.len() <= 100
        && mime.split_once('/').is_some_and(|(a, b)| {
            [a, b].iter().all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'+' | b'-'))
            })
        });
    if ok { mime } else { "other".into() }
}

/// A selector the recorder may send: short, with only the characters of
/// plain ids, tags and attribute tests.
fn selector_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 120
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'_' | b'-' | b'#' | b'.' | b'[' | b']' | b'=' | b'"' | b'\'' | b':' | b' '
                )
        })
}

/// 0: an id; 1: a tag with an attribute; 2: anything else.
fn plainness(s: &str) -> u8 {
    if s.starts_with('#') {
        0
    } else if s.contains('[') && s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
        1
    } else {
        2
    }
}

/// Segments of the path that make "who am I" likelier.
fn who_score(path: &str) -> u32 {
    path.split('/')
        .map(|seg| match seg {
            "self" | "me" | "profile" | "whoami" => 2,
            s if s.starts_with("current") => 2,
            "user" | "users" => 1,
            _ => 0,
        })
        .sum()
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
fn rfc3339(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

impl Index {
    /// `index.md`: a short header, the endpoints table, each shape, then the
    /// candidates and the other origins.
    pub fn to_markdown(&self) -> String {
        let mut md = String::from("# API index\n\n");
        let origins: Vec<String> = self.app_origins.iter().map(|o| format!("`{o}`")).collect();
        md.push_str(&format!("- App origins: {}\n", origins.join(", ")));
        match (&self.first_seen, &self.last_seen) {
            (Some(a), Some(b)) => md.push_str(&format!("- Window: {a} to {b}\n")),
            _ => md.push_str("- Window: nothing was recorded\n"),
        }
        if self.pages.is_empty() {
            md.push_str("- Pages visited: none\n");
        } else {
            md.push_str("- Pages visited:\n");
            for p in &self.pages {
                let note = if p.sign_in { ", sign-in" } else { "" };
                md.push_str(&format!("  - `{}` ({}x{note})\n", p.pattern, p.count));
            }
        }
        if self.skipped_urls > 0 {
            md.push_str(&format!(
                "- URLs skipped as unsafe or malformed: {}\n",
                self.skipped_urls
            ));
        }
        if self.dropped_endpoints > 0 {
            md.push_str(&format!(
                "- Requests dropped past the endpoint cap: {}\n",
                self.dropped_endpoints
            ));
        }
        for l in &self.limits {
            md.push_str(&format!("- {l}\n"));
        }

        md.push_str("\n## Endpoints\n\n| Method | Pattern | Count | Statuses | Type |\n|---|---|---|---|---|\n");
        for e in &self.endpoints {
            let statuses: Vec<String> = e.statuses.iter().map(u16::to_string).collect();
            let kind = if e.content_types.is_empty() {
                &e.resource_types
            } else {
                &e.content_types
            };
            md.push_str(&format!(
                "| {} | `{}` | {} | {} | {} |\n",
                e.method,
                cell(&e.display()),
                e.count,
                statuses.join(", "),
                cell(&kind.join(", "))
            ));
        }

        md.push_str("\n## Shapes\n");
        for e in self
            .endpoints
            .iter()
            .filter(|e| e.shape.is_some() || !e.query.is_empty())
        {
            md.push_str(&format!(
                "\n### {} `{}`\n\n",
                e.method,
                cell(&format!("{}{}", e.origin, e.path))
            ));
            if let Some(page) = &e.first_page {
                md.push_str(&format!("First seen on `{page}`.\n\n"));
            }
            for q in &e.query {
                let mut vals: Vec<String> = q.types.clone();
                vals.extend(q.values.iter().cloned());
                md.push_str(&format!("- query `{}`: {}\n", q.key, vals.join(", ")));
            }
            if !e.query.is_empty() {
                md.push('\n');
            }
            if let Some(shape) = &e.shape {
                md.push_str(&format!("`{}`\n", shape.compact(SHAPE_CAP)));
            }
        }

        md.push_str("\n## Who-am-I candidates\n\n");
        if self.who_am_i.is_empty() {
            md.push_str("None.\n");
        }
        for w in &self.who_am_i {
            md.push_str(&format!(
                "- `GET {}{}` (score {})\n",
                w.origin, w.path, w.score
            ));
        }
        md.push_str("\n## Selector candidates\n\n");
        if self.selectors.is_empty() {
            md.push_str("None.\n");
        }
        for s in &self.selectors {
            md.push_str(&format!("- `{s}`\n"));
        }
        md.push_str("\n## Other origins\n\n");
        if self.other_origins.is_empty() {
            md.push_str("None.\n");
        }
        for o in &self.other_origins {
            md.push_str(&format!("- `{}`: {} requests\n", o.origin, o.count));
        }
        md
    }

    /// Write `index.json` (pretty) and `index.md` into `dir`, both mode 0600.
    /// `dir` is created with mode 0700 if missing.
    pub fn write(&self, dir: &Path) -> Result<()> {
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |source| Error::Io { path, source }
        };
        create_private_dir(dir).map_err(io(dir))?;
        let json = serde_json::to_string_pretty(self).map_err(|e| Error::Decode {
            what: "the index".into(),
            detail: e.to_string(),
        })?;
        let json_path = dir.join("index.json");
        write_private(&json_path, json.as_bytes()).map_err(io(&json_path))?;
        let md_path = dir.join("index.md");
        write_private(&md_path, self.to_markdown().as_bytes()).map_err(io(&md_path))
    }
}

/// A table cell or code span can't hold `|` or a backtick.
fn cell(s: &str) -> String {
    s.replace(['|', '`'], "")
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut file = opts.open(path)?;
    // A file that already existed keeps its old mode through `open`.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(bytes)
}

#[cfg(test)]
mod tests;
