//! The shape of a server-rendered HTML page, without its values.
//!
//! A tool that reads a page fetches the server's HTML and parses it, so the
//! index describes that response body, not the page after its scripts have
//! run. [`PageShape::of`] reduces a body to its tables, lists, definition
//! lists and headings, and the body is not kept.
//!
//! Text is never copied unless it is a short plain label (see [`is_label`]):
//! letters only, at most three words, at most 24 characters. Any other text
//! becomes its type: `{empty}`, `{number}`, `{date}` or `{text}`. Link hrefs go
//! through [`pattern`], so ids become `{id}` and no query value is kept.
//! Every list is capped.

use std::fmt;

use scraper::{ElementRef, Html};
use serde::Serialize;

use super::{other_origin, pattern, record};

/// Most tables, and most lists, described per page.
pub const MAX_TABLES: usize = 10;
/// Most headings kept per level.
pub const MAX_HEADINGS: usize = 10;
/// Most header cells, row labels and column kinds kept per table.
pub const MAX_CELLS: usize = 30;
/// Most items described per list.
pub const MAX_ITEMS: usize = 10;
/// Most term and value pairs of definition lists kept per page.
pub const MAX_DEFINITIONS: usize = 20;
/// Most address groups (element, attribute, pattern) kept per page.
pub const MAX_ADDRESSES: usize = 40;
/// The `data-*` attributes the crawl follows as page addresses (the same list
/// as `crawl::LINK_SCRIPT`).
const ADDRESS_ATTRS: [&str; 6] = [
    "data-page-url",
    "data-href",
    "data-url",
    "data-link",
    "data-target-url",
    "data-src-url",
];
/// The longest text kept as a label, in characters.
const MAX_LABEL: usize = 24;

/// A count seen over several visits: smallest and largest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Range {
    /// The smallest count seen.
    pub min: u64,
    /// The largest count seen.
    pub max: u64,
}

impl Range {
    fn one(n: usize) -> Self {
        let n = n as u64;
        Self { min: n, max: n }
    }

    fn merge(&mut self, other: Range) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.min == self.max {
            write!(f, "{}", self.min)
        } else {
            write!(f, "{} to {}", self.min, self.max)
        }
    }
}

/// One table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TableShape {
    /// `table#id`, `table.class` or `table:nth-of-type(n)`.
    pub selector: String,
    /// The caption, as a label or a type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    /// The header cells, as labels or types.
    pub headers: Vec<String>,
    /// The most cells in a row.
    pub columns: Range,
    /// Rows other than the header row.
    pub rows: Range,
    /// Each column's cell type across rows: `number`, `date`, `text`,
    /// `empty`, `mixed` or `link <pattern>`.
    pub cells: Vec<String>,
    /// The first cell of each row, as a label or a type, when it is a `th` or
    /// the first column's header is empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub row_labels: Vec<String>,
}

/// One item of a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ListItem {
    /// The pattern of its link, if it holds one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// The type of the link text, or of the item's text when it has no link
    /// (`{text}`, `{number}`, ...); never the text itself.
    pub text: String,
}

/// One `ul` or `ol` with two or more items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ListShape {
    /// `ul#id`, `ol.class` or `ul:nth-of-type(n)`.
    pub selector: String,
    /// How many items.
    pub items: Range,
    /// The first items, at most 10.
    pub entries: Vec<ListItem>,
}

/// One term and value of a definition list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Definition {
    /// The `dt`, as a label or a type.
    pub term: String,
    /// The type of the `dd`.
    pub value: String,
}

/// Where a page address sits: which element and attribute hold links of one
/// pattern. Never the attribute's value or the element's text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Address {
    /// `tag[attribute]`, such as `a[href]` or `button[data-page-url]`.
    pub selector: String,
    /// The pattern of the same-origin address, such as `/section/{token}/`.
    pub pattern: String,
    /// How many elements held it (the most on one visit).
    pub count: u64,
}

