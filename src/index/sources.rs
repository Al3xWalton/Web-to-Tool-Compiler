//! Where a request header's value comes from, found without keeping a value.
//!
//! A tool that must send `Authorization: Bearer <token>` or an API-gateway
//! key needs to know where the page got it: a JSON path in a settings
//! response, a cookie, or a browser-storage entry. This module answers that
//! by **comparing hashes**.
//!
//! - **Raw values live only long enough to be hashed.** A header value, a JSON
//!   string, a cookie value or a storage value is hashed to a `u64` with one
//!   [`RandomState`] per run (its keys are random and never leave the
//!   process, so a hash says nothing outside it) and dropped at once.
//! - **Never stored, logged, `Debug`-printed or written.** [`Sources`] has no
//!   `Debug`, and holds hashes, key patterns, JSON paths and shapes only.
//! - **What the agent sees** is the match: a kind, where (a URL pattern, a
//!   storage key pattern or a cookie name), a JSON path with array indices as
//!   `[]`, and the scheme (`Bearer`) that was in front of the value.
//!
//! **Query values** are explained the same way: the value of a query key on a
//! `fetch`/`XHR` or a page load (any origin) is hashed at once, whole and, if
//! it holds several space-separated words (`scope`), part by part, and matched
//! against the same sources. Keys that can carry free text or a secret are
//! never hashed (see [`super::pattern::query_pairs_for_hashing`]). For a source
//! value that looks like an e-mail address, the part before `@` is hashed too,
//! described as the same source "before @".
//!
//! Names that could carry data (a storage key with ids in it, a cookie name)
//! go through [`key_pattern`]; a JSON key that is not a plain field name
//! becomes `{key}` in a path.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::BuildHasher;

use serde::Serialize;
use serde_json::Value;

use super::shape::{self, Shape};

/// A source value or query value shorter than this many characters is never
/// compared: an account number can be short, anything shorter would match by
/// chance.
const MIN_LEN: usize = 6;
/// A header value shorter than this is never compared: too short to be a token.
const HEADER_MIN_LEN: usize = 8;
/// Distinct query keys (method, pattern, key) explained at most.
const MAX_QUERY_KEYS: usize = 20_000;
/// Query values kept (hashed) per key.
const MAX_QUERY_VALUES: usize = 8;
/// Space-separated parts of one query value hashed at most.
const MAX_PARTS: usize = 12;
/// Distinct hashed source values kept; more are counted.
const MAX_HASHES: usize = 50_000;
/// Descriptions kept per hash.
const MAX_PER_HASH: usize = 6;
/// Nodes of one JSON value visited.
const MAX_NODES: usize = 20_000;
/// Levels of JSON nesting read.
const MAX_DEPTH: usize = 12;
/// Header keys (method, pattern, name) explained at most.
const MAX_EXPLAINED: usize = 20_000;
/// Hashes kept per header key (the latest ones).
const MAX_VALUES_PER_KEY: usize = 8;
/// Storage entries listed; more are counted.
const MAX_STORAGE: usize = 60;
/// Storage entries past the cap that are remembered, to count them once.
const MAX_STORAGE_OVERFLOW: usize = 1000;
/// Characters of a key pattern.
const MAX_KEY_PATTERN: usize = 120;
/// Header names whose values are fixed vocabulary, never a secret, and would
/// only match by chance (`application/json`).
const SKIPPED_HEADERS: [&str; 2] = ["accept", "content-type"];
/// Scheme words stripped from the front of a header value.
const SCHEMES: [&str; 3] = ["Bearer", "Basic", "Token"];
/// Words after which a storage key holds only identifiers.
const TOKEN_KINDS: [&str; 4] = ["accesstoken", "refreshtoken", "idtoken", "token"];

/// What kind of place a value was found in. The order is the priority when a
/// header matches more than one: storage, then JSON, then cookie.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// `localStorage` or `sessionStorage`.
    Storage,
    /// A string in a JSON response.
    Json,
    /// A cookie.
    Cookie,
}

/// Where a header's value came from. Holds no value.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Source {
    /// The kind of place.
    pub kind: SourceKind,
    /// `localStorage` or `sessionStorage`, for storage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
    /// A storage key pattern, a `METHOD origin/path` pattern, or a cookie name.
    #[serde(rename = "where")]
    pub where_: String,
    /// The JSON path (`$.api.gatewayKey`, array indices as `[]`; `$` for a
    /// value that is not JSON), for storage and JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The scheme word that stood in front of the header value (`Bearer`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
    /// How the compared text was derived from the stored value: `before @`
    /// for the part of an e-mail-like value in front of the `@`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub derived: Option<String>,
}

/// Where one query value, or one space-separated part of it, came from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct QuerySource {
    /// The 1-based part of a value made of several space-separated parts;
    /// absent for the value as a whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<usize>,
    /// Where it came from.
    pub source: Source,
}

/// One browser-storage entry's layout: area, key pattern and value shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StorageEntry {
    /// `localStorage` or `sessionStorage`.
    pub area: String,
    /// The key with ids replaced (see [`key_pattern`]).
    pub key: String,
    /// The shape of the value: the layout of its JSON, or `string`.
    pub shape: Shape,
}

/// A request header value, hashed. The value itself is gone.
pub struct HeaderHash {
    /// The lower-case header name.
    pub name: String,
    /// The hash of the value without its scheme word.
    pub hash: u64,
    /// The scheme word that was in front of it.
    pub scheme: Option<&'static str>,
}

