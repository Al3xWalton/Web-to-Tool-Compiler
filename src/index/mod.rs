//! The indexer's pure half: observed web requests in, an index of the app's
//! API out.
//!
//! The index holds URL patterns, JSON layouts and the structure of HTML pages,
//! never values. A response
//! body is reduced to a [`Shape`] the moment it is handed to
//! [`IndexBuilder::request`] and the body is not kept; query values and path
//! ids become placeholders (see [`pattern`]); requests to origins other than
//! the app's are counted, and only their fetch/XHR JSON is recorded. So the
//! agent that reads `index.json` and `index.md` cannot see a secret or the
//! user's data.
//!
//! One thing reads values, in memory only: [`sources`] hashes header, cookie,
//! storage and JSON values to find where a header's value comes from, and
//! keeps only the match.
//!
//! A server-rendered page is reduced the same way, to tables, lists and
//! headings with short plain labels only (see [`html`]).
//!
//! [`pattern`], [`shape`] and [`html`] drive no browser. [`record`] is the Chrome half
//! that feeds the builder, [`crawl`] follows the app's links once the user has
//! signed in, and [`run`] is the whole `w2t-index` flow around it.

pub mod crawl;
pub mod flow;
pub mod html;
pub mod pattern;
pub mod record;
pub mod shape;
pub mod sources;

pub use flow::{Options, Summary, run};

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

pub use shape::Shape;
pub use sources::{HeaderHash, QueryHash, QuerySource, Source, SourceKind, Sources, StorageEntry};

use crate::error::{Error, Result};

/// Characters of one shape shown in `index.md` before it is cut with `…`.
const SHAPE_CAP: usize = 600;
/// Most distinct endpoints kept; more are counted in `dropped_endpoints`.
const MAX_ENDPOINTS: usize = 5000;
/// Most kept query values per key.
const MAX_QUERY_VALUES: usize = 10;
/// Request header names kept per endpoint; the rest are counted.
const MAX_HEADER_NAMES: usize = 20;
/// Most selector candidates kept.
const MAX_SELECTORS: usize = 10;
/// Most distinct page patterns kept; more are counted in `dropped_pages`.
const MAX_PAGES: usize = 500;
/// Most page layouts kept; more are counted in `dropped_page_shapes`.
const MAX_PAGE_SHAPES: usize = 200;
/// Characters of one page layout shown in `index.md` before it is cut.
const PAGE_LAYOUT_CAP: usize = 4000;
/// Most landmark selectors kept per page.
const MAX_LANDMARKS_PER_PAGE: usize = 100;
/// Most other origins listed; requests to the rest are counted in
/// `dropped_other_origins`.
const MAX_OTHER_ORIGINS: usize = 50;
/// Most JSON endpoints kept for one origin that is not the app's; more are
/// counted in `dropped_other_endpoints`.
const MAX_OTHER_ENDPOINTS: usize = 100;
/// Most endpoints of other origins kept only for their query values (they
/// stay only if one of those values was explained).
const MAX_QUERY_ONLY_ENDPOINTS: usize = 50;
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
pub const LIMITS: [&str; 12] = [
    "Values are never recorded: only URL patterns and JSON layouts.",
    "Header, cookie, storage and query values are read in memory only, to find where a header or query value comes from; no value is stored.",
    "Only what was visited: an endpoint that was not requested is not listed.",
    "Opening a page counts as viewing it: the app may mark items read or log the visit in its activity records.",
    "Exploration follows links and data-* page addresses only; anything reachable only through a script or a form is missed, and the agent reports it.",
    "HTML pages are described by structure and short plain labels only; other text is recorded as a type.",
    "Page layouts list which element and attribute hold each page address (its pattern, never the value).",
    "JSON is recorded from every origin the app's pages call.",
    "Pages and non-JSON requests of other origins are only counted.",
    "Words in URL paths and JSON field names are kept when they look like API vocabulary; a username or slug in a path may still show.",
    "Query values are kept only as short lowercase words, never for keys that can carry text or a secret.",
    "While Chrome is open, other programs on this computer can reach it; close it when done.",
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
    /// Where the values of its query keys came from, by key: a source for the
    /// whole value, or for one space-separated part of it. Never a value.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub query_sources: BTreeMap<String, Vec<QuerySource>>,
    /// The request headers the page's scripts sent, by name, at most 20;
    /// browser-standard ones are left out. Each says where its value came
    /// from, if that was found (never the value).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub request_headers: BTreeMap<String, HeaderInfo>,
    /// How many times a header name beyond the cap was seen (not distinct names).
    #[serde(skip_serializing_if = "is_zero")]
    pub request_headers_more: u64,
    /// The page pattern open when it was first seen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_page: Option<String>,
}