/// What a page looks like, with no values.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PageShape {
    /// The `title`, as a label or a type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The `h1` headings, as labels or types.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub h1: Vec<String>,
    /// The `h2` headings.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub h2: Vec<String>,
    /// The `h3` headings.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub h3: Vec<String>,
    /// Which elements hold same-origin page addresses, at most 40 groups.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<Address>,
    /// Address groups past the cap.
    #[serde(skip_serializing_if = "is_zero")]
    pub addresses_more: u64,
    /// The tables, at most 10.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<TableShape>,
    /// Tables past the cap (most seen on one visit).
    #[serde(skip_serializing_if = "is_zero")]
    pub tables_more: u64,
    /// The lists, at most 10.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lists: Vec<ListShape>,
    /// Lists past the cap.
    #[serde(skip_serializing_if = "is_zero")]
    pub lists_more: u64,
    /// The definition lists' pairs, at most 20.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub definitions: Vec<Definition>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl PageShape {
    /// Reduces a page body to its shape. `page_url` is the page's own URL, to
    /// resolve its links; neither it nor `html` is kept.
    pub fn of(html: &str, page_url: &str) -> Self {
        let doc = Html::parse_document(html);
        let root = doc.root_element();
        let all: Vec<ElementRef<'_>> = root.descendent_elements().collect();
        let ctx = Links::new(page_url);
        let mut shape = PageShape::default();
        let named = |name: &'static str| all.iter().copied().filter(move |e| tag(e) == name);

        shape.title = named("title").next().map(|t| label_or_type(&text_of(&t)));
        for (level, out) in [
            ("h1", &mut shape.h1),
            ("h2", &mut shape.h2),
            ("h3", &mut shape.h3),
        ] {
            *out = named(level)
                .take(MAX_HEADINGS)
                .map(|h| label_or_type(&text_of(&h)))
                .collect();
        }

        let mut groups: std::collections::BTreeMap<(String, String), u64> =
            std::collections::BTreeMap::new();
        for e in &all {
            let t = tag(e);
            let attrs = std::iter::once("href")
                .filter(|_| t == "a")
                .chain(ADDRESS_ATTRS.iter().copied());
            for attr in attrs {
                let Some(value) = e.attr(attr) else { continue };
                if let Some(pattern) = ctx.same_origin_pattern(value) {
                    *groups.entry((format!("{t}[{attr}]"), pattern)).or_default() += 1;
                }
            }
        }
        shape.addresses_more = groups.len().saturating_sub(MAX_ADDRESSES) as u64;
        shape.addresses = groups
            .into_iter()
            .take(MAX_ADDRESSES)
            .map(|((selector, pattern), count)| Address {
                selector,
                pattern,
                count,
            })
            .collect();

        let tables: Vec<ElementRef<'_>> = named("table").collect();
        shape.tables_more = tables.len().saturating_sub(MAX_TABLES) as u64;
        shape.tables = tables
            .iter()
            .take(MAX_TABLES)
            .map(|t| table_shape(t, &ctx))
            .collect();

        let lists: Vec<ListShape> = all
            .iter()
            .filter(|e| matches!(tag(e), "ul" | "ol"))
            .filter_map(|l| list_shape(l, &ctx))
            .collect();
        shape.lists_more = lists.len().saturating_sub(MAX_TABLES) as u64;
        shape.lists = lists.into_iter().take(MAX_TABLES).collect();

        'dl: for dl in named("dl") {
            let mut term: Option<String> = None;
            for child in dl.child_elements() {
                match tag(&child) {
                    "dt" => term = Some(label_or_type(&text_of(&child))),
                    "dd" => {
                        if shape.definitions.len() >= MAX_DEFINITIONS {
                            break 'dl;
                        }
                        shape.definitions.push(Definition {
                            term: term.take().unwrap_or_else(|| "{empty}".into()),
                            value: type_of(&text_of(&child)).into(),
                        });
                    }
                    _ => {}
                }
            }
        }
        shape
    }

    /// Whether nothing was found.
    pub fn is_empty(&self) -> bool {
        *self == PageShape::default()
    }

    /// Folds another visit of the same page pattern into this one: counts
    /// become a range, tables and lists are matched by selector, and text
    /// slots by position (see [`merge_text`]).
    pub fn merge(&mut self, other: &PageShape) {
        self.title = match (self.title.take(), &other.title) {
            (Some(a), Some(b)) => Some(merge_text(&a, b)),
            (a, b) => a.or_else(|| b.clone()),
        };
        merge_texts(&mut self.h1, &other.h1, MAX_HEADINGS);
        merge_texts(&mut self.h2, &other.h2, MAX_HEADINGS);
        merge_texts(&mut self.h3, &other.h3, MAX_HEADINGS);

        for a in &other.addresses {
            match self
                .addresses
                .iter_mut()
                .find(|m| m.selector == a.selector && m.pattern == a.pattern)
            {
                Some(mine) => mine.count = mine.count.max(a.count),
                None => self.addresses.push(a.clone()),
            }
        }
        self.addresses
            .sort_by(|a, b| (&a.selector, &a.pattern).cmp(&(&b.selector, &b.pattern)));
        self.addresses_more = self.addresses_more.max(other.addresses_more);
        if self.addresses.len() > MAX_ADDRESSES {
            self.addresses_more = self
                .addresses_more
                .max((self.addresses.len() - MAX_ADDRESSES) as u64);
            self.addresses.truncate(MAX_ADDRESSES);
        }
        for t in &other.tables {
            match self.tables.iter_mut().find(|s| s.selector == t.selector) {
                Some(mine) => mine.merge(t),
                None => self.tables.push(t.clone()),
            }
        }
        self.tables_more = self.tables_more.max(other.tables_more);
        if self.tables.len() > MAX_TABLES {
            self.tables_more = self
                .tables_more
                .max((self.tables.len() - MAX_TABLES) as u64);
            self.tables.truncate(MAX_TABLES);
        }
        for l in &other.lists {
            match self.lists.iter_mut().find(|s| s.selector == l.selector) {
                Some(mine) => mine.merge(l),
                None => self.lists.push(l.clone()),
            }
        }
        self.lists_more = self.lists_more.max(other.lists_more);
        if self.lists.len() > MAX_TABLES {
            self.lists_more = self.lists_more.max((self.lists.len() - MAX_TABLES) as u64);
            self.lists.truncate(MAX_TABLES);
        }
        for (i, d) in other.definitions.iter().enumerate() {
            match self.definitions.get_mut(i) {
                Some(mine) => {
                    mine.term = merge_text(&mine.term, &d.term);
                    mine.value = merge_text(&mine.value, &d.value);
                }
                None if i < MAX_DEFINITIONS => self.definitions.push(d.clone()),
                None => {}
            }
        }
    }
}

impl TableShape {
    fn merge(&mut self, o: &TableShape) {
        self.caption = match (self.caption.take(), &o.caption) {
            (Some(a), Some(b)) => Some(merge_text(&a, b)),
            (a, b) => a.or_else(|| b.clone()),
        };
        merge_texts(&mut self.headers, &o.headers, MAX_CELLS);
        self.columns.merge(o.columns);
        self.rows.merge(o.rows);
        for (i, k) in o.cells.iter().enumerate() {
            match self.cells.get_mut(i) {
                Some(mine) => *mine = merge_kind(mine, k),
                None if i < MAX_CELLS => self.cells.push(k.clone()),
                None => {}
            }
        }
        merge_texts(&mut self.row_labels, &o.row_labels, MAX_CELLS);
    }
}

