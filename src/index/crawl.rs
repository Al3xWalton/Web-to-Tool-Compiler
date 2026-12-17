//! The indexer's own exploration: once the user has signed in, it follows the
//! app's links by itself, in the start tab, so the recorder sees the reads the
//! pages make.
//!
//! What it does and does not do:
//! - **Moves by `goto` only.** It never clicks, types or submits. The only
//!   scripts it runs are [`LINK_SCRIPT`] and [`PASSWORD_SCRIPT`] (and the
//!   recorder's landmark script on its own).
//! - **Reads only link targets.** A page script hands back `a.href` strings and
//!   the page addresses in `data-*` attributes (such as `data-page-url`);
//!   Rust validates each with the indexer's fail-closed URL parsing and keeps
//!   it only if [`Frontier::offer`] says so (same app origin, not a sign-in or
//!   log-out or delete-style or file link, a new URL, and under the limit for
//!   its path pattern).
//! - **Never prints a link.** URLs hold ids and names; progress is counts.
//!
//! [`Frontier`] is the pure part (which links, in what order, how many) and
//! [`signed_in`] the pure sign-in rule; [`run`] drives Chrome with them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chromiumoxide::Page;
use serde::Serialize;

use super::pattern;
use super::record::Stop;

/// Words that mark a link as one that could change the account or end the
/// session. A link whose path or query (lowercased, percent-decoded) contains
/// any of them is never visited. The list covers links that start timed
/// attempts, show a sign-in code, report an item, or duplicate or change one.
/// It can never be complete: an app can change something on a plain page visit.
pub const UNSAFE_WORDS: [&str; 45] = [
    "logout",
    "log_out",
    "log-out",
    "signout",
    "sign_out",
    "sign-out",
    "logoff",
    "delete",
    "destroy",
    "remove",
    "unsubscribe",
    "cancel",
    "revoke",
    "deactivate",
    "disable",
    "reset",
    "archive",
    "leave",
    "unenroll",
    "download",
    "export",
    "confirm",
    "approve",
    "reject",
    "accept",
    "decline",
    "masquerade",
    "impersonate",
    // Tool-launch pages auto-submit a form that sends the user's identity to
    // a third party, which can create an account there.
    "launch",
    "external_tool",
    // Links that start timed attempts, show a sign-in code, report an item, or duplicate or
    // change one.
    "taking",
    "take_quiz",
    "attempt",
    "quiz_session",
    "start_quiz",
    "submit",
    "report",
    "flag",
    "duplicate",
    "login",
    "qr",
    "mfa",
    "otp",
    "token",
    "password",
];

/// File extensions that are downloads or media, not pages.
pub const FILE_EXTENSIONS: [&str; 18] = [
    "pdf", "zip", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "csv", "mp3", "mp4", "mov", "png",
    "jpg", "jpeg", "gif", "svg", "ics",
];

/// Most links visited per path pattern.
pub const PER_PATTERN: usize = 3;
/// The default number of pages visited.
pub const DEFAULT_MAX_PAGES: usize = 150;
/// The most pages `--max-pages` may ask for.
pub const MAX_PAGES_CAP: usize = 500;
/// The most distinct URLs remembered; past it new links count as skipped.
const MAX_SEEN: usize = 20_000;
/// The most links taken from one page.
const MAX_LINKS_PER_PAGE: usize = 500;
/// The sign-in rule must hold this long before crawling starts.
const SIGN_IN_STEADY: Duration = Duration::from_secs(3);
/// How often the start tab is looked at while waiting for the sign-in.
const SIGN_IN_POLL: Duration = Duration::from_millis(500);
/// After a navigation, how long the page's own fetches get to finish.
const SETTLE: Duration = Duration::from_millis(1500);
/// The least time between two navigations.
const NAV_GAP: Duration = Duration::from_secs(1);
/// How long one navigation may take.
const NAV_TIMEOUT: Duration = Duration::from_secs(20);
/// Landings outside the app in a row that mean the session ended.
const OFF_APP_LIMIT: u32 = 3;