/// What is known about one request header, besides its name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct HeaderInfo {
    /// Where its value came from: a JSON path in a response, a cookie or a
    /// browser-storage entry. Absent when nothing matched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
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

/// A selector candidate and how many signed-in pages it was seen on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelectorShare {
    /// The selector.
    pub selector: String,
    /// The signed-in page patterns it is on.
    pub pages: u64,
    /// The signed-in page patterns counted: with a landmark and a 2xx load.
    pub of: u64,
}

/// The layout of one server-rendered page pattern, merged over its visits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PageLayout {
    /// Upper-case HTTP method.
    pub method: String,
    /// `origin/path` pattern, as in [`Page`].
    pub pattern: String,
    /// Bodies read.
    pub visits: u64,
    /// What the page looks like.
    pub shape: html::PageShape,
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
    /// Page loads not kept because the page cap was reached.
    pub dropped_pages: u64,
    /// Landmark selectors not kept because a page or the page cap was full.
    pub dropped_landmarks: u64,
    /// Requests to other origins past the cap on listed origins.
    pub dropped_other_origins: u64,
    /// Requests lost because too many were in flight at once.
    pub dropped_requests: u64,
    /// JSON endpoints of other origins not kept because of the cap per origin.
    #[serde(skip_serializing_if = "is_zero")]
    pub dropped_other_endpoints: u64,
    /// Values not compared because too many were seen.
    #[serde(skip_serializing_if = "is_zero")]
    pub dropped_source_values: u64,
    /// Page layouts not kept because the layout cap was reached.
    #[serde(skip_serializing_if = "is_zero")]
    pub dropped_page_shapes: u64,
    /// The page patterns loaded.
    pub pages: Vec<Page>,
    /// The layouts of the server-rendered pages, by method and URL pattern.
    pub page_shapes: Vec<PageLayout>,
    /// The app's endpoints.
    pub endpoints: Vec<Endpoint>,
    /// Who-am-I candidates, likeliest first.
    pub who_am_i: Vec<WhoAmI>,
    /// Selectors on most signed-in pages (80% or more) and on no sign-in
    /// page, highest share first, then plainest.
    pub selectors: Vec<SelectorShare>,
    /// Requests to other origins, counted. Their JSON endpoints are in
    /// `endpoints`.
    pub other_origins: Vec<OtherOrigin>,
    /// The browser storage seen on the app's pages: area, key pattern and the
    /// shape of the value (never the value).
    pub storage: Vec<StorageEntry>,
    /// Storage entries past the cap of 60.
    #[serde(skip_serializing_if = "is_zero")]
    pub storage_more: u64,
    /// What the exploration did; absent when it was not run (`--no-crawl`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crawl: Option<crawl::Crawl>,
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
    headers: BTreeSet<String>,
    headers_more: u64,
    first_page: Option<String>,
    /// Kept only for its query values: a request of another origin that is not
    /// a JSON `fetch`/`XHR`. Dropped at the end unless one was explained.
    query_only: bool,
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
    /// Per page pattern: whether it was a sign-in page, and the selectors seen
    /// on it over all its loads.
    landmarks: BTreeMap<String, (bool, BTreeSet<String>)>,
    /// Merged HTML layouts, by method and page pattern, with their visits.
    page_shapes: BTreeMap<(String, String), (u64, html::PageShape)>,
    dropped_page_shapes: u64,
    skipped: u64,
    dropped: u64,
    dropped_pages: u64,
    dropped_landmarks: u64,
    dropped_other: u64,
    dropped_requests: u64,
    dropped_other_endpoints: u64,
    sources: Sources,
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
            landmarks: BTreeMap::new(),
            page_shapes: BTreeMap::new(),
            dropped_page_shapes: 0,
            skipped: 0,
            dropped: 0,
            dropped_pages: 0,
            dropped_landmarks: 0,
            dropped_other: 0,
            dropped_requests: 0,
            dropped_other_endpoints: 0,
            sources: Sources::new(),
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
        parsed.is_sign_in(&self.sign_in_paths)
    }

    /// Counts a request to an origin that is not the app's. The origin is
    /// shown with every host label that holds a digit as `{n}`; at most
    /// [`MAX_OTHER_ORIGINS`] are listed.
    fn count_other(&mut self, origin: &str) {
        let shown = other_origin(origin);
        if !self.other.contains_key(&shown) && self.other.len() >= MAX_OTHER_ORIGINS {
            self.dropped_other += 1;
            return;
        }
        *self.other.entry(shown).or_default() += 1;
    }

    /// The run's hasher, for hashing values before the builder is locked.
    pub fn hasher(&self) -> std::collections::hash_map::RandomState {
        self.sources.hasher()
    }

    /// The origin an endpoint is listed under: the app's as it is, any other
    /// with the host-label rule of [`other_origin`].
    fn endpoint_origin(&self, origin: &str) -> String {
        if self.app_origins.contains(origin) {
            origin.to_owned()
        } else {
            other_origin(origin)
        }
    }

    /// The endpoint key of a request, as [`IndexBuilder::request`] makes it.
    fn endpoint_key(&self, method: &str, url: &str) -> Option<EndpointKey> {
        let parsed = pattern::parse(url)?;
        let method = clean_method(method)?;
        let mut keys: Vec<String> = parsed.query.iter().map(|(k, _)| k.clone()).collect();
        keys.sort();
        keys.dedup();
        Some((
            method,
            self.endpoint_origin(&parsed.origin),
            parsed.path,
            keys,
        ))
    }

    /// Notes requests the recorder lost before they finished (too many in
    /// flight at once).
    pub fn lost_in_flight(&mut self, n: u64) {
        self.dropped_requests += n;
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
            self.count_other(&parsed.origin);
            return;
        }
        let page = format!("{}{}", parsed.origin, parsed.path);
        let sign_in = self.is_sign_in(&parsed);
        if !self.pages.contains_key(&page) && self.pages.len() >= MAX_PAGES {
            self.dropped_pages += 1;
            self.current_page = None;
            return;
        }
        let acc = self.pages.entry(page.clone()).or_default();
        acc.count += 1;
        acc.statuses.insert(status);
        acc.sign_in = sign_in;
        self.current_page = Some(page);
    }

    /// One request. `json` is reduced to a layout at once and not kept (its
    /// strings are hashed for [`sources`], never stored). A request to
    /// another origin is counted; it is recorded as an endpoint only when it
    /// is a `Fetch` or `XHR` with a JSON body, at most 100 endpoints per
    /// origin.
    pub fn request(
        &mut self,
        method: &str,
        url: &str,
        resource_type: &str,
        status: u16,
        content_type: Option<&str>,
        json: Option<&Value>,
    ) {
        self.request_with_query(
            method,
            url,
            resource_type,
            status,
            content_type,
            json,
            false,
        );
    }

    /// [`IndexBuilder::request`], where `has_query` says the request carried
    /// query values that were hashed (see [`IndexBuilder::explain_query`]). A
    /// `fetch`/`XHR` or page load of another origin with such values is kept
    /// as an endpoint too, until the end, when it stays only if one of its
    /// values was explained (at most 50 such endpoints).
    #[allow(clippy::too_many_arguments)]
    pub fn request_with_query(
        &mut self,
        method: &str,
        url: &str,
        resource_type: &str,
        status: u16,
        content_type: Option<&str>,
        json: Option<&Value>,
        has_query: bool,
    ) {
        self.touch();
        let Some(parsed) = pattern::parse(url) else {
            self.skipped += 1;
            return;
        };
        let app = self.app_origins.contains(&parsed.origin);
        let json_call = json.is_some() && matches!(resource_type, "Fetch" | "XHR");
        let query_only = !app && !json_call;
        if !app {
            self.count_other(&parsed.origin);
            if query_only && !(has_query && matches!(resource_type, "Fetch" | "XHR" | "Document")) {
                return;
            }
        }
        let Some(method) = clean_method(method) else {
            self.skipped += 1;
            return;
        };
        let mut keys: Vec<String> = parsed.query.iter().map(|(k, _)| k.clone()).collect();
        keys.sort();
        keys.dedup();
        let origin = self.endpoint_origin(&parsed.origin);
        let key = (method.clone(), origin.clone(), parsed.path.clone(), keys);
        if !self.endpoints.contains_key(&key) {
            if self.endpoints.len() >= MAX_ENDPOINTS {
                self.dropped += 1;
                return;
            }
            if query_only {
                let kept = self.endpoints.values().filter(|a| a.query_only).count();
                if kept >= MAX_QUERY_ONLY_ENDPOINTS {
                    return;
                }
            } else if !app
                && self
                    .endpoints
                    .iter()
                    .filter(|(k, a)| k.1 == origin && !a.query_only)
                    .count()
                    >= MAX_OTHER_ENDPOINTS
            {
                self.dropped_other_endpoints += 1;
                return;
            }
        }
        if let Some(value) = json {
            self.sources.add_json(&method, &origin, &parsed.path, value);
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
                headers: BTreeSet::new(),
                headers_more: 0,
                first_page,
                query_only,
            }
        });
        acc.query_only &= query_only;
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

    /// A server-rendered page body: reduced to a layout at once and not kept.
    /// Only pages on an app origin count. Use [`IndexBuilder::page_shape`]
    /// when the body was already parsed.
    pub fn html(&mut self, method: &str, url: &str, body: &str) {
        let shape = html::PageShape::of(body, url);
        self.page_shape(method, url, shape);
    }

    /// The layout of a page already reduced by [`html::PageShape::of`], merged
    /// into the layout of its method and page pattern. At most 200 patterns
    /// are kept.
    pub fn page_shape(&mut self, method: &str, url: &str, shape: html::PageShape) {
        let Some(parsed) = pattern::parse(url) else {
            self.skipped += 1;
            return;
        };
        if !self.app_origins.contains(&parsed.origin) {
            return;
        }
        let Some(method) = clean_method(method) else {
            self.skipped += 1;
            return;
        };
        let key = (method, format!("{}{}", parsed.origin, parsed.path));
        if !self.page_shapes.contains_key(&key) && self.page_shapes.len() >= MAX_PAGE_SHAPES {
            self.dropped_page_shapes += 1;
            return;
        }
        match self.page_shapes.get_mut(&key) {
            Some((visits, mine)) => {
                *visits += 1;
                mine.merge(&shape);
            }
            None => {
                self.page_shapes.insert(key, (1, shape));
            }
        }
    }

    /// The header names of a request already given to [`IndexBuilder::request`].
    /// `names` come from [`record::header_names`]; each is checked again here
    /// ([`header_name_ok`]). A request to an unknown endpoint is ignored.
    pub fn request_headers(&mut self, method: &str, url: &str, names: &[String]) {
        let Some(key) = self.endpoint_key(method, url) else {
            return;
        };
        let Some(acc) = self.endpoints.get_mut(&key) else {
            return;
        };
        for name in names.iter().filter(|n| header_name_ok(n)) {
            if acc.headers.contains(name) {
                continue;
            }
            if acc.headers.len() < MAX_HEADER_NAMES {
                acc.headers.insert(name.clone());
            } else {
                acc.headers_more += 1;
            }
        }
    }

    /// The hashed header values of a request already given to
    /// [`IndexBuilder::request`], for finding where each value comes from. A
    /// request to an unknown endpoint is ignored.
    pub fn explain_headers(&mut self, method: &str, url: &str, headers: &[HeaderHash]) {
        let Some(key) = self.endpoint_key(method, url) else {
            return;
        };
        if self.endpoints.contains_key(&key) {
            let pattern = format!("{}{}", key.1, key.2);
            self.sources.add_headers(&key.0, &pattern, headers);
        }
    }

    /// The hashed query values of a request already given to
    /// [`IndexBuilder::request_with_query`], for finding where each value
    /// comes from. A request to an unknown endpoint is ignored.
    pub fn explain_query(&mut self, method: &str, url: &str, values: &[QueryHash]) {
        let Some(key) = self.endpoint_key(method, url) else {
            return;
        };
        if self.endpoints.contains_key(&key) {
            let pattern = format!("{}{}", key.1, key.2);
            self.sources.add_query(&key.0, &pattern, values);
        }
    }

    /// Cookies of the app, read in memory only: hashed, never kept.
    pub fn cookies<'a>(&mut self, cookies: impl IntoIterator<Item = (&'a str, &'a str)>) {
        for (name, value) in cookies {
            self.sources.add_cookie(name, value);
        }
    }

    /// Browser-storage entries `(area, key, value)` of a page of the app, read
    /// in memory only: hashed, and kept as a key pattern and a shape.
    pub fn storage<'a>(&mut self, entries: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) {
        for (area, key, value) in entries {
            self.sources.add_storage(area, key, value);
        }
    }

    /// The landmark selectors seen on a page. Only pages on an app origin
    /// count; a selector that is not one of the forms the recorder can make
    /// (see [`selector_ok`]) is dropped. They are kept as a set per page
    /// pattern, at most 100 each, and for at most 500 patterns.
    pub fn landmarks(&mut self, page_url: &str, selectors: Vec<String>) {
        let Some(parsed) = pattern::parse(page_url) else {
            self.skipped += 1;
            return;
        };
        if !self.app_origins.contains(&parsed.origin) {
            return;
        }
        let sign_in = self.is_sign_in(&parsed);
        let page = format!("{}{}", parsed.origin, parsed.path);
        if !self.landmarks.contains_key(&page) && self.landmarks.len() >= MAX_PAGES {
            self.dropped_landmarks += selectors.len() as u64;
            return;
        }
        let entry = self.landmarks.entry(page).or_default();
        entry.0 |= sign_in;
        for s in selectors.into_iter().filter(|s| selector_ok(s)) {
            if entry.1.contains(&s) {
                continue;
            }
            if entry.1.len() >= MAX_LANDMARKS_PER_PAGE {
                self.dropped_landmarks += 1;
            } else {
                entry.1.insert(s);
            }
        }
    }

    /// Finish: sort everything and pick the candidates.
    pub fn finish(self) -> Index {
        let selectors = self.selector_candidates();
        let mut endpoints: Vec<Endpoint> = Vec::new();
        for ((method, origin, path, _), acc) in self.endpoints {
            let pattern = format!("{origin}{path}");
            let request_headers = acc
                .headers
                .iter()
                .map(|name| {
                    let source = self.sources.explain(&method, &pattern, name);
                    (name.clone(), HeaderInfo { source })
                })
                .collect();
            let query_sources: BTreeMap<String, Vec<QuerySource>> = acc
                .query_order
                .iter()
                .filter_map(|k| {
                    let found = self.sources.explain_query(&method, &pattern, k);
                    (!found.is_empty()).then(|| (k.clone(), found))
                })
                .collect();
            if acc.query_only && query_sources.is_empty() {
                continue;
            }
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
                query_sources,
                request_headers,
                request_headers_more: acc.headers_more,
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
        let (storage, storage_more) = self.sources.layouts();
        Index {
            version: 1,
            limits: LIMITS.iter().map(|s| (*s).to_string()).collect(),
            app_origins: self.app_origins.into_iter().collect(),
            first_seen: self.first.map(rfc3339),
            last_seen: self.last.map(rfc3339),
            skipped_urls: self.skipped,
            dropped_endpoints: self.dropped,
            dropped_pages: self.dropped_pages,
            dropped_landmarks: self.dropped_landmarks,
            dropped_other_origins: self.dropped_other,
            dropped_requests: self.dropped_requests,
            dropped_other_endpoints: self.dropped_other_endpoints,
            dropped_source_values: self.sources.skipped(),
            dropped_page_shapes: self.dropped_page_shapes,
            pages,
            page_shapes: self
                .page_shapes
                .into_iter()
                .map(|((method, pattern), (visits, shape))| PageLayout {
                    method,
                    pattern,
                    visits,
                    shape,
                })
                .collect(),
            endpoints,
            who_am_i: who.into_iter().map(|(_, w)| w).collect(),
            selectors,
            other_origins: self
                .other
                .into_iter()
                .map(|(origin, count)| OtherOrigin { origin, count })
                .collect(),
            storage,
            storage_more,
            crawl: None,
        }
    }

    /// Selectors on at least 80% of the signed-in page patterns that have a
    /// landmark and loaded with a 2xx status, and on no sign-in page.
    /// Needs two such patterns. Highest share first, then plainest.
    fn selector_candidates(&self) -> Vec<SelectorShare> {
        let counted: Vec<&BTreeSet<String>> = self
            .landmarks
            .iter()
            .filter(|(page, (sign_in, set))| {
                !sign_in
                    && !set.is_empty()
                    && self
                        .pages
                        .get(*page)
                        .is_some_and(|p| p.statuses.iter().any(|s| (200..300).contains(s)))
            })
            .map(|(_, (_, set))| set)
            .collect();
        let n = counted.len() as u64;
        if n < 2 {
            return Vec::new();
        }
        let mut seen: BTreeMap<&String, u64> = BTreeMap::new();
        for set in &counted {
            for s in *set {
                *seen.entry(s).or_default() += 1;
            }
        }
        let mut out: Vec<SelectorShare> = seen
            .into_iter()
            // pages / n >= 0.8, in integers.
            .filter(|(_, pages)| pages * 5 >= n * 4)
            .filter(|(s, _)| {
                !self
                    .landmarks
                    .values()
                    .any(|(sign_in, set)| *sign_in && set.contains(*s))
            })
            .map(|(s, pages)| SelectorShare {
                selector: s.clone(),
                pages,
                of: n,
            })
            .collect();
        out.sort_by(|a, b| {
            let (x, y) = (&a.selector, &b.selector);
            b.pages
                .cmp(&a.pages)
                .then((plainness(x), x.len(), x).cmp(&(plainness(y), y.len(), y)))
        });
        out.truncate(MAX_SELECTORS);
        out
    }
}