impl ListShape {
    fn merge(&mut self, o: &ListShape) {
        self.items.merge(o.items);
        for (i, item) in o.entries.iter().enumerate() {
            match self.entries.get_mut(i) {
                Some(mine) => {
                    if mine.link != item.link {
                        mine.link = Some("mixed".into());
                    }
                    mine.text = merge_text(&mine.text, &item.text);
                }
                None if i < MAX_ITEMS => self.entries.push(item.clone()),
                None => {}
            }
        }
    }
}

fn tag<'a>(e: &ElementRef<'a>) -> &'a str {
    e.value().name()
}

/// An element's text with runs of whitespace collapsed to one space.
fn text_of(e: &ElementRef<'_>) -> String {
    let mut out = String::new();
    for t in e.text() {
        out.push_str(t);
        out.push(' ');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `text` (already trimmed and collapsed, or not) is a short plain
/// label: `^[A-Za-z]+(?:[ -][A-Za-z]+){0,2}$` and at most 24 characters.
pub fn is_label(text: &str) -> bool {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() || text.chars().count() > MAX_LABEL {
        return false;
    }
    let mut words = 0;
    let mut in_word = false;
    for c in text.chars() {
        if c.is_ascii_alphabetic() {
            if !in_word {
                words += 1;
                in_word = true;
            }
        } else if (c == ' ' || c == '-') && in_word {
            in_word = false;
        } else {
            return false;
        }
    }
    // A separator must be followed by a letter, so the text ends in a word.
    in_word && words <= 3
}

/// The type of a text that is not kept: `empty`, `number`, `date` or `text`.
pub fn type_of(text: &str) -> &'static str {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        "empty"
    } else if is_date(&t) {
        "date"
    } else if is_number(&t) {
        "number"
    } else {
        "text"
    }
}

/// The text itself if it is a label, else its type in braces: `{empty}`,
/// `{number}`, `{date}` or `{text}`. The one place text may be kept.
pub fn label_or_type(text: &str) -> String {
    if is_label(text) {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        format!("{{{}}}", type_of(text))
    }
}

/// Digits with `%`, `,` and `.`, and an optional leading sign.
fn is_number(t: &str) -> bool {
    let body = t.strip_prefix(['-', '+']).unwrap_or(t);
    body.bytes().any(|b| b.is_ascii_digit())
        && body
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'%' | b',' | b'.'))
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const MONTH_NAMES: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

fn is_month(w: &str) -> bool {
    let w = w.to_ascii_lowercase();
    MONTHS.contains(&w.as_str()) || w == "sept" || MONTH_NAMES.contains(&w.as_str())
}