/// Collects `a[href]` and the page addresses an app keeps in `data-*`
/// attributes of any element (`data-page-url`, `data-href`, `data-url`,
/// `data-link`, `data-target-url`, `data-src-url`), as absolute URLs against the
/// page's base, and returns them as a JSON array of strings, nothing else: no
/// text, no other attribute. Links with a `download` attribute are skipped. At
/// most 500 in all. It reads and never clicks; Rust judges each one.
pub const LINK_SCRIPT: &str = r#"(function () {
  var out = [];
  var anchors = document.querySelectorAll('a[href]');
  for (var i = 0; i < anchors.length && out.length < 500; i++) {
    var a = anchors[i];
    if (a.hasAttribute('download')) { continue; }
    if (typeof a.href === 'string') { out.push(a.href); }
  }
  var names = ['pageUrl', 'href', 'url', 'link', 'targetUrl', 'srcUrl'];
  var tagged = document.querySelectorAll('[data-page-url],[data-href],[data-url],[data-link],[data-target-url],[data-src-url]');
  for (var j = 0; j < tagged.length && out.length < 500; j++) {
    for (var k = 0; k < names.length && out.length < 500; k++) {
      var raw = tagged[j].dataset[names[k]];
      if (typeof raw !== 'string' || raw === '') { continue; }
      try { out.push(new URL(raw, document.baseURI).href); } catch (e) { }
    }
  }
  return JSON.stringify(out);
})()"#;

/// Counts the password fields of the page and returns only the number. Used
/// only to notice the sign-in: a signed-in page can hold a password field
/// (a change-password form), so it never ends the exploring.
pub const PASSWORD_SCRIPT: &str = "document.querySelectorAll('input[type=password]').length";

/// Why exploring stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CrawlEnd {
    /// Every link worth visiting was visited.
    QueueEmpty,
    /// `--max-pages` was reached.
    MaxPages,
    /// A visited page landed under a sign-in path, or three in a row landed
    /// outside the app.
    SessionEnded,
    /// The window was closed.
    WindowClosed,
    /// `--minutes` ran out.
    TimeUp,
    /// Ctrl-C or SIGTERM.
    Interrupted,
    /// No signed-in page was seen, so nothing was explored.
    NoSignIn,
}

impl CrawlEnd {
    /// The reason in plain words, for `index.md`.
    pub fn words(self) -> &'static str {
        match self {
            Self::QueueEmpty => "every link worth visiting was visited",
            Self::MaxPages => "the page limit was reached",
            Self::SessionEnded => "a page led back to sign-in, so the session seemed to end",
            Self::WindowClosed => "the window was closed",
            Self::TimeUp => "the time ran out",
            Self::Interrupted => "it was interrupted",
            Self::NoSignIn => "no signed-in page was seen",
        }
    }
}

/// What the start tab showed the last time the sign-in wait looked at it.
/// Values-free: where it was, never the address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastSeen {
    /// `app page`, `sign-in path on the app`, `other origin <origin>` (the
    /// origin by the host-label rule, such as `https://login.{n}.example.com`)
    /// or `unknown` when the address could not be read.
    #[serde(rename = "where")]
    pub where_: String,
    /// Whether a password field was showing. `None` when it was not looked
    /// for: scripts run only on an app page outside the sign-in paths.
    pub password_field: Option<bool>,
}

impl LastSeen {
    /// The line for the user: where the window was and whether a password
    /// field was showing.
    pub fn words(&self) -> String {
        let field = match self.password_field {
            Some(true) => "a password field was showing",
            Some(false) => "no password field was showing",
            None => "it was not checked for a password field",
        };
        format!("the window was last on {} ({field})", self.where_)
    }
}

/// What the exploration did. Written into `index.json` as `crawl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Crawl {
    /// Pages loaded and read, the signed-in start page included.
    pub pages_visited: usize,
    /// Distinct path patterns among them.
    pub kinds: usize,
    /// Distinct links skipped as unsafe: sign-in, log-out or delete-style,
    /// file-like, or not parseable.
    pub skipped_unsafe: u64,
    /// Distinct links skipped because their path pattern already had its
    /// visits.
    pub skipped_full: u64,
    /// Why it stopped.
    pub stopped_because: CrawlEnd,
    /// What the window showed when the sign-in wait last looked, if it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<LastSeen>,
}

/// The crawl's progress, shared with the flow so a stop from outside still
/// leaves the numbers.
#[derive(Debug)]
pub struct State {
    crawl: Crawl,
    started: bool,
    ended: bool,
}

impl State {
    /// Nothing explored yet.
    pub fn new() -> Self {
        Self {
            crawl: Crawl {
                pages_visited: 0,
                kinds: 0,
                skipped_unsafe: 0,
                skipped_full: 0,
                stopped_because: CrawlEnd::NoSignIn,
                last_seen: None,
            },
            started: false,
            ended: false,
        }
    }