/// Method, `origin/path` pattern, header name.
type HeaderKey = (String, String, String);

/// A query value, hashed whole and part by part. The value itself is gone.
pub struct QueryHash {
    /// The query key as the index shows it.
    pub key: String,
    /// The hash of the whole value.
    pub whole: Option<u64>,
    /// `(1-based index, hash)` of each part of a value of several
    /// space-separated parts.
    pub parts: Vec<(usize, u64)>,
}

/// What is kept of a query value: its hashes, under (method, pattern, key).
type QueryHashes = (Option<u64>, Vec<(usize, u64)>);

/// Hashes of candidate sources and of header values, and the matching.
pub struct Sources {
    hasher: RandomState,
    by_hash: HashMap<u64, Vec<Source>>,
    skipped: u64,
    explained: BTreeMap<HeaderKey, Vec<(u64, Option<&'static str>)>>,
    query_explained: BTreeMap<HeaderKey, Vec<QueryHashes>>,
    storage: BTreeMap<(String, String), Shape>,
    storage_overflow: BTreeSet<(String, String)>,
}

impl Default for Sources {
    fn default() -> Self {
        Self::new()
    }
}

impl Sources {
    /// Empty, with a fresh random hash key.
    pub fn new() -> Self {
        Self {
            hasher: RandomState::new(),
            by_hash: HashMap::new(),
            skipped: 0,
            explained: BTreeMap::new(),
            query_explained: BTreeMap::new(),
            storage: BTreeMap::new(),
            storage_overflow: BTreeSet::new(),
        }
    }

    /// The run's hasher, for hashing a header value before the builder lock.
    pub fn hasher(&self) -> RandomState {
        self.hasher.clone()
    }

    /// Source values not kept because the cap on hashes was reached.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    fn note(&mut self, hash: u64, source: Source) {
        if let Some(list) = self.by_hash.get_mut(&hash) {
            if list.len() < MAX_PER_HASH && !list.contains(&source) {
                list.push(source);
            }
        } else if self.by_hash.len() < MAX_HASHES {
            self.by_hash.insert(hash, vec![source]);
        } else {
            self.skipped += 1;
        }
    }

    /// Hashes `value` as coming from `source()`. A value that looks like an
    /// e-mail address is also hashed without its domain.
    fn note_str(&mut self, value: &str, source: impl Fn() -> Source) {
        if value.chars().count() >= MIN_LEN {
            let hash = self.hasher.hash_one(value);
            self.note(hash, source());
        }
        if let Some(local) = email_local(value)
            && local.chars().count() >= MIN_LEN
        {
            let hash = self.hasher.hash_one(local);
            let mut derived = source();
            derived.derived = Some("before @".to_owned());
            self.note(hash, derived);
        }
    }

    /// The string leaves of a JSON response, from a request to `origin` +
    /// `path` (already a pattern). The value is only read.
    pub fn add_json(&mut self, method: &str, origin: &str, path: &str, json: &Value) {
        let where_ = format!("{method} {origin}{path}");
        for (json_path, leaf) in leaves(json) {
            self.note_str(leaf, || Source {
                kind: SourceKind::Json,
                area: None,
                where_: where_.clone(),
                path: Some(json_path.clone()),
                scheme: None,
                derived: None,
            });
        }
    }

    /// A cookie of the app. The value is only hashed.
    pub fn add_cookie(&mut self, name: &str, value: &str) {
        self.note_str(value, || Source {
            kind: SourceKind::Cookie,
            area: None,
            where_: key_pattern(name),
            path: None,
            scheme: None,
            derived: None,
        });
    }

    /// One browser-storage entry: its leaves are hashed with their paths (the
    /// whole value if it is not a JSON object or array), and its layout is
    /// kept. `area` must be `localStorage` or `sessionStorage`.
    pub fn add_storage(&mut self, area: &str, key: &str, raw: &str) {
        if area != "localStorage" && area != "sessionStorage" {
            return;
        }
        let pattern = key_pattern(key);
        let parsed = serde_json::from_str::<Value>(raw)
            .ok()
            .filter(|v| v.is_object() || v.is_array());
        let layout = match &parsed {
            Some(value) => {
                for (json_path, leaf) in leaves(value) {
                    self.note_str(leaf, || Source {
                        kind: SourceKind::Storage,
                        area: Some(area.to_owned()),
                        where_: pattern.clone(),
                        path: Some(json_path.clone()),
                        scheme: None,
                        derived: None,
                    });
                }
                Shape::of(value)
            }
            None => {
                self.note_str(raw, || Source {
                    kind: SourceKind::Storage,
                    area: Some(area.to_owned()),
                    where_: pattern.clone(),
                    path: Some("$".to_owned()),
                    scheme: None,
                    derived: None,
                });
                Shape::String { format: None }
            }
        };
        let id = (area.to_owned(), pattern);
        if let Some(old) = self.storage.get_mut(&id) {
            *old = shape::merge(old, &layout);
        } else if self.storage.len() < MAX_STORAGE {
            self.storage.insert(id, layout);
        } else if self.storage_overflow.len() < MAX_STORAGE_OVERFLOW {
            self.storage_overflow.insert(id);
        }
    }