fn digits(s: &str, lens: &[usize]) -> bool {
    lens.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// `2026-01-31`, `31/01/2026`, `31-Jan`, `31 Jan 2026`, `Jan 31` and the like.
fn is_date(t: &str) -> bool {
    for sep in ['-', '/', '.'] {
        let p: Vec<&str> = t.split(sep).collect();
        if p.len() != 3 || !p.iter().all(|x| x.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let ymd = digits(p[0], &[4]) && digits(p[1], &[1, 2]) && digits(p[2], &[1, 2]);
        let dmy = digits(p[0], &[1, 2])
            && digits(p[1], &[1, 2])
            && (digits(p[2], &[4]) || (sep != '.' && digits(p[2], &[2])));
        if ymd || dmy {
            return true;
        }
    }
    let words: Vec<&str> = t.split([' ', '-', ',']).filter(|w| !w.is_empty()).collect();
    let day = |w: &str| digits(w, &[1, 2]);
    let year = |w: &str| digits(w, &[4]);
    match words.as_slice() {
        [d, m] => (day(d) && is_month(m)) || (is_month(d) && day(m)),
        [a, b, c] => (day(a) && is_month(b) && year(c)) || (is_month(a) && day(b) && year(c)),
        _ => false,
    }
}

/// The merge of two text slots seen on two visits: the same stays; a label on
/// one visit and a type on the other becomes the type; two different labels
/// (or types) become `{text}`.
pub fn merge_text(a: &str, b: &str) -> String {
    let (ta, tb) = (a.starts_with('{'), b.starts_with('{'));
    if a == b || (ta && !tb) {
        a.to_owned()
    } else if tb && !ta {
        b.to_owned()
    } else {
        "{text}".to_owned()
    }
}

/// [`merge_text`] position by position; a longer list extends the shorter.
fn merge_texts(mine: &mut Vec<String>, other: &[String], cap: usize) {
    for (i, t) in other.iter().enumerate() {
        match mine.get_mut(i) {
            Some(m) => *m = merge_text(m, t),
            None if i < cap => mine.push(t.clone()),
            None => {}
        }
    }
}

/// The merge of two column kinds: the same stays, `empty` gives way to
/// anything, and anything else is `mixed`.
fn merge_kind(a: &str, b: &str) -> String {
    if a == b || b == "empty" {
        a.to_owned()
    } else if a == "empty" {
        b.to_owned()
    } else {
        "mixed".to_owned()
    }
}

/// `table#id` when the id is plain (the landmark rule), else the first plain
/// class, else `:nth-of-type`.
fn selector_of(e: &ElementRef<'_>) -> String {
    let name = tag(e);
    if let Some(id) = e.attr("id")
        && record::landmark_ok(&format!("#{id}"))
    {
        return format!("{name}#{id}");
    }
    if let Some(class) = e.value().classes().find(|c| class_ok(c)) {
        return format!("{name}.{class}");
    }
    let before = e
        .prev_siblings()
        .filter_map(ElementRef::wrap)
        .filter(|s| tag(s) == name)
        .count();
    format!("{name}:nth-of-type({})", before + 1)
}

/// `^[A-Za-z][A-Za-z0-9_-]{0,31}$` with at most 2 digits.
fn class_ok(c: &str) -> bool {
    let b = c.as_bytes();
    (1..=32).contains(&b.len())
        && b[0].is_ascii_alphabetic()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && b.iter().filter(|c| c.is_ascii_digit()).count() <= 2
}

/// Resolves links against the page they are on.
struct Links {
    /// `scheme://host[:port]` of the page, lower case.
    origin: String,
    /// The page's scheme and authority exactly as written, with no path.
    base: String,
    /// The page's path up to and including its last `/`.
    dir: String,
    /// The page's path.
    path: String,
}

impl Links {
    fn new(page_url: &str) -> Self {
        let url = page_url.split('#').next().unwrap_or_default();
        let url = url.split('?').next().unwrap_or_default();
        let (scheme, rest) = url.split_once("://").unwrap_or(("http", ""));
        let (authority, path) = match rest.find('/') {
            Some(i) => rest.split_at(i),
            None => (rest, "/"),
        };
        let dir = path[..=path.rfind('/').unwrap_or(0)].to_owned();
        Links {
            origin: pattern::parse(page_url)
                .map(|p| p.origin)
                .unwrap_or_default(),
            base: format!("{scheme}://{authority}"),
            dir,
            path: path.to_owned(),
        }
    }

    /// The pattern a link points to: its path (and query keys) on the page's
    /// own origin, only the host rule (see `other_origin`) elsewhere. `None` for an
    /// empty or fragment-only href, or another scheme.
    fn pattern(&self, href: &str) -> Option<String> {
        self.resolve(href).map(|(_, p)| p)
    }

    /// The pattern of a link only if it stays on the page's own origin.
    fn same_origin_pattern(&self, href: &str) -> Option<String> {
        self.resolve(href).and_then(|(same, p)| same.then_some(p))
    }

    /// The pattern of a link, and whether it is on the page's own origin.
    fn resolve(&self, href: &str) -> Option<(bool, String)> {
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') || self.origin.is_empty() {
            return None;
        }
        let lower = href.to_ascii_lowercase();
        let full = if lower.starts_with("http://") || lower.starts_with("https://") {
            href.to_owned()
        } else if let Some(rest) = href.strip_prefix("//") {
            let scheme = self.base.split("://").next().unwrap_or("http");
            format!("{scheme}://{rest}")
        } else if href.starts_with('/') {
            format!("{}{href}", self.base)
        } else if href.starts_with('?') {
            format!("{}{}{href}", self.base, self.path)
        } else {
            let first = href.split(['/', '?', '#']).next().unwrap_or_default();
            if first.contains(':') {
                return None;
            }
            let (path, query) = match href.split_once('?') {
                Some((p, q)) => (p, format!("?{q}")),
                None => (href, String::new()),
            };
            let mut parts: Vec<&str> = self.dir.split('/').filter(|s| !s.is_empty()).collect();
            let trailing = path.ends_with('/');
            for seg in path.split('/') {
                match seg {
                    "" | "." => {}
                    ".." => {
                        parts.pop();
                    }
                    s => parts.push(s),
                }
            }
            let mut joined = format!("{}/{}", self.base, parts.join("/"));
            if trailing && !parts.is_empty() {
                joined.push('/');
            }
            joined.push_str(&query);
            joined
        };
        let parsed = pattern::parse(&full)?;
        if parsed.origin != self.origin {
            return Some((false, other_origin(&parsed.origin)));
        }
        let mut s = parsed.path.clone();
        for (i, (k, _)) in parsed.query.iter().enumerate() {
            s.push(if i == 0 { '?' } else { '&' });
            s.push_str(k);
        }
        Some((true, s))
    }

    /// The pattern of the first link inside `e`, if any.
    fn first_in(&self, e: &ElementRef<'_>) -> Option<String> {
        e.descendent_elements()
            .filter(|a| tag(a) == "a")
            .find_map(|a| a.attr("href").and_then(|h| self.pattern(h)))
    }
}

fn cells_of<'a>(row: &ElementRef<'a>) -> Vec<ElementRef<'a>> {
    row.child_elements()
        .filter(|c| matches!(tag(c), "td" | "th"))
        .collect()
}