    /// The numbers, with the reason taken from why recording stopped when the
    /// crawl did not end by itself.
    pub fn final_crawl(&self, stop: Stop) -> Crawl {
        let mut crawl = self.crawl.clone();
        if !self.ended {
            crawl.stopped_because = if !self.started {
                CrawlEnd::NoSignIn
            } else {
                match stop {
                    Stop::Closed | Stop::Crawled => CrawlEnd::WindowClosed,
                    Stop::TimedOut => CrawlEnd::TimeUp,
                    Stop::Interrupted => CrawlEnd::Interrupted,
                }
            };
        }
        crawl
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How exploring goes.
#[derive(Debug, Clone)]
pub struct Config {
    /// Origins (or URLs) that belong to the app.
    pub origins: Vec<String>,
    /// Path prefixes of sign-in pages.
    pub sign_in_paths: Vec<String>,
    /// The most pages to visit (1 to [`MAX_PAGES_CAP`]).
    pub max_pages: usize,
    /// How long to wait for the sign-in before giving up.
    pub wait: Duration,
}

/// The sign-in rule: the start tab is on an app origin, outside every sign-in
/// path, and shows no password field.
pub fn signed_in(on_app_origin: bool, in_sign_in_path: bool, password_fields: u64) -> bool {
    on_app_origin && !in_sign_in_path && password_fields == 0
}

/// Which links are worth visiting, in which order.
pub struct Frontier {
    origins: HashSet<String>,
    sign_in_paths: Vec<String>,
    seen: HashSet<String>,
    per_pattern: HashMap<String, usize>,
    queue: VecDeque<String>,
    /// Distinct links skipped as unsafe.
    pub skipped_unsafe: u64,
    /// Distinct links skipped because their pattern was full.
    pub skipped_full: u64,
}

impl Frontier {
    /// An empty frontier for an app.
    pub fn new(origins: &[String], sign_in_paths: Vec<String>) -> Self {
        Self {
            origins: origins
                .iter()
                .filter_map(|o| pattern::parse(o))
                .map(|p| p.origin)
                .collect(),
            sign_in_paths,
            seen: HashSet::new(),
            per_pattern: HashMap::new(),
            queue: VecDeque::new(),
            skipped_unsafe: 0,
            skipped_full: 0,
        }
    }

    /// Whether a URL is on an app origin.
    pub fn is_app(&self, url: &str) -> bool {
        pattern::parse(url).is_some_and(|p| self.origins.contains(&p.origin))
    }

    /// Whether a URL's path starts with a sign-in path.
    pub fn is_sign_in(&self, url: &str) -> bool {
        pattern::parse(url).is_some_and(|p| p.is_sign_in(&self.sign_in_paths))
    }

    /// The path pattern of a URL, without its query: `origin/path`.
    pub fn pattern_of(url: &str) -> Option<String> {
        pattern::parse(url).map(|p| format!("{}{}", p.origin, p.path))
    }

    /// Marks the page the crawl starts from as visited and counts it against
    /// its pattern.
    pub fn seed(&mut self, url: &str) {
        self.seen.insert(strip_fragment(url).to_owned());
        if let Some(pattern) = Self::pattern_of(url) {
            *self.per_pattern.entry(pattern).or_default() += 1;
        }
    }

    /// Considers one link found on a page: keeps it (queued, once) or counts
    /// why not. Links off the app and non-http(s) links are dropped without
    /// a count.
    pub fn offer(&mut self, link: &str) {
        let link = strip_fragment(link);
        let web = link.starts_with("http://") || link.starts_with("https://");
        let Some(parsed) = pattern::parse(link) else {
            // A web link that fails the strict parse is skipped and counted.
            if web && self.seen.len() < MAX_SEEN && self.seen.insert(link.to_owned()) {
                self.skipped_unsafe += 1;
            }
            return;
        };
        if !self.origins.contains(&parsed.origin) {
            return;
        }
        if self.seen.len() >= MAX_SEEN {
            self.skipped_full += 1;
            return;
        }
        if !self.seen.insert(link.to_owned()) {
            return;
        }
        if parsed.is_sign_in(&self.sign_in_paths) || unsafe_link(link) {
            self.skipped_unsafe += 1;
            return;
        }
        let count = self
            .per_pattern
            .entry(format!("{}{}", parsed.origin, parsed.path))
            .or_default();
        if *count >= PER_PATTERN {
            self.skipped_full += 1;
            return;
        }
        *count += 1;
        self.queue.push_back(link.to_owned());
    }

    /// The next link to visit, oldest first, given how many pages are
    /// visited so far; or why there is nothing more to do.
    ///
    /// # Errors
    /// [`CrawlEnd::MaxPages`] when `visited` has reached `max_pages` (clamped
    /// to 1 to [`MAX_PAGES_CAP`]); [`CrawlEnd::QueueEmpty`] when no link is
    /// left.
    pub fn next_visit(&mut self, visited: usize, max_pages: usize) -> Result<String, CrawlEnd> {
        if visited >= max_pages.clamp(1, MAX_PAGES_CAP) {
            return Err(CrawlEnd::MaxPages);
        }
        self.queue.pop_front().ok_or(CrawlEnd::QueueEmpty)
    }
}

fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or_default()
}

/// Whether a link's path or query holds an [`UNSAFE_WORDS`] word, or its file
/// name ends in a file-like extension.
fn unsafe_link(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return true;
    };
    let rest = strip_fragment(rest);
    let start = rest.find(['/', '?']).unwrap_or(rest.len());
    let path_query = percent_decode_lower(&rest[start..]);
    if UNSAFE_WORDS.iter().any(|w| path_query.contains(w)) {
        return true;
    }
    let path = path_query.split('?').next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| FILE_EXTENSIONS.contains(&ext))
}