    /// Remembers the hashed header values of one request to a recorded
    /// endpoint. `pattern` is `origin/path`.
    pub fn add_headers(&mut self, method: &str, pattern: &str, headers: &[HeaderHash]) {
        for h in headers {
            let key = (method.to_owned(), pattern.to_owned(), h.name.clone());
            if !self.explained.contains_key(&key) && self.explained.len() >= MAX_EXPLAINED {
                continue;
            }
            let list = self.explained.entry(key).or_default();
            let item = (h.hash, h.scheme);
            if list.contains(&item) {
                continue;
            }
            if list.len() >= MAX_VALUES_PER_KEY {
                list.remove(0);
            }
            list.push(item);
        }
    }

    /// Remembers the hashed query values of one request to a recorded
    /// endpoint. `pattern` is `origin/path`.
    pub fn add_query(&mut self, method: &str, pattern: &str, values: &[QueryHash]) {
        for q in values {
            let key = (method.to_owned(), pattern.to_owned(), q.key.clone());
            if !self.query_explained.contains_key(&key)
                && self.query_explained.len() >= MAX_QUERY_KEYS
            {
                continue;
            }
            let list = self.query_explained.entry(key).or_default();
            let item = (q.whole, q.parts.clone());
            if list.contains(&item) {
                continue;
            }
            if list.len() >= MAX_QUERY_VALUES {
                list.remove(0);
            }
            list.push(item);
        }
    }

    /// Where the values of the query key `key` on `method` `pattern` came
    /// from: for the whole value and for each part, the match that is first by
    /// kind, then where and path. Whole first, then parts in order.
    pub fn explain_query(&self, method: &str, pattern: &str, key: &str) -> Vec<QuerySource> {
        let id = (method.to_owned(), pattern.to_owned(), key.to_owned());
        let Some(items) = self.query_explained.get(&id) else {
            return Vec::new();
        };
        let mut best: BTreeMap<Option<usize>, Source> = BTreeMap::new();
        let mut consider = |part: Option<usize>, hash: u64| {
            for found in self.by_hash.get(&hash).into_iter().flatten() {
                match best.get(&part) {
                    Some(b) if b <= found => {}
                    _ => {
                        best.insert(part, found.clone());
                    }
                }
            }
        };
        for (whole, parts) in items {
            if let Some(hash) = whole {
                consider(None, *hash);
            }
            for (index, hash) in parts {
                consider(Some(*index), *hash);
            }
        }
        best.into_iter()
            .map(|(part, source)| QuerySource { part, source })
            .collect()
    }

    /// Where the value of `header` on `method` `pattern` came from: the match
    /// that is first by kind (storage, json, cookie), then by where and path.
    pub fn explain(&self, method: &str, pattern: &str, header: &str) -> Option<Source> {
        let key = (method.to_owned(), pattern.to_owned(), header.to_owned());
        let mut best: Option<Source> = None;
        for (hash, scheme) in self.explained.get(&key)? {
            for found in self.by_hash.get(hash).into_iter().flatten() {
                let mut found = found.clone();
                found.scheme = scheme.map(str::to_owned);
                if best.as_ref().is_none_or(|b| found < *b) {
                    best = Some(found);
                }
            }
        }
        best
    }

    /// The storage layouts, in area and key order, and how many more entries
    /// there were past the cap.
    pub fn layouts(&self) -> (Vec<StorageEntry>, u64) {
        let list = self
            .storage
            .iter()
            .map(|((area, key), shape)| StorageEntry {
                area: area.clone(),
                key: key.clone(),
                shape: shape.clone(),
            })
            .collect();
        (list, self.storage_overflow.len() as u64)
    }
}

/// Hashes the values of a request's headers. `keep` says which names are
/// recorded (it returns the lower-case name). The values are read here, hashed
/// and not kept: only the name, the hash and the scheme word come out.
pub fn header_hashes(
    hasher: &RandomState,
    headers: &Value,
    keep: impl Fn(&str) -> Option<String>,
) -> Vec<HeaderHash> {
    let Some(object) = headers.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, value) in object {
        let Some(name) = keep(name) else { continue };
        if SKIPPED_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let Some(value) = value.as_str() else {
            continue;
        };
        let (scheme, rest) = split_scheme(value);
        if rest.chars().count() >= HEADER_MIN_LEN {
            out.push(HeaderHash {
                name,
                hash: hasher.hash_one(rest),
                scheme,
            });
        }
    }
    out
}

/// Hashes the query values of a request URL that can be compared (see
/// [`super::pattern::query_pairs_for_hashing`]); at least [`MIN_LEN`]
/// characters, whole or per part. The values are read here and dropped: only
/// the key and hashes come out.
pub fn query_hashes(hasher: &RandomState, url: &str) -> Vec<QueryHash> {
    let Some(pairs) = super::pattern::query_pairs_for_hashing(url) else {
        return Vec::new();
    };
    let mut out: Vec<QueryHash> = Vec::new();
    for (key, value) in pairs {
        let whole = (value.chars().count() >= MIN_LEN).then(|| hasher.hash_one(value.as_str()));
        let words: Vec<&str> = value.split(' ').filter(|w| !w.is_empty()).collect();
        let parts: Vec<(usize, u64)> = if words.len() > 1 {
            words
                .iter()
                .take(MAX_PARTS)
                .enumerate()
                .filter(|(_, w)| w.chars().count() >= MIN_LEN)
                .map(|(i, w)| (i + 1, hasher.hash_one(*w)))
                .collect()
        } else {
            Vec::new()
        };
        if whole.is_none() && parts.is_empty() {
            continue;
        }
        // A repeated key (`a[]=x&a[]=y`) keeps its first value only.
        if out.iter().any(|q| q.key == key) {
            continue;
        }
        out.push(QueryHash { key, whole, parts });
    }
    out
}