fn table_shape(t: &ElementRef<'_>, links: &Links) -> TableShape {
    let mut head: Vec<ElementRef<'_>> = Vec::new();
    let mut body: Vec<ElementRef<'_>> = Vec::new();
    for child in t.child_elements() {
        match tag(&child) {
            "tr" => body.push(child),
            "thead" => head.extend(child.child_elements().filter(|r| tag(r) == "tr")),
            "tbody" | "tfoot" => body.extend(child.child_elements().filter(|r| tag(r) == "tr")),
            _ => {}
        }
    }
    // Without a thead, a first row of nothing but `th`s is the header.
    if head.is_empty()
        && let Some(first) = body.first()
    {
        let cells = cells_of(first);
        if !cells.is_empty() && cells.iter().all(|c| tag(c) == "th") {
            head.push(body.remove(0));
        }
    }
    let headers: Vec<String> = head
        .first()
        .map(|r| {
            cells_of(r)
                .iter()
                .take(MAX_CELLS)
                .map(|c| label_or_type(&text_of(c)))
                .collect()
        })
        .unwrap_or_default();
    let first_header_empty = headers.first().is_some_and(|h| h == "{empty}");

    let mut columns = head.first().map_or(0, |r| cells_of(r).len());
    let mut kinds: Vec<String> = Vec::new();
    let mut row_labels: Vec<String> = Vec::new();
    for row in &body {
        let cells = cells_of(row);
        columns = columns.max(cells.len());
        for (i, cell) in cells.iter().take(MAX_CELLS).enumerate() {
            let kind = links.first_in(cell).map_or_else(
                || type_of(&text_of(cell)).to_owned(),
                |p| format!("link {p}"),
            );
            match kinds.get_mut(i) {
                Some(k) => *k = merge_kind(k, &kind),
                None => kinds.push(kind),
            }
        }
        if let Some(first) = cells.first()
            && (tag(first) == "th" || first_header_empty)
            && row_labels.len() < MAX_CELLS
        {
            row_labels.push(label_or_type(&text_of(first)));
        }
    }
    kinds.resize(columns.min(MAX_CELLS), "empty".to_owned());
    TableShape {
        selector: selector_of(t),
        caption: t
            .child_elements()
            .find(|c| tag(c) == "caption")
            .map(|c| label_or_type(&text_of(&c))),
        headers,
        columns: Range::one(columns),
        rows: Range::one(body.len()),
        cells: kinds,
        row_labels,
    }
}

/// A text's type in braces, never the text: list items and link texts are
/// the app's own data (note titles, names), so the label rule never applies.
fn typed(text: &str) -> String {
    format!("{{{}}}", type_of(text))
}

fn list_shape(l: &ElementRef<'_>, links: &Links) -> Option<ListShape> {
    let items: Vec<ElementRef<'_>> = l.child_elements().filter(|c| tag(c) == "li").collect();
    if items.len() < 2 {
        return None;
    }
    let entries = items
        .iter()
        .take(MAX_ITEMS)
        .map(|li| {
            let anchor = li
                .descendent_elements()
                .find(|a| tag(a) == "a" && a.attr("href").and_then(|h| links.pattern(h)).is_some());
            match anchor {
                Some(a) => ListItem {
                    link: a.attr("href").and_then(|h| links.pattern(h)),
                    text: typed(&text_of(&a)),
                },
                None => ListItem {
                    link: None,
                    text: typed(&text_of(li)),
                },
            }
        })
        .collect();
    Some(ListShape {
        selector: selector_of(l),
        items: Range::one(items.len()),
        entries,
    })
}