/// Upper-case letters only, at most 10 of them.
fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A header name that can be written down: lower case, `^[a-z0-9][a-z0-9-]{0,39}$`.
fn header_name_ok(n: &str) -> bool {
    let b = n.as_bytes();
    (1..=40).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Names the tool may need to send itself: `authorization`, and anything with
/// `csrf`, `xsrf` or `token` in it.
fn token_like(n: &str) -> bool {
    n == "authorization" || ["csrf", "xsrf", "token"].iter().any(|w| n.contains(w))
}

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

/// The MIME type of a `Content-Type` value, reduced to a short fixed set so a
/// crafted type cannot carry text: `application/json`,
/// `application/*+json`, `text/html`, `text/plain`, `text/other` or `other`.
fn clean_mime(ct: &str) -> String {
    let mime = ct
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match mime.split_once('/') {
        _ if mime == "application/json" || mime == "text/html" || mime == "text/plain" => mime,
        Some(("application", sub)) if sub.ends_with("+json") => "application/*+json".into(),
        Some(("text", _)) => "text/other".into(),
        _ => "other".into(),
    }
}

/// A selector the recorder can produce: one of the five landmark tags, a
/// `[role="…"]` of one of the four landmark roles, or a `#id` of a plain id
/// (see [`record::landmark_ok`]).
fn selector_ok(s: &str) -> bool {
    record::landmark_ok(s)
}

/// 0: an id; 1: a role; 2: a tag.
fn plainness(s: &str) -> u8 {
    if s.starts_with('#') {
        0
    } else if s.starts_with('[') {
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
        let origins: Vec<String> = self
            .app_origins
            .iter()
            .map(|o| format!("`{}`", cell(o)))
            .collect();
        md.push_str(&format!("- App origins: {}\n", origins.join(", ")));
        match (&self.first_seen, &self.last_seen) {
            (Some(a), Some(b)) => md.push_str(&format!("- Window: {} to {}\n", cell(a), cell(b))),
            _ => md.push_str("- Window: nothing was recorded\n"),
        }
        if self.pages.is_empty() {
            md.push_str("- Pages visited: none\n");
        } else {
            md.push_str("- Pages visited:\n");
            for p in &self.pages {
                let note = if p.sign_in { ", sign-in" } else { "" };
                md.push_str(&format!(
                    "  - `{}` ({}x{note})\n",
                    cell(&p.pattern),
                    p.count
                ));
            }
        }
        if self.skipped_urls > 0 {
            md.push_str(&format!(
                "- URLs skipped as unsafe or malformed: {}\n",
                self.skipped_urls
            ));
        }
        for (what, n) in [
            (
                "Requests dropped past the endpoint cap",
                self.dropped_endpoints,
            ),
            ("Page loads dropped past the page cap", self.dropped_pages),
            (
                "Landmarks dropped past the landmark caps",
                self.dropped_landmarks,
            ),
            (
                "Requests to other origins past the origin cap",
                self.dropped_other_origins,
            ),
            (
                "Requests lost while too many were in flight",
                self.dropped_requests,
            ),
            (
                "Page layouts dropped past the layout cap",
                self.dropped_page_shapes,
            ),
            (
                "JSON endpoints of other origins dropped past the cap per origin",
                self.dropped_other_endpoints,
            ),
            (
                "Values not compared for header sources (too many)",
                self.dropped_source_values,
            ),
        ] {
            if n > 0 {
                md.push_str(&format!("- {what}: {n}\n"));
            }
        }
        if let Some(c) = &self.crawl {
            md.push_str(&format!(
                "- Exploration: {} pages of {} kinds followed by link; {} links skipped as unsafe, {} past the limit per kind; stopped because {}\n",
                c.pages_visited,
                c.kinds,
                c.skipped_unsafe,
                c.skipped_full,
                c.stopped_because.words()
            ));
        }
        for l in &self.limits {
            md.push_str(&format!("- {}\n", cell(l)));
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
                cell(&e.method),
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
            .filter(|e| e.shape.is_some() || !e.query.is_empty() || !e.request_headers.is_empty())
        {
            md.push_str(&format!(
                "\n### {} `{}`\n\n",
                cell(&e.method),
                cell(&format!("{}{}", e.origin, e.path))
            ));
            if let Some(page) = &e.first_page {
                md.push_str(&format!("First seen on `{}`.\n\n", cell(page)));
            }
            for q in &e.query {
                let mut vals: Vec<String> = q.types.clone();
                vals.extend(q.values.iter().cloned());
                md.push_str(&format!(
                    "- query `{}`: {}\n",
                    cell(&q.key),
                    cell(&vals.join(", "))
                ));
            }
            for (key, found) in &e.query_sources {
                for q in found {
                    let part = q.part.map_or_else(String::new, |n| format!(" (part {n})"));
                    md.push_str(&format!(
                        "- query `{}`{part} \u{2190} {}\n",
                        cell(key),
                        source_text(&q.source)
                    ));
                }
            }
            if !e.query.is_empty() {
                md.push('\n');
            }
            if let Some(shape) = &e.shape {
                md.push_str(&format!("`{}`\n", cell(&shape.compact(SHAPE_CAP))));
            }
            if !e.request_headers.is_empty() {
                let list: Vec<String> = e
                    .request_headers
                    .keys()
                    .map(|h| {
                        let h = cell(h);
                        if token_like(&h) {
                            format!("`{h}` (the app's scripts send this; the tool may need it)")
                        } else {
                            format!("`{h}`")
                        }
                    })
                    .collect();
                let more = if e.request_headers_more > 0 {
                    format!(" (and {} more sightings)", e.request_headers_more)
                } else {
                    String::new()
                };
                md.push_str(&format!("\nRequest headers: {}{more}\n", list.join(", ")));
                let sourced: Vec<(&String, &Source)> = e
                    .request_headers
                    .iter()
                    .filter_map(|(name, info)| Some((name, info.source.as_ref()?)))
                    .collect();
                if !sourced.is_empty() {
                    md.push('\n');
                }
                for (name, source) in sourced {
                    md.push_str(&format!(
                        "- `{}` \u{2190} {}\n",
                        cell(name),
                        source_text(source)
                    ));
                }
            }
        }

        md.push_str("\n## Browser storage\n\n");
        if self.storage.is_empty() {
            md.push_str("None.\n");
        }
        for entry in &self.storage {
            md.push_str(&format!(
                "- {} `{}`: `{}`\n",
                cell(&entry.area),
                cell(&entry.key),
                cell(&entry.shape.compact(SHAPE_CAP))
            ));
        }
        if self.storage_more > 0 {
            md.push_str(&format!(
                "- ... and {} more entries past the cap\n",
                self.storage_more
            ));
        }

        md.push_str("\n## Page layouts\n");
        if self.page_shapes.is_empty() {
            md.push_str("\nNone.\n");
        }
        for p in &self.page_shapes {
            md.push_str(&format!(
                "\n### {} `{}` ({} visits)\n\n",
                cell(&p.method),
                cell(&p.pattern),
                p.visits
            ));
            let block = html::markdown(&p.shape);
            if block.len() > PAGE_LAYOUT_CAP {
                let cut = (0..=PAGE_LAYOUT_CAP)
                    .rev()
                    .find(|i| block.is_char_boundary(*i))
                    .unwrap_or(0);
                let cut = block[..cut].rfind('\n').unwrap_or(cut);
                md.push_str(&block[..cut]);
                md.push_str("\n- ... cut; the full layout is in index.json\n");
            } else {
                md.push_str(&block);
            }
        }

        md.push_str("\n## Who-am-I candidates\n\n");
        if self.who_am_i.is_empty() {
            md.push_str("None.\n");
        }
        for w in &self.who_am_i {
            md.push_str(&format!(
                "- `GET {}{}` (score {})\n",
                cell(&w.origin),
                cell(&w.path),
                w.score
            ));
        }
        md.push_str("\n## Selector candidates\n\n");
        if self.selectors.is_empty() {
            md.push_str("None.\n");
        }
        for s in &self.selectors {
            md.push_str(&format!(
                "- `{}`: on {} of {} signed-in pages\n",
                cell(&s.selector),
                s.pages,
                s.of
            ));
        }
        md.push_str("\n## Other origins\n\n");
        if self.other_origins.is_empty() {
            md.push_str("None.\n");
        }
        for o in &self.other_origins {
            md.push_str(&format!("- `{}`: {} requests\n", cell(&o.origin), o.count));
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
        refuse_symlink(dir)?;
        create_private_dir(dir).map_err(io(dir))?;
        let json_path = dir.join("index.json");
        let md_path = dir.join("index.md");
        refuse_symlink(&json_path)?;
        refuse_symlink(&md_path)?;
        let json = serde_json::to_string_pretty(self).map_err(|e| Error::Decode {
            what: "the index".into(),
            detail: e.to_string(),
        })?;
        write_private(&json_path, json.as_bytes()).map_err(io(&json_path))?;
        write_private(&md_path, self.to_markdown().as_bytes()).map_err(io(&md_path))
    }
}

/// Refuses a path that is a symbolic link, so the index is never written
/// through a link to somewhere else. A path that does not exist is fine.
pub(crate) fn refuse_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(Error::Index {
            reason: format!("{} is a symbolic link", path.display()),
            next: "Pass a real folder to --out, or remove the link, and run w2t-index again."
                .to_owned(),
        }),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// An origin as listed under "other origins": every host label that holds a
/// digit becomes `{n}`, so a tenant or account id in a host name is not kept
/// (`o123456.ingest.example.net` is `{n}.ingest.example.net`). The scheme and
/// port are kept.
fn other_origin(origin: &str) -> String {
    let Some((scheme, rest)) = origin.split_once("://") else {
        return "other".into();
    };
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    let host: Vec<&str> = host
        .split('.')
        .map(|l| {
            if l.bytes().any(|b| b.is_ascii_digit()) {
                "{n}"
            } else {
                l
            }
        })
        .collect();
    let mut out = format!("{scheme}://{}", host.join("."));
    if let Some(p) = port {
        out.push(':');
        out.push_str(p);
    }
    out
}

/// `"Bearer " + sessionStorage `key` field `secret``, for `index.md`.
fn source_text(s: &Source) -> String {
    let mut text = String::new();
    if let Some(scheme) = &s.scheme {
        text.push_str(&format!("\"{} \" + ", cell(scheme)));
    }
    let place = cell(&s.where_);
    match (s.kind, &s.area) {
        (SourceKind::Storage, Some(area)) => text.push_str(&format!("{} `{place}`", cell(area))),
        (SourceKind::Storage, None) => text.push_str(&format!("storage `{place}`")),
        (SourceKind::Json, _) => text.push_str(&format!("json `{place}`")),
        (SourceKind::Cookie, _) => text.push_str(&format!("cookie `{place}`")),
    }
    let field = s
        .path
        .as_deref()
        .and_then(|p| p.strip_prefix("$.").or_else(|| p.strip_prefix('$')))
        .filter(|f| !f.is_empty());
    if let Some(field) = field {
        text.push_str(&format!(" field `{}`", cell(field)));
    }
    if let Some(how) = &s.derived {
        text.push_str(&format!(" ({})", cell(how)));
    }
    text
}

/// Text for `index.md`: a table cell or code span can't hold `|` or a
/// backtick, and no control character (a newline too) may get through, or a
/// recorded value could start a new line of what the agent reads.
pub(super) fn cell(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !matches!(c, '|' | '`'))
        .collect()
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