/// The part before the `@` of an e-mail-like value: one `@`, no white space,
/// something in front of it and a dot in the domain.
fn email_local(value: &str) -> Option<&str> {
    let (local, domain) = value.split_once('@')?;
    let ok = !local.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !value.chars().any(char::is_whitespace);
    ok.then_some(local)
}

/// A leading `Bearer `, `Basic ` or `Token ` (any case) split from the rest.
pub fn split_scheme(value: &str) -> (Option<&'static str>, &str) {
    if let Some((word, rest)) = value.split_once(' ') {
        for scheme in SCHEMES {
            if word.eq_ignore_ascii_case(scheme) {
                return (Some(scheme), rest.trim_start());
            }
        }
    }
    (None, value)
}

/// Every string leaf of `value` with its path: `$` then `.key` for an object
/// field whose name is a plain field name (`.{key}` otherwise) and `[]` for
/// an array element. Bounded in depth and number of nodes.
fn leaves(value: &Value) -> Vec<(String, &str)> {
    let mut out = Vec::new();
    let mut budget = MAX_NODES;
    let mut path = String::from("$");
    walk(value, &mut path, 0, &mut budget, &mut out);
    out
}

fn walk<'a>(
    value: &'a Value,
    path: &mut String,
    depth: usize,
    budget: &mut usize,
    out: &mut Vec<(String, &'a str)>,
) {
    if *budget == 0 || depth > MAX_DEPTH {
        return;
    }
    *budget -= 1;
    let len = path.len();
    match value {
        Value::String(s) => out.push((path.clone(), s.as_str())),
        Value::Array(items) => {
            path.push_str("[]");
            for item in items {
                walk(item, path, depth + 1, budget, out);
                path.truncate(len + 2);
            }
        }
        Value::Object(fields) => {
            let data_keys = shape::keys_are_data(fields);
            for (key, item) in fields {
                path.push('.');
                if !data_keys && shape::key_is_safe(key) {
                    path.push_str(key);
                } else {
                    path.push_str("{key}");
                }
                walk(item, path, depth + 1, budget, out);
                path.truncate(len);
            }
        }
        _ => {}
    }
    path.truncate(len);
}

/// A storage key or cookie name that can be written down. A key with any
/// character outside `A-Z a-z 0-9 . _ : / -` (an e-mail address aside) is
/// `{key}` as a whole: spaces and punctuation are where free text hides. In
/// this order, otherwise: an e-mail address becomes `{id}`; so does a GUID;
/// after a token-kind word (`accesstoken`, `refreshtoken`, `idtoken`, `token`)
/// the rest of the key is only identifiers and becomes `{id}`; a run of 16 or
/// more letters, digits, `-` and `_` becomes `{id}`; then the key is split on
/// `. : / - _` and each piece must be a plain word (lower case or Capitalised,
/// at most 20 letters) or it becomes `{id}`; digit runs become `{n}`. The
/// result is cut to 120 characters.
pub fn key_pattern(key: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-');
    // `@` and `+` pass only so that an e-mail address can be replaced below.
    let clean = !key.is_empty() && key.chars().all(|c| allowed(c) || matches!(c, '@' | '+'));
    if !clean {
        return "{key}".to_owned();
    }
    let s = replace_emails(key);
    let s = replace_guids(&s);
    let s = cut_after_token_kind(&s);
    let s = replace_long_runs(&s);
    let s = words_only(&s);
    s.chars().take(MAX_KEY_PATTERN).collect()
}

/// Runs of 16 or more letters, digits, `-` and `_` (not counting a `-` or `_` at either end) become `{id}`.
fn replace_long_runs(s: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    for c in s.chars().chain(std::iter::once('\0')) {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            run.push(c);
            continue;
        }
        // Edge `-` and `_` are separators, not part of the id.
        let core = run.trim_matches(['-', '_']);
        if run_length(core) >= 16 {
            let lead = run.len() - run.trim_start_matches(['-', '_']).len();
            out.push_str(&run[..lead]);
            out.push_str("{id}");
            out.push_str(&run[lead + core.len()..]);
        } else {
            out.push_str(&run);
        }
        run.clear();
        if c != '\0' {
            out.push(c);
        }
    }
    out
}

/// The length of a run, not counting a token-kind word in it: `refreshtoken`
/// is a word the next step needs to see, not part of an id.
fn run_length(core: &str) -> usize {
    core.split(['-', '_'])
        .map(|part| {
            if TOKEN_KINDS.contains(&part.to_ascii_lowercase().as_str()) {
                0
            } else {
                part.chars().count() + 1
            }
        })
        .sum::<usize>()
        .saturating_sub(1)
}

/// Splits on `. : / - _`, keeps the separators, and keeps each piece only if
/// it is a plain word or a placeholder; digit runs become `{n}`.
fn words_only(s: &str) -> String {
    let mut out = String::new();
    let mut piece = String::new();
    for c in s.chars().chain(std::iter::once('\0')) {
        if matches!(c, '.' | ':' | '/' | '-' | '_' | '\0') {
            out.push_str(&plain_piece(&piece));
            piece.clear();
            if c != '\0' {
                out.push(c);
            }
        } else {
            piece.push(c);
        }
    }
    out
}