/// `index.md` lines for one page shape.
pub(super) fn markdown(shape: &PageShape) -> String {
    let c = |s: &str| s.replace(['|', '`'], "");
    let join = |items: &[String], sep: &str| {
        items
            .iter()
            .map(|i| i.replace(['|', '`'], ""))
            .collect::<Vec<_>>()
            .join(sep)
    };
    let mut md = String::new();
    if let Some(t) = &shape.title {
        md.push_str(&format!("- title: {}\n", c(t)));
    }
    for (name, list) in [("h1", &shape.h1), ("h2", &shape.h2), ("h3", &shape.h3)] {
        if !list.is_empty() {
            md.push_str(&format!("- {name}: {}\n", c(&list.join(", "))));
        }
    }
    for a in &shape.addresses {
        md.push_str(&format!(
            "- addresses: `{}` \u{2192} `{}` ({})\n",
            c(&a.selector),
            c(&a.pattern),
            a.count
        ));
    }
    if shape.addresses_more > 0 {
        md.push_str(&format!(
            "- {} more address groups not listed\n",
            shape.addresses_more
        ));
    }
    for t in &shape.tables {
        md.push_str(&format!("- table `{}`", c(&t.selector)));
        if let Some(cap) = &t.caption {
            md.push_str(&format!(", caption {}", c(cap)));
        }
        md.push_str(&format!(": {} rows x {} columns\n", t.rows, t.columns));
        if !t.headers.is_empty() {
            md.push_str(&format!("  - headers: {}\n", join(&t.headers, " | ")));
        }
        if !t.cells.is_empty() {
            md.push_str(&format!("  - cells: {}\n", join(&t.cells, " | ")));
        }
        if !t.row_labels.is_empty() {
            md.push_str(&format!(
                "  - row labels: {}\n",
                c(&t.row_labels.join(", "))
            ));
        }
    }
    if shape.tables_more > 0 {
        md.push_str(&format!("- {} more tables not listed\n", shape.tables_more));
    }
    for l in &shape.lists {
        md.push_str(&format!("- list `{}`: {} items\n", c(&l.selector), l.items));
        for e in &l.entries {
            match &e.link {
                Some(link) => {
                    md.push_str(&format!("  - link `{}`, text {}\n", c(link), c(&e.text)))
                }
                None => md.push_str(&format!("  - text {}\n", c(&e.text))),
            }
        }
    }
    if shape.lists_more > 0 {
        md.push_str(&format!("- {} more lists not listed\n", shape.lists_more));
    }
    if !shape.definitions.is_empty() {
        let pairs: Vec<String> = shape
            .definitions
            .iter()
            .map(|d| format!("{}: {}", d.term, d.value))
            .collect();
        md.push_str(&format!("- definitions: {}\n", c(&pairs.join(", "))));
    }
    if md.is_empty() {
        md.push_str("- nothing recognised (no tables, lists or headings)\n");
    }
    md
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may panic; the crate denies it elsewhere
mod tests {
    use super::*;

    const PAGE: &str = "https://notes.example.com/overview/";

    fn shape(html: &str) -> PageShape {
        PageShape::of(html, PAGE)
    }

    #[test]
    fn labels_are_short_plain_words() {
        for kept in [
            "On-site",
            "Score",
            "Due date",
            "  Due \n  date ",
            "a b c",
            "Beta Gamma",
        ] {
            assert!(is_label(kept), "{kept:?} should be a label");
        }
        for typed in [
            "",
            "   ",
            "Ada Lovelace Example Person",
            "one two three four",
            "Week 12",
            "zq-secret-cell-123",
            "42",
            "-lead",
            "trail-",
            "two  -words",
            "a--b",
            "Café",
            "Jane O'Neil",
            "ABCDEFGHIJKLMNOPQRSTUVWXY",
            "Alpha, Beta",
        ] {
            assert!(!is_label(typed), "{typed:?} should not be a label");
        }
        // 24 characters is the longest.
        assert!(is_label("abcdefghijk lmnopqrstuvw"));
        assert!(!is_label("abcdefghijk lmnopqrstuvwx"));
    }

    #[test]
    fn text_that_is_not_a_label_becomes_its_type() {
        assert_eq!(label_or_type("Score"), "Score");
        assert_eq!(label_or_type(""), "{empty}");
        assert_eq!(label_or_type(" \n "), "{empty}");
        for n in ["42", "1,234.5", "87%", "-3", "0.5"] {
            assert_eq!(label_or_type(n), "{number}", "{n}");
        }
        for d in [
            "2026-01-31",
            "31/01/2026",
            "31-Jan",
            "31 Jan 2026",
            "Jan 31",
            "31.01.2026",
            "January 31, 2026",
        ] {
            assert_eq!(label_or_type(d), "{date}", "{d}");
        }
        for t in ["Week 12", "zq-secret-cell-123", "a@b.c", "1-2", "10:30"] {
            assert_eq!(label_or_type(t), "{text}", "{t}");
        }
        assert_eq!(type_of("Ada Lovelace Example Person"), "text");
    }

    #[test]
    fn a_table_with_a_thead() {
        let s = shape(
            r#"<html><head><title>Overview</title></head><body><h1>Overview</h1>
            <table id="overview-table"><caption>Weekly figures</caption>
            <thead><tr><th>Item</th><th>2026-01-05</th><th>2026-01-12</th></tr></thead>
            <tbody>
            <tr><th>Alpha</th><td>87%</td><td>12</td></tr>
            <tr><th>Beta Gamma</th><td>zq-secret-cell-123</td><td></td></tr>
            <tr><th>Overall</th><td>4.5</td><td>7</td></tr>
            </tbody></table></body></html>"#,
        );
        assert_eq!(s.title.as_deref(), Some("Overview"));
        assert_eq!(s.h1, vec!["Overview"]);
        let t = &s.tables[0];
        assert_eq!(t.selector, "table#overview-table");
        assert_eq!(t.caption.as_deref(), Some("Weekly figures"));
        assert_eq!(t.headers, vec!["Item", "{date}", "{date}"]);
        assert_eq!((t.columns, t.rows), (Range::one(3), Range::one(3)));
        assert_eq!(t.cells, vec!["text", "mixed", "number"]);
        assert_eq!(t.row_labels, vec!["Alpha", "Beta Gamma", "Overall"]);
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("zq-secret-cell-123"), "{json}");
    }

    #[test]
    fn a_table_with_row_ths_and_no_thead() {
        let s = shape(
            r#"<table class="grid"><tr><th>Name</th><th>Score</th></tr>
            <tr><th>Alpha</th><td>1</td></tr><tr><th>Beta</th><td>2</td></tr></table>"#,
        );
        let t = &s.tables[0];
        assert_eq!(t.selector, "table.grid");
        assert_eq!(t.headers, vec!["Name", "Score"]);
        assert_eq!(t.rows, Range::one(2));
        assert_eq!(t.row_labels, vec!["Alpha", "Beta"]);
        assert_eq!(t.cells, vec!["text", "number"]);
    }

    #[test]
    fn a_first_row_of_mixed_cells_is_data_not_a_header() {
        let s = shape("<table><tr><th>Alpha</th><td>1</td></tr></table>");
        let t = &s.tables[0];
        assert!(t.headers.is_empty());
        assert_eq!(t.rows, Range::one(1));
        assert_eq!(t.row_labels, vec!["Alpha"]);
    }

    #[test]
    fn an_empty_first_header_labels_the_rows() {
        let s = shape(
            "<table><thead><tr><th></th><th>Score</th></tr></thead>\
             <tr><td>Alpha</td><td>1</td></tr><tr><td>x1</td><td>2</td></tr></table>",
        );
        assert_eq!(s.tables[0].headers, vec!["{empty}", "Score"]);
        assert_eq!(s.tables[0].row_labels, vec!["Alpha", "{text}"]);
    }

    #[test]
    fn link_cells_carry_their_pattern_and_never_a_query_value() {
        let s = shape(
            r#"<table><tr><th>Note</th></tr>
            <tr><td><a href="/notes/42?tab=zq-secret-cell-123">Open</a></td></tr>
            <tr><td><a href="../notes/7">Open</a></td></tr>
            <tr><td><a href="https://other.example.net/x/1">Away</a></td></tr></table>"#,
        );
        let t = &s.tables[0];
        // Three different links in one column.
        assert_eq!(t.cells, vec!["mixed"]);
        let one = shape(
            r#"<table><tr><td><a href="/notes/42?tab=zq-secret-cell-123">a</a></td></tr>
            <tr><td><a href="/notes/7?tab=y">b</a></td></tr></table>"#,
        );
        assert_eq!(one.tables[0].cells, vec!["link /notes/{id}?tab"]);
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("zq-secret"), "{json}");
        let links = Links::new(PAGE);
        assert_eq!(links.pattern("../notes/7").as_deref(), Some("/notes/{id}"));
        assert_eq!(links.pattern("x/y").as_deref(), Some("/overview/x/y"));
        assert_eq!(links.pattern("#top"), None);
        assert_eq!(links.pattern("mailto:a@b.c"), None);
        assert_eq!(links.pattern("javascript:void(0)"), None);
        assert_eq!(
            links.pattern("https://cdn7.example.net/a/1").as_deref(),
            Some("https://{n}.example.net")
        );
    }

    #[test]
    fn a_list_of_links() {
        let s = shape(
            r#"<ul id="recent"><li><a href="/notes/1">Shopping list</a></li>
            <li><a href="/notes/22">Meeting at 10</a></li></ul>
            <ol><li>One</li></ol><ul><li>Plain</li><li>2026-01-31</li></ul>"#,
        );
        assert_eq!(s.lists.len(), 2, "a list of one item is skipped");
        let l = &s.lists[0];
        assert_eq!(l.selector, "ul#recent");
        assert_eq!(l.items, Range::one(2));
        assert_eq!(
            l.entries,
            vec![
                ListItem {
                    link: Some("/notes/{id}".into()),
                    text: "{text}".into()
                },
                ListItem {
                    link: Some("/notes/{id}".into()),
                    text: "{text}".into()
                },
            ]
        );
        assert_eq!(s.lists[1].selector, "ul:nth-of-type(2)");
        assert_eq!(s.lists[1].entries[1].text, "{date}");
    }

    #[test]
    fn list_and_link_texts_are_only_ever_typed() {
        let s = shape(
            r#"<ul><li><a href="/notes/1">First note</a></li><li><a href="/notes/2">Second note</a></li></ul>
            <ul><li>Plain words</li><li>Ideas</li></ul>
            <table><tr><td><a href="/notes/1">First note</a></td></tr></table>"#,
        );
        for l in &s.lists {
            assert!(l.entries.iter().all(|e| e.text == "{text}"), "{l:?}");
        }
        let out = format!("{}{}", serde_json::to_string(&s).unwrap(), markdown(&s));
        for word in ["First note", "Second note", "Plain words", "Ideas"] {
            assert!(!out.contains(word), "{word} in {out}");
        }
    }

    #[test]
    fn definition_lists_keep_term_labels_and_value_types() {
        let s = shape(
            "<dl><dt>Score</dt><dd>87%</dd><dt>Due date</dt><dd>31 Jan 2026</dd><dt>Owner</dt><dd>Ada Lovelace</dd></dl>",
        );
        let pairs: Vec<(&str, &str)> = s
            .definitions
            .iter()
            .map(|d| (d.term.as_str(), d.value.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![("Score", "number"), ("Due date", "date"), ("Owner", "text")]
        );
    }

    #[test]
    fn selectors_prefer_a_plain_id_then_a_class_then_a_position() {
        let s = shape(
            r#"<table id="a1b2c3d4"></table><table id="ok-id"></table>
            <table class="x9y8z7 grid"></table><table class="  "></table><table></table>"#,
        );
        let sel: Vec<&str> = s.tables.iter().map(|t| t.selector.as_str()).collect();
        assert_eq!(
            sel,
            vec![
                "table:nth-of-type(1)",
                "table#ok-id",
                "table.grid",
                "table:nth-of-type(4)",
                "table:nth-of-type(5)"
            ]
        );
    }

    #[test]
    fn every_list_is_capped() {
        let tables = "<table></table>".repeat(13);
        let lists = "<ul><li>a</li><li>b</li></ul>".repeat(12);
        let headings = "<h2>Alpha</h2>".repeat(15);
        let items = format!("<ul>{}</ul>", "<li>Item</li>".repeat(40));
        let cols = format!("<table><tr>{}</tr></table>", "<th>Head</th>".repeat(50));
        let rows = format!(
            "<table><tr><th>H</th></tr>{}</table>",
            "<tr><th>Row</th></tr>".repeat(50)
        );
        let defs = format!("<dl>{}</dl>", "<dt>Term</dt><dd>1</dd>".repeat(30));
        let s = shape(&format!(
            "{cols}{rows}{items}{lists}{headings}{defs}{tables}"
        ));
        assert_eq!(s.tables.len(), MAX_TABLES);
        assert_eq!(s.tables_more, 13 + 2 - 10);
        assert_eq!(s.lists.len(), MAX_TABLES);
        assert_eq!(s.lists_more, 12 + 1 - 10);
        assert_eq!(s.h2.len(), MAX_HEADINGS);
        assert_eq!(s.definitions.len(), MAX_DEFINITIONS);
        let wide = s.tables.iter().find(|t| t.columns.max == 50).unwrap();
        assert_eq!(wide.headers.len(), MAX_CELLS);
        let tall = s.tables.iter().find(|t| t.rows.max == 50).unwrap();
        assert_eq!(tall.row_labels.len(), MAX_CELLS);
        assert!(s.lists.iter().all(|l| l.entries.len() <= MAX_ITEMS));
        assert!(s.lists.iter().any(|l| l.items.max == 40));
    }

    #[test]
    fn visits_merge_by_selector_with_counts_as_ranges() {
        let one = shape(
            r#"<h1>Alpha</h1><table id="t"><tr><th>Item</th><th>Score</th></tr>
            <tr><th>Alpha</th><td>1</td></tr></table>"#,
        );
        let two = shape(
            r#"<h1>Beta</h1><table id="t"><tr><th>Item</th><th>2026-01-05</th></tr>
            <tr><th>Alpha</th><td>x1</td></tr><tr><th>Beta</th><td>2</td></tr></table>
            <table id="u"></table>"#,
        );
        let mut merged = one.clone();
        merged.merge(&two);
        // Two labels in the same slot are not a label any more.
        assert_eq!(merged.h1, vec!["{text}"]);
        let t = &merged.tables[0];
        assert_eq!(t.rows, Range { min: 1, max: 2 });
        // A label on one visit, a type on the other: the type.
        assert_eq!(t.headers, vec!["Item", "{date}"]);
        assert_eq!(t.cells, vec!["text", "mixed"]);
        assert_eq!(t.row_labels, vec!["Alpha", "Beta"]);
        assert_eq!(merged.tables.len(), 2);
        assert_eq!(merge_text("Same", "Same"), "Same");
        assert_eq!(merge_text("{number}", "{empty}"), "{text}");
    }

    #[test]
    fn nothing_but_labels_and_types_reach_the_output() {
        let s = shape(
            r#"<title>Ada Lovelace Example Person</title><h1>Ada Lovelace Example Person</h1>
            <table id="t"><caption>Ada Lovelace Example Person</caption>
            <tr><th>Ada Lovelace Example Person</th><th>zq-secret-cell-123</th></tr>
            <tr><th>Ada Lovelace Example Person</th><td>zq-secret-cell-123</td></tr></table>
            <dl><dt>zq-secret-cell-123</dt><dd>zq-secret-cell-123</dd></dl>
            <ul><li><a href="/u/zq-secret-cell-123">zq-secret-cell-123</a></li><li>Ada Lovelace Example Person</li></ul>"#,
        );
        let out = format!("{}{}", serde_json::to_string(&s).unwrap(), markdown(&s));
        assert!(!out.contains("zq-secret"), "{out}");
        assert!(!out.contains("Lovelace"), "{out}");
    }

    #[test]
    fn addresses_group_by_element_attribute_and_pattern() {
        let s = shape(
            r##"<a href="/notes/1">Ada Lovelace Example Person</a><a href="/notes/2">x</a>
            <a href="https://other.example.org/x">off</a><a href="#top">top</a>
            <button data-page-url="/section/abc123def/">Open</button>
            <div data-href="/settings">s</div><span data-other="/nope">n</span>"##,
        );
        let got: Vec<(String, String, u64)> = s
            .addresses
            .iter()
            .map(|a| (a.selector.clone(), a.pattern.clone(), a.count))
            .collect();
        assert!(
            got.contains(&("a[href]".into(), "/notes/{id}".into(), 2)),
            "{got:?}"
        );
        assert!(
            got.iter()
                .any(|(sel, pat, n)| sel == "button[data-page-url]"
                    && pat.starts_with("/section/{")
                    && *n == 1)
        );
        assert!(got.contains(&("div[data-href]".into(), "/settings".into(), 1)));
        assert_eq!(
            got.len(),
            3,
            "off-origin, fragment and other attrs: {got:?}"
        );
        let md = markdown(&s);
        assert!(
            md.starts_with("- addresses: `a[href]` \u{2192} `/notes/{id}` (2)"),
            "{md}"
        );
    }

    #[test]
    fn addresses_never_hold_a_value_or_text() {
        let s = shape(
            r#"<button data-page-url="/people/zq-secret-cell-123/">Ada Lovelace Example Person</button>
            <a href="/u/zq-secret-cell-123?q=zq-secret-cell-123">Ada Lovelace Example Person</a>"#,
        );
        assert!(!s.addresses.is_empty());
        let out = format!("{}{}", serde_json::to_string(&s).unwrap(), markdown(&s));
        assert!(!out.contains("zq-secret"), "{out}");
        assert!(!out.contains("Lovelace"), "{out}");
    }

    #[test]
    fn addresses_are_capped_with_an_overflow_count_and_merge_by_group() {
        let mut body = String::new();
        for i in 0..(MAX_ADDRESSES + 5) {
            body.push_str(&format!(
                "<a href=\"/notes{}\">x</a>",
                "/notes".repeat(i + 1)
            ));
        }
        let mut a = shape(&body);
        assert_eq!(a.addresses.len(), MAX_ADDRESSES);
        assert_eq!(a.addresses_more, 5);

        let mut one = shape(r#"<a href="/notes/1">a</a>"#);
        one.merge(&shape(
            r#"<a href="/notes/1">a</a><a href="/notes/2">b</a><b data-url="/z">z</b>"#,
        ));
        assert_eq!(one.addresses.len(), 2);
        let link = one.addresses.iter().find(|x| x.selector == "a[href]");
        assert_eq!(link.map(|x| x.count), Some(2));
        a.merge(&shape(r#"<a href="/brand-new/x">a</a>"#));
        assert_eq!(a.addresses.len(), MAX_ADDRESSES);
        assert!(a.addresses_more >= 5);
    }

    #[test]
    fn a_page_with_nothing_in_it_is_empty() {
        assert!(shape("<html><body><p>Hello there</p></body></html>").is_empty());
        assert!(shape("").is_empty());
    }
}