/// Lowercases and decodes `%XX` for ASCII bytes, so `%64elete` is `delete`.
fn percent_decode_lower(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| char::from(b).to_digit(16);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
            && let Ok(byte) = u8::try_from(h * 16 + l)
            && byte.is_ascii()
        {
            out.push(char::from(byte).to_ascii_lowercase());
            i += 3;
        } else {
            out.push(char::from(bytes[i]).to_ascii_lowercase());
            i += 1;
        }
    }
    out
}

/// The tab's current URL, if it can be read.
async fn current_url(page: &Page) -> Option<String> {
    page.url().await.ok().flatten()
}

/// The number of password fields, run only on an app page.
async fn password_fields(page: &Page) -> Option<u64> {
    page.evaluate(PASSWORD_SCRIPT)
        .await
        .ok()?
        .into_value::<u64>()
        .ok()
}

/// The links of the page, as strings for [`Frontier::offer`] to judge.
async fn page_links(page: &Page) -> Option<Vec<String>> {
    let raw = page
        .evaluate(LINK_SCRIPT)
        .await
        .ok()?
        .into_value::<String>()
        .ok()?;
    let mut links: Vec<String> = serde_json::from_str(&raw).ok()?;
    links.truncate(MAX_LINKS_PER_PAGE);
    Some(links)
}

/// Waits until the start tab has held the sign-in rule for a few seconds on
/// one URL, and returns that URL. `None` once `wait` has passed without it.
async fn wait_for_sign_in(
    page: &Page,
    frontier: &Frontier,
    wait: Duration,
    progress: &impl Fn(&str),
    shared: &Mutex<State>,
) -> Option<String> {
    let mut steady: Option<(String, Instant)> = None;
    let began = Instant::now();
    let mut minutes_told = 0u64;
    loop {
        tokio::time::sleep(SIGN_IN_POLL).await;
        if began.elapsed() >= wait {
            return None;
        }
        let gone = began.elapsed().as_secs() / 60;
        if gone > minutes_told {
            minutes_told = gone;
            progress(&waiting_line(wait, began.elapsed()));
        }
        let Some(url) = current_url(page).await else {
            steady = None;
            lock(shared).crawl.last_seen = Some(LastSeen {
                where_: "unknown".to_owned(),
                password_field: None,
            });
            continue;
        };
        let on_app = frontier.is_app(&url);
        let in_sign_in = frontier.is_sign_in(&url);
        // Scripts only ever run on an app page outside the sign-in paths.
        let passwords = if on_app && !in_sign_in {
            match password_fields(page).await {
                Some(n) => n,
                None => {
                    steady = None;
                    continue;
                }
            }
        } else {
            0
        };
        lock(shared).crawl.last_seen = Some(last_seen(
            &url,
            on_app,
            in_sign_in,
            (on_app && !in_sign_in).then_some(passwords > 0),
        ));
        if !signed_in(on_app, in_sign_in, passwords) {
            steady = None;
            continue;
        }
        match &steady {
            Some((seen_url, since)) if *seen_url == url => {
                if since.elapsed() >= SIGN_IN_STEADY {
                    return Some(url);
                }
            }
            _ => steady = Some((url, Instant::now())),
        }
    }
}