fn plain_piece(piece: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let mut rest = piece;
    let flush = |word: &mut String, out: &mut String| -> bool {
        let ok = word.is_empty() || is_plain_word(word);
        out.push_str(word);
        word.clear();
        ok
    };
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("{id}") {
            if !flush(&mut word, &mut out) {
                return "{id}".to_owned();
            }
            out.push_str("{id}");
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{n}") {
            if !flush(&mut word, &mut out) {
                return "{id}".to_owned();
            }
            out.push_str("{n}");
            rest = after;
        } else if c.is_ascii_digit() {
            if !flush(&mut word, &mut out) {
                return "{id}".to_owned();
            }
            out.push_str("{n}");
            rest = rest.trim_start_matches(|d: char| d.is_ascii_digit());
        } else if c.is_ascii_alphabetic() {
            word.push(c);
            rest = &rest[1..];
        } else {
            return "{id}".to_owned();
        }
    }
    if flush(&mut word, &mut out) {
        out
    } else {
        "{id}".to_owned()
    }
}

/// Lower case, or one capital then lower case; 20 letters at most.
fn is_plain_word(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() <= 20
        && !b.is_empty()
        && b[1..].iter().all(u8::is_ascii_lowercase)
        && b[0].is_ascii_alphabetic()
}

fn email_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '_' | '+' | '-')
}

fn replace_emails(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '@' {
            while out.chars().last().is_some_and(email_char) {
                out.pop();
            }
            while chars.next_if(|n| email_char(*n)).is_some() {}
            out.push_str("{id}");
        } else {
            out.push(c);
        }
    }
    out
}

fn replace_guids(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        if let Some(window) = s.get(i..i + 36)
            && super::pattern::is_uuid(window)
        {
            out.push_str("{id}");
            i += 36;
            continue;
        }
        let Some(c) = s[i..].chars().next() else {
            break;
        };
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn separator(c: char) -> bool {
    matches!(c, '-' | '.' | '_' | ':' | '/' | '|' | ',' | ';' | ' ')
}

fn cut_after_token_kind(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut best: Option<usize> = None;
    for word in TOKEN_KINDS {
        let mut from = 0;
        while let Some(at) = lower[from..].find(word) {
            let start = from + at;
            let end = start + word.len();
            let before = lower[..start].chars().last().is_none_or(separator);
            let after = lower[end..].chars().next();
            if before && after.is_none_or(separator) {
                // Keep the separator after the word.
                let keep = end + after.map_or(0, char::len_utf8);
                best = Some(best.map_or(keep, |b| b.min(keep)));
                break;
            }
            from = end;
        }
    }
    match best {
        Some(keep) if keep < s.len() => format!("{}{{id}}", &s[..keep]),
        _ => s.to_owned(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may panic; the crate denies it elsewhere
mod tests {
    use super::*;
    use serde_json::json;

    fn header(sources: &mut Sources, method: &str, pattern: &str, name: &str, value: &str) {
        let mut headers = serde_json::Map::new();
        headers.insert(name.to_owned(), json!(value));
        let headers = Value::Object(headers);
        let hashes = header_hashes(&sources.hasher(), &headers, |n| {
            Some(n.to_ascii_lowercase())
        });
        sources.add_headers(method, pattern, &hashes);
    }

    #[test]
    fn key_patterns_hide_guids_long_runs_and_digits() {
        assert_eq!(
            key_pattern(
                "00000000-1111-2222-3333-444444444444.abcd-login.example.com-accesstoken-demo-client-read"
            ),
            "{id}.abcd-login.example.com-accesstoken-{id}"
        );
        assert_eq!(
            key_pattern(
                "00000000-1111-2222-3333-444444444444.abcd-login.example.com-refreshtoken-demo-client"
            ),
            "{id}.abcd-login.example.com-refreshtoken-{id}"
        );
        // A run of letters, digits, `-` and `_` of 16 or more is one id.
        assert_eq!(key_pattern("session-abcdefghijklmnop"), "{id}");
        assert_eq!(key_pattern("session-abcdefg"), "session-abcdefg");
        assert_eq!(key_pattern("cache-12345-v2"), "cache-{n}-v{n}");
        assert_eq!(
            key_pattern("user:jane.doe@example.com:prefs"),
            "user:{id}:prefs"
        );
        assert_eq!(key_pattern("theme"), "theme");
        assert_eq!(key_pattern("tokenizer-conf"), "tokenizer-conf");
        assert_eq!(key_pattern("auth-token"), "auth-token");
        assert_eq!(key_pattern("auth-token-abc"), "auth-token-{id}");
        assert_eq!(key_pattern(&"a/".repeat(100)).chars().count(), 120);
        // Nothing value-like survives, whatever the key.
        let nasty = format!("{}{}", "Z9".repeat(20), "0123456789");
        assert!(!key_pattern(&nasty).contains("Z9Z9"));
    }

    #[test]
    fn key_patterns_keep_only_plain_words() {
        // Tokens split by - and _ keep no letters.
        assert_eq!(
            key_pattern("abcDEF123-ghiJKL456_mnoPQR789-stuVWX012_yzABC345"),
            "{id}"
        );
        // Short pieces that are not plain words are ids too.
        assert_eq!(key_pattern("k-abcDEF123-x"), "k-{id}-x");
        assert_eq!(key_pattern("Theme.darkMode"), "Theme.{id}");
        assert_eq!(key_pattern("a/bb:Cc_d"), "a/bb:Cc_d");
        // Free text, spaces and anything outside the allowed set hide the key.
        assert_eq!(key_pattern("draft:Quarterly plan for Acme"), "{key}");
        assert_eq!(key_pattern("recent_search_my secret topic"), "{key}");
        assert_eq!(key_pattern("a\nb"), "{key}");
        assert_eq!(key_pattern("a\u{7}b"), "{key}");
        assert_eq!(key_pattern("caf\u{e9}"), "{key}");
        assert_eq!(key_pattern("a{id}"), "{key}");
        assert_eq!(key_pattern(""), "{key}");
        // A user name between plain words is only a word, so it is not a secret
        // the key can leak beyond one short lower-case piece.
        assert_eq!(key_pattern("user_jsmith_prefs"), "{id}");
        assert_eq!(key_pattern("us_jsmith_prefs"), "us_jsmith_prefs");
        assert_eq!(key_pattern("us_j5mith_prefs"), "us_j{n}mith_prefs");
        assert_eq!(key_pattern("v2.Draft"), "v{n}.Draft");
    }

    #[test]
    fn json_paths_hide_keys_that_are_data() {
        let v = json!({
            "users": {
                "alice": {"token": "zq-alice-token-001", "name": "Alice"},
                "bob": {"token": "zq-bob-token-0002", "name": "Bob"},
                "carol": {"token": "zq-carol-token-003", "name": "Carol"}
            },
            "settings": {"gatewayKey": "zq-settings-key-1", "region": "x"}
        });
        let paths: Vec<String> = leaves(&v).into_iter().map(|(p, _)| p).collect();
        assert!(
            paths.contains(&"$.users.{key}.token".to_owned()),
            "{paths:?}"
        );
        assert!(
            paths.contains(&"$.settings.gatewayKey".to_owned()),
            "{paths:?}"
        );
        assert!(!paths.iter().any(|p| p.contains("alice")), "{paths:?}");
        // Twenty keys or more are data, whatever the values are.
        let mut many = serde_json::Map::new();
        for i in 0..20 {
            many.insert(
                format!("field{}", char::from(b'a' + i)),
                json!("zq-many-value-1"),
            );
        }
        let paths: Vec<String> = leaves(&Value::Object(many))
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert!(paths.iter().all(|p| p == "$.{key}"), "{paths:?}");
    }

    #[test]
    fn schemes_are_stripped_and_remembered() {
        assert_eq!(
            split_scheme("Bearer abcdefghij"),
            (Some("Bearer"), "abcdefghij")
        );
        assert_eq!(
            split_scheme("bearer   abcdefghij"),
            (Some("Bearer"), "abcdefghij")
        );
        assert_eq!(
            split_scheme("BASIC dXNlcjpwYXNz"),
            (Some("Basic"), "dXNlcjpwYXNz")
        );
        assert_eq!(
            split_scheme("Token abcdefghij"),
            (Some("Token"), "abcdefghij")
        );
        assert_eq!(split_scheme("Bearerabcdefghij"), (None, "Bearerabcdefghij"));
        assert_eq!(
            split_scheme("Digest abcdefghij"),
            (None, "Digest abcdefghij")
        );
        let h = header_hashes(
            &RandomState::new(),
            &json!({"authorization": "Bearer short", "x-key": "12345678", "x-n": 5}),
            |n| Some(n.to_owned()),
        );
        assert_eq!(h.len(), 1, "a value under 8 characters is not hashed");
        assert_eq!(h[0].name, "x-key");
    }

    #[test]
    fn json_leaves_have_paths_with_array_indices_as_brackets() {
        let v = json!({
            "api": {"gatewayKey": "zq-gateway-key-123", "short": "abc"},
            "items": [{"token": "zq-token-in-list-1"}, {"token": "zq-token-in-list-2"}],
            "a b": "zq-odd-key-value-1",
            "n": 12345678
        });
        let paths: Vec<String> = leaves(&v).into_iter().map(|(p, _)| p).collect();
        assert!(paths.contains(&"$.api.gatewayKey".to_owned()), "{paths:?}");
        assert!(paths.contains(&"$.items[].token".to_owned()), "{paths:?}");
        assert!(paths.contains(&"$.{key}".to_owned()), "{paths:?}");
        assert_eq!(
            leaves(&json!("zq-bare-string")),
            vec![("$".to_owned(), "zq-bare-string")]
        );
    }

    #[test]
    fn a_header_is_explained_by_the_first_kind_that_matches() {
        let mut s = Sources::new();
        let token = "zq-token-secret-456";
        s.add_cookie("sid", token);
        s.add_json(
            "GET",
            "https://a.example",
            "/settings",
            &json!({"k": token}),
        );
        s.add_storage(
            "sessionStorage",
            "00000000-1111-2222-3333-444444444444.x-accesstoken-abc",
            &json!({"secret": token, "expiresOn": "1999999999"}).to_string(),
        );
        header(
            &mut s,
            "GET",
            "https://b.example/api",
            "authorization",
            &format!("Bearer {token}"),
        );
        let got = s
            .explain("GET", "https://b.example/api", "authorization")
            .unwrap();
        assert_eq!(got.kind, SourceKind::Storage);
        assert_eq!(got.area.as_deref(), Some("sessionStorage"));
        assert_eq!(got.where_, "{id}.x-accesstoken-{id}");
        assert_eq!(got.path.as_deref(), Some("$.secret"));
        assert_eq!(got.scheme.as_deref(), Some("Bearer"));

        // Without the storage entry, JSON beats the cookie.
        let mut s = Sources::new();
        s.add_cookie("sid", token);
        s.add_json(
            "GET",
            "https://a.example",
            "/settings",
            &json!({"k": token}),
        );
        header(&mut s, "GET", "https://b.example/api", "x-key", token);
        let got = s.explain("GET", "https://b.example/api", "x-key").unwrap();
        assert_eq!(got.kind, SourceKind::Json);
        assert_eq!(got.where_, "GET https://a.example/settings");
        assert_eq!(got.path.as_deref(), Some("$.k"));
        assert_eq!(got.scheme, None);

        // Only a cookie left.
        let mut s = Sources::new();
        s.add_cookie("sid", token);
        header(&mut s, "GET", "https://b.example/api", "x-key", token);
        assert_eq!(
            s.explain("GET", "https://b.example/api", "x-key")
                .unwrap()
                .kind,
            SourceKind::Cookie
        );
    }

    #[test]
    fn a_header_with_no_match_gets_nothing() {
        let mut s = Sources::new();
        s.add_cookie("sid", "some-cookie-value");
        header(
            &mut s,
            "GET",
            "https://b.example/api",
            "x-key",
            "a-value-nobody-has",
        );
        assert_eq!(s.explain("GET", "https://b.example/api", "x-key"), None);
        // Another endpoint or name has nothing either.
        assert_eq!(s.explain("POST", "https://b.example/api", "x-key"), None);
        assert_eq!(s.explain("GET", "https://b.example/api", "x-other"), None);
    }

    #[test]
    fn storage_layouts_are_capped_and_hold_shapes_not_values() {
        let mut s = Sources::new();
        s.add_storage("localStorage", "plain", "just a string value");
        s.add_storage(
            "localStorage",
            "obj",
            &json!({"secret": "zq-never-shown-1", "n": 1}).to_string(),
        );
        s.add_storage("cookies", "ignored", "x");
        for i in 0u8..70 {
            let key = format!(
                "k{}{}",
                char::from(b'a' + i / 26),
                char::from(b'a' + i % 26)
            );
            s.add_storage("sessionStorage", &key, "{}");
        }
        let (list, more) = s.layouts();
        assert_eq!(list.len(), 60);
        assert_eq!(more, 12);
        let text = serde_json::to_string(&list).unwrap();
        assert!(!text.contains("zq-never-shown-1") && !text.contains("just a string"));
        assert!(text.contains("secret"));
        let plain = list.iter().find(|e| e.key == "plain").unwrap();
        assert_eq!(plain.shape, Shape::String { format: None });
    }

    #[test]
    fn no_value_is_in_what_the_sources_write() {
        let secrets = [
            "zq-gateway-key-123",
            "zq-token-secret-456",
            "zq-refresh-789",
        ];
        let mut s = Sources::new();
        s.add_json(
            "GET",
            "https://a.example",
            "/settings",
            &json!({"api": {"gatewayKey": secrets[0]}}),
        );
        s.add_storage(
            "sessionStorage",
            "a-accesstoken-demo",
            &json!({"secret": secrets[1]}).to_string(),
        );
        s.add_storage(
            "sessionStorage",
            "a-refreshtoken-demo",
            &json!({"secret": secrets[2]}).to_string(),
        );
        s.add_cookie("sid", secrets[0]);
        header(
            &mut s,
            "GET",
            "https://b.example/api",
            "x-gateway-key",
            secrets[0],
        );
        header(
            &mut s,
            "GET",
            "https://b.example/api",
            "authorization",
            &format!("Bearer {}", secrets[1]),
        );
        let mut text = serde_json::to_string(&s.layouts().0).unwrap();
        text.push_str(
            &serde_json::to_string(&s.explain("GET", "https://b.example/api", "x-gateway-key"))
                .unwrap(),
        );
        text.push_str(
            &serde_json::to_string(&s.explain("GET", "https://b.example/api", "authorization"))
                .unwrap(),
        );
        for secret in secrets {
            assert!(!text.contains(secret), "{text}");
        }
    }

    fn query(sources: &mut Sources, method: &str, pattern: &str, url: &str) {
        let hashes = query_hashes(&sources.hasher(), url);
        sources.add_query(method, pattern, &hashes);
    }

    #[test]
    fn a_query_value_is_explained_whole_and_part_by_part() {
        let mut s = Sources::new();
        s.add_json(
            "GET",
            "https://a.example",
            "/settings.json",
            &json!({"sso": {"clientId": "zq-client-77", "apiScope": "api.read.zq"}}),
        );
        query(
            &mut s,
            "GET",
            "https://b.example/authorize",
            "https://b.example/authorize?client_id=zq-client-77&scope=openid%20api.read.zq&x=ab",
        );
        let id = s.explain_query("GET", "https://b.example/authorize", "client_id");
        assert_eq!(id.len(), 1);
        assert_eq!(id[0].part, None);
        assert_eq!(id[0].source.path.as_deref(), Some("$.sso.clientId"));
        // The whole scope matches nothing, its second part does.
        let scope = s.explain_query("GET", "https://b.example/authorize", "scope");
        assert_eq!(scope.len(), 1, "{scope:?}");
        assert_eq!(scope[0].part, Some(2));
        assert_eq!(scope[0].source.path.as_deref(), Some("$.sso.apiScope"));
        // A value under six characters is not compared; `+` is a space.
        assert!(
            s.explain_query("GET", "https://b.example/authorize", "x")
                .is_empty()
        );
        let plus = query_hashes(&s.hasher(), "https://b.example/a?scope=openid+api.read.zq");
        assert_eq!(plus[0].parts.len(), 2);
        assert!(
            s.explain_query("POST", "https://b.example/authorize", "client_id")
                .is_empty()
        );
    }

    #[test]
    fn short_query_values_of_six_characters_are_compared() {
        let mut s = Sources::new();
        s.add_cookie("who", "ab1234");
        query(
            &mut s,
            "GET",
            "https://a.example/api",
            "https://a.example/api?n=ab1234",
        );
        assert_eq!(
            s.explain_query("GET", "https://a.example/api", "n").len(),
            1
        );
        let none = query_hashes(&s.hasher(), "https://a.example/api?n=ab123");
        assert!(none.is_empty());
    }

    #[test]
    fn the_part_of_an_email_before_the_at_sign_is_a_derived_source() {
        let mut s = Sources::new();
        s.add_storage(
            "localStorage",
            "a-account",
            &json!({"username": "zq.person@example.com"}).to_string(),
        );
        s.add_cookie("mail", "cookie.person@example.com");
        s.add_json(
            "GET",
            "https://a.example",
            "/me",
            &json!({"mail": "json.person@example.com", "text": "not an email@ at all"}),
        );
        // An e-mail-like value is hashed whole and without its domain.
        let mut t = Sources::new();
        t.add_cookie("mail", "zq.person@example.com");
        assert_eq!(t.by_hash.len(), 2);
        let mut t = Sources::new();
        t.add_cookie("mail", "plain text value");
        assert_eq!(t.by_hash.len(), 1);
        query(
            &mut s,
            "GET",
            "https://a.example/api",
            "https://a.example/api?account=zq.person&b=cookie.person&c=json.person&d=email",
        );
        let got = s.explain_query("GET", "https://a.example/api", "account");
        assert_eq!(got[0].source.derived.as_deref(), Some("before @"));
        assert_eq!(got[0].source.kind, SourceKind::Storage);
        assert_eq!(got[0].source.path.as_deref(), Some("$.username"));
        let c = s.explain_query("GET", "https://a.example/api", "b");
        assert_eq!(c[0].source.kind, SourceKind::Cookie);
        assert_eq!(c[0].source.derived.as_deref(), Some("before @"));
        let j = s.explain_query("GET", "https://a.example/api", "c");
        assert_eq!(j[0].source.kind, SourceKind::Json);
        // The part after a stray `@` in free text is no e-mail address.
        assert_eq!(email_local("not an email@ at all"), None);
        assert_eq!(email_local("a@b"), None);
        assert_eq!(email_local("@b.com"), None);
        assert_eq!(email_local("a@b@c.com"), None);
        assert_eq!(email_local("person@example.com"), Some("person"));
    }

    #[test]
    fn query_keys_that_carry_text_or_secrets_are_never_hashed() {
        let url = "https://a.example/api?q=zq-search-text&token=zq-token-value&redirect_uri=http%3A%2F%2Fa.example%2F\
                   &Name=zq-person-name&API_KEY=zq-key-value&UPPER=zq-upper-value&client_id=zq-client-77&a%20b=zq-spaced-key";
        let keys: Vec<String> = query_hashes(&RandomState::new(), url)
            .into_iter()
            .map(|q| q.key)
            .collect();
        assert_eq!(keys, vec!["client_id".to_owned()]);
        // A URL the strict parser refuses gives nothing.
        assert!(
            query_hashes(&RandomState::new(), "https://a.example/a?b=zq-value-12\n").is_empty()
        );
        assert!(
            query_hashes(&RandomState::new(), "https://u@a.example/a?b=zq-value-12").is_empty()
        );
    }

    #[test]
    fn no_query_value_is_in_what_the_sources_write() {
        let mut s = Sources::new();
        s.add_storage(
            "localStorage",
            "a-account",
            &json!({"username": "zq.person@example.com"}).to_string(),
        );
        s.add_json(
            "GET",
            "https://a.example",
            "/s",
            &json!({"scope": "api.read.zq"}),
        );
        query(
            &mut s,
            "GET",
            "https://b.example/authorize",
            "https://b.example/authorize?account=zq.person&scope=openid%20api.read.zq&other=zq-unmatched-value",
        );
        let mut text = String::new();
        for key in ["account", "scope", "other"] {
            text.push_str(
                &serde_json::to_string(&s.explain_query("GET", "https://b.example/authorize", key))
                    .unwrap(),
            );
        }
        text.push_str(&serde_json::to_string(&s.layouts().0).unwrap());
        assert!(text.contains("before @"), "{text}");
        for secret in ["zq.person", "api.read.zq", "zq-unmatched-value", "openid"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
}