/// Where a URL is, in words that hold no value (see [`LastSeen`]).
fn last_seen(url: &str, on_app: bool, in_sign_in: bool, password_field: Option<bool>) -> LastSeen {
    let where_ = if on_app && in_sign_in {
        "sign-in path on the app".to_owned()
    } else if on_app {
        "app page".to_owned()
    } else if let Some(parsed) = pattern::parse(url) {
        format!("other origin {}", super::other_origin(&parsed.origin))
    } else {
        "unknown".to_owned()
    };
    LastSeen {
        where_,
        password_field,
    }
}

/// The once-a-minute wait line: a count of minutes, never a URL.
fn waiting_line(wait: Duration, elapsed: Duration) -> String {
    let left = wait.saturating_sub(elapsed).as_secs().div_ceil(60);
    format!("Waiting for sign-in ({left} min left).")
}

fn counts_line(pages: usize, kinds: usize) -> String {
    format!("Explored {pages} pages ({kinds} kinds)")
}

/// Waits for the sign-in (up to `config.wait`), then explores by following
/// links in `page`. Updates `shared` as it goes and returns why it stopped.
/// `settled` is called on each signed-in app page once it has settled (the
/// recorder reads the page's browser storage then; this module reads none).
pub async fn run(
    page: &Page,
    config: &Config,
    shared: &Mutex<State>,
    progress: &impl Fn(&str),
    settled: &impl AsyncFn(&Page),
) -> CrawlEnd {
    let mut frontier = Frontier::new(&config.origins, config.sign_in_paths.clone());
    let Some(start) = wait_for_sign_in(page, &frontier, config.wait, progress, shared).await else {
        progress("No signed-in page was seen in time, so nothing was explored.");
        let mut state = lock(shared);
        state.crawl.stopped_because = CrawlEnd::NoSignIn;
        state.ended = true;
        return CrawlEnd::NoSignIn;
    };
    progress("Signed in. Exploring the app; leave the window alone until it says it has finished.");
    lock(shared).started = true;
    settled(page).await;

    let max_pages = config.max_pages;
    let mut kinds: HashSet<String> = HashSet::new();
    let mut pages = 1;
    frontier.seed(&start);
    kinds.extend(Frontier::pattern_of(&start));
    for link in page_links(page).await.unwrap_or_default() {
        frontier.offer(&link);
    }
    let mut last_nav: Option<Instant> = None;
    let mut off_app = 0;

    let record = |frontier: &Frontier, pages: usize, kinds: usize| {
        let mut state = lock(shared);
        state.crawl.pages_visited = pages;
        state.crawl.kinds = kinds;
        state.crawl.skipped_unsafe = frontier.skipped_unsafe;
        state.crawl.skipped_full = frontier.skipped_full;
    };
    record(&frontier, pages, kinds.len());

    let end = loop {
        let next = match frontier.next_visit(pages, max_pages) {
            Ok(next) => next,
            Err(end) => break end,
        };
        if let Some(t) = last_nav {
            tokio::time::sleep(NAV_GAP.saturating_sub(t.elapsed())).await;
        }
        last_nav = Some(Instant::now());
        let went = tokio::time::timeout(NAV_TIMEOUT, page.goto(next)).await;
        if !matches!(went, Ok(Ok(_))) {
            continue;
        }
        tokio::time::sleep(SETTLE).await;
        let Some(url) = current_url(page).await else {
            continue;
        };
        if !frontier.is_app(&url) {
            off_app += 1;
            if off_app >= OFF_APP_LIMIT {
                break CrawlEnd::SessionEnded;
            }
            continue;
        }
        off_app = 0;
        // Only the final URL says the session ended: a signed-in page may
        // well hold a password field (a change-password form).
        if frontier.is_sign_in(&url) {
            break CrawlEnd::SessionEnded;
        }
        pages += 1;
        kinds.extend(Frontier::pattern_of(&url));
        settled(page).await;
        if let Some(links) = page_links(page).await {
            for link in links {
                frontier.offer(&link);
            }
        }
        record(&frontier, pages, kinds.len());
        if pages.is_multiple_of(10) {
            progress(&counts_line(pages, kinds.len()));
        }
    };

    record(&frontier, pages, kinds.len());
    {
        let mut state = lock(shared);
        state.crawl.stopped_because = end;
        state.ended = true;
    }
    if end == CrawlEnd::SessionEnded {
        progress("The session seemed to end, so exploring stopped. Writing what it found.");
    }
    progress(&format!("{}.", counts_line(pages, kinds.len())));
    end
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may panic; the crate denies it elsewhere
mod tests {
    use super::*;

    const BASE: &str = "https://app.example.com";

    fn frontier() -> Frontier {
        Frontier::new(&[BASE.to_owned()], vec!["/login".to_owned()])
    }

    fn drain(f: &mut Frontier) -> Vec<String> {
        std::iter::from_fn(|| f.next_visit(0, MAX_PAGES_CAP).ok()).collect()
    }

    #[test]
    fn ordinary_links_on_the_app_are_kept_in_order() {
        let mut f = frontier();
        f.offer(&format!("{BASE}/notes"));
        f.offer(&format!("{BASE}/notes/1"));
        f.offer(&format!("{BASE}/settings?tab=profile"));
        assert_eq!(
            drain(&mut f),
            vec![
                format!("{BASE}/notes"),
                format!("{BASE}/notes/1"),
                format!("{BASE}/settings?tab=profile"),
            ]
        );
        assert_eq!(f.skipped_unsafe, 0);
    }

    #[test]
    fn other_origins_and_other_schemes_are_dropped_without_a_count() {
        let mut f = frontier();
        for link in [
            "https://other.example.com/notes",
            "http://app.example.com/notes",
            "mailto:a@example.com",
            "javascript:void(0)",
            "tel:123",
            "ftp://app.example.com/x",
        ] {
            f.offer(link);
        }
        assert!(drain(&mut f).is_empty());
        assert_eq!(f.skipped_unsafe, 0);
        assert_eq!(f.skipped_full, 0);
    }

    #[test]
    fn every_unsafe_word_is_skipped_and_counted() {
        for word in UNSAFE_WORDS {
            let mut f = frontier();
            f.offer(&format!("{BASE}/x/{word}/1"));
            f.offer(&format!("{BASE}/x?action={}", word.to_ascii_uppercase()));
            assert!(drain(&mut f).is_empty(), "{word} was followed");
            assert_eq!(f.skipped_unsafe, 2, "{word}");
        }
    }

    #[test]
    fn the_word_list_holds_every_sign_out_and_change_word() {
        for word in [
            "logout",
            "log_out",
            "log-out",
            "signout",
            "sign_out",
            "sign-out",
            "logoff",
            "delete",
            "destroy",
            "remove",
            "unsubscribe",
            "cancel",
            "revoke",
            "deactivate",
            "disable",
            "reset",
            "archive",
            "leave",
            "unenroll",
            "download",
            "export",
            "confirm",
            "approve",
            "reject",
            "accept",
            "decline",
            "masquerade",
            "impersonate",
            "launch",
            "external_tool",
            "taking",
            "take_quiz",
            "attempt",
            "quiz_session",
            "start_quiz",
            "submit",
            "report",
            "flag",
            "duplicate",
            "login",
            "qr",
            "mfa",
            "otp",
            "token",
            "password",
        ] {
            assert!(UNSAFE_WORDS.contains(&word), "{word}");
        }
        assert_eq!(UNSAFE_WORDS.len(), 45, "the list and this test agree");
    }

    #[test]
    fn an_encoded_unsafe_word_is_still_caught() {
        let mut f = frontier();
        f.offer(&format!("{BASE}/notes/1/%64elete"));
        f.offer(&format!("{BASE}/notes/1/%4Cogout"));
        assert!(drain(&mut f).is_empty());
        assert_eq!(f.skipped_unsafe, 2);
    }

    #[test]
    fn file_like_links_are_skipped() {
        let mut f = frontier();
        for ext in [
            "pdf", "zip", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "csv", "mp3", "mp4", "mov",
            "png", "jpg", "jpeg", "gif", "svg", "ics", "PDF",
        ] {
            f.offer(&format!("{BASE}/files/{ext}/a.{ext}?v=1"));
        }
        assert!(drain(&mut f).is_empty());
        assert_eq!(f.skipped_unsafe, 19);
        // A dot that is not an extension from the list is fine.
        f.offer(&format!("{BASE}/notes/v1.2"));
        assert_eq!(drain(&mut f).len(), 1);
    }

    #[test]
    fn waiting_line_counts_minutes_only() {
        let wait = Duration::from_secs(600);
        assert_eq!(
            waiting_line(wait, Duration::from_secs(60)),
            "Waiting for sign-in (9 min left)."
        );
        assert_eq!(
            waiting_line(wait, Duration::from_secs(590)),
            "Waiting for sign-in (1 min left)."
        );
    }

    #[test]
    fn sign_in_paths_are_skipped() {
        let mut f = frontier();
        f.offer(&format!("{BASE}/login"));
        f.offer(&format!("{BASE}/Login/sso?next=1"));
        f.offer(&format!("{BASE}/x_auth/start"));
        f.offer(&format!("{BASE}/author/1"));
        assert_eq!(drain(&mut f), vec![format!("{BASE}/author/1")]);
        assert_eq!(f.skipped_unsafe, 3);
    }

    #[test]
    fn a_fragment_only_change_of_the_same_page_is_not_a_new_link() {
        let mut f = frontier();
        f.seed(&format!("{BASE}/notes"));
        f.offer(&format!("{BASE}/notes#top"));
        f.offer(&format!("{BASE}/notes#"));
        assert!(drain(&mut f).is_empty());
        assert_eq!((f.skipped_unsafe, f.skipped_full), (0, 0));
    }

    #[test]
    fn links_that_fail_the_strict_parse_are_counted_once() {
        let mut f = frontier();
        f.offer("https://user@app.example.com/notes");
        f.offer("https://user@app.example.com/notes");
        f.offer("https://app.example.com/a b");
        assert!(drain(&mut f).is_empty());
        assert_eq!(f.skipped_unsafe, 2);
    }

    #[test]
    fn at_most_three_links_per_pattern() {
        let mut f = frontier();
        f.seed(&format!("{BASE}/notes"));
        for id in 1..=6 {
            f.offer(&format!("{BASE}/notes/{id}"));
        }
        // Another pattern is unaffected, and its query is not part of it.
        f.offer(&format!("{BASE}/tags/1?page=1"));
        f.offer(&format!("{BASE}/tags/2?page=2"));
        let got = drain(&mut f);
        assert_eq!(got.len(), 3 + 2);
        assert_eq!(got.iter().filter(|u| u.contains("/notes/")).count(), 3);
        assert_eq!(f.skipped_full, 3);
    }

    #[test]
    fn the_start_page_counts_against_its_own_pattern() {
        let mut f = frontier();
        f.seed(&format!("{BASE}/notes/1"));
        for id in 2..=6 {
            f.offer(&format!("{BASE}/notes/{id}"));
        }
        assert_eq!(drain(&mut f).len(), 2);
        assert_eq!(f.skipped_full, 3);
    }

    #[test]
    fn a_url_is_never_queued_twice() {
        let mut f = frontier();
        f.seed(&format!("{BASE}/start"));
        for _ in 0..3 {
            f.offer(&format!("{BASE}/notes/1"));
            f.offer(&format!("{BASE}/notes/1#section"));
            f.offer(&format!("{BASE}/start"));
        }
        assert_eq!(drain(&mut f), vec![format!("{BASE}/notes/1")]);
        // Offered again after it was taken off the queue: still not new.
        f.offer(&format!("{BASE}/notes/1"));
        assert!(drain(&mut f).is_empty());
        // The same unsafe link is counted once however often it is shown.
        for _ in 0..4 {
            f.offer(&format!("{BASE}/logout"));
        }
        assert_eq!(f.skipped_unsafe, 1);
    }

    #[test]
    fn the_page_cap_stops_the_crawl_and_an_empty_queue_ends_it() {
        let mut f = frontier();
        for name in ["a", "b", "c", "d", "e"] {
            f.offer(&format!("{BASE}/{name}"));
        }
        // The start page counts as one visit: with a cap of 3, two more.
        assert!(f.next_visit(1, 3).is_ok());
        assert!(f.next_visit(2, 3).is_ok());
        assert_eq!(f.next_visit(3, 3), Err(CrawlEnd::MaxPages));
        // The cap is itself capped at 500 and at least 1.
        assert!(f.next_visit(499, 10_000).is_ok());
        assert_eq!(f.next_visit(500, 10_000), Err(CrawlEnd::MaxPages));
        assert_eq!(f.next_visit(1, 0), Err(CrawlEnd::MaxPages));
        // Two links were left; then nothing.
        assert!(f.next_visit(0, 3).is_ok());
        assert!(f.next_visit(0, 3).is_ok());
        assert_eq!(f.next_visit(0, 3), Err(CrawlEnd::QueueEmpty));
    }

    #[test]
    fn order_is_breadth_first() {
        let mut f = frontier();
        f.offer(&format!("{BASE}/a"));
        f.offer(&format!("{BASE}/b"));
        assert_eq!(
            f.next_visit(0, 10).ok().as_deref(),
            Some(format!("{BASE}/a").as_str())
        );
        // Links found on /a come after /b.
        f.offer(&format!("{BASE}/c"));
        assert_eq!(
            f.next_visit(0, 10).ok().as_deref(),
            Some(format!("{BASE}/b").as_str())
        );
        assert_eq!(
            f.next_visit(0, 10).ok().as_deref(),
            Some(format!("{BASE}/c").as_str())
        );
    }

    #[test]
    fn the_sign_in_rule() {
        assert!(signed_in(true, false, 0));
        assert!(!signed_in(false, false, 0), "off the app");
        assert!(!signed_in(true, true, 0), "on a sign-in path");
        assert!(!signed_in(true, false, 1), "a password field");
        assert!(!signed_in(true, true, 2));
    }

    #[test]
    fn the_scripts_read_only_what_they_return() {
        for banned in [
            "cookie",
            "localStorage",
            "sessionStorage",
            "innerText",
            "textContent",
            "innerHTML",
            "getAttribute",
            "value",
            "click",
            "submit",
            "fetch",
        ] {
            assert!(!LINK_SCRIPT.contains(banned), "link script: {banned}");
            assert!(
                !PASSWORD_SCRIPT.contains(banned),
                "password script: {banned}"
            );
        }
        assert!(LINK_SCRIPT.contains("a.href"));
        for name in [
            "data-page-url",
            "data-href",
            "data-url",
            "data-link",
            "data-target-url",
            "data-src-url",
            "dataset",
            "document.baseURI",
        ] {
            assert!(LINK_SCRIPT.contains(name), "link script lacks {name}");
        }
        assert!(LINK_SCRIPT.contains("download"));
        assert!(LINK_SCRIPT.contains("JSON.stringify"));
        assert!(PASSWORD_SCRIPT.contains("input[type=password]"));
        assert!(PASSWORD_SCRIPT.ends_with(".length"));
    }

    #[test]
    fn a_crawl_that_never_started_says_so_and_a_stopped_one_says_why() {
        let mut s = State::new();
        assert_eq!(
            s.final_crawl(Stop::Closed).stopped_because,
            CrawlEnd::NoSignIn
        );
        s.started = true;
        assert_eq!(
            s.final_crawl(Stop::TimedOut).stopped_because,
            CrawlEnd::TimeUp
        );
        assert_eq!(
            s.final_crawl(Stop::Closed).stopped_because,
            CrawlEnd::WindowClosed
        );
        assert_eq!(
            s.final_crawl(Stop::Interrupted).stopped_because,
            CrawlEnd::Interrupted
        );
        s.ended = true;
        s.crawl.stopped_because = CrawlEnd::MaxPages;
        assert_eq!(
            s.final_crawl(Stop::TimedOut).stopped_because,
            CrawlEnd::MaxPages
        );
    }

    #[test]
    fn the_crawl_serializes_with_snake_case_reasons() {
        let mut s = State::new();
        s.crawl.stopped_because = CrawlEnd::QueueEmpty;
        let json = serde_json::to_value(&s.crawl).unwrap();
        assert_eq!(json["stopped_because"], "queue_empty");
        for key in ["pages_visited", "kinds", "skipped_unsafe", "skipped_full"] {
            assert!(json.get(key).is_some(), "{key}");
        }
    }

    #[test]
    fn what_the_window_last_showed_is_told_without_an_address() {
        let on_app = last_seen("https://app.example.com/x/12345", true, false, Some(true));
        assert_eq!(on_app.where_, "app page");
        assert_eq!(on_app.password_field, Some(true));
        let sign_in = last_seen("https://app.example.com/login", true, true, None);
        assert_eq!(sign_in.where_, "sign-in path on the app");
        let other = last_seen(
            "https://login.o123.example.com/authorize?code=zq-secret-1",
            false,
            false,
            None,
        );
        assert_eq!(other.where_, "other origin https://login.{n}.example.com");
        assert_eq!(
            last_seen("about:blank", false, false, None).where_,
            "unknown"
        );
        let words = other.words();
        assert!(words.contains("login.{n}.example.com") && !words.contains("zq-secret"));
        let json = serde_json::to_value(&on_app).unwrap();
        assert_eq!(json["where"], "app page");
        assert_eq!(json["password_field"], true);
        assert!(on_app.words().contains("a password field was showing"));
    }
}
