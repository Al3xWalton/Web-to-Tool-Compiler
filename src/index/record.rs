//! The indexer's Chrome half: watches the pages of a real Chrome and feeds an
//! [`IndexBuilder`].
//!
//! A [`Recorder`] listens to every page target, new tabs and pop-ups too. A
//! CDP session keeps its events across navigations, so full page loads are
//! seen as well as the requests a page makes while it loads: its `fetch` and
//! `XHR` calls. For each request it reads the method, URL, resource type,
//! status and MIME type, and the names of its request headers, minus
//! browser-standard ones (see [`header_names`]). For a `fetch`/`XHR` it also
//! hashes the values of those headers at once ([`header_values`]), and the
//! query values of a `fetch`/`XHR` or page load ([`sources::query_hashes`]);
//! no value is kept. For a JSON body (or a body of another type that starts with
//! `{` or `[` and parses), on any origin for `fetch`/`XHR` and on an app
//! origin for the rest, it asks Chrome for the body once the request has
//! finished, parses it, hands it to the builder (which reduces it to a layout
//! and hashes its strings at once) and drops it.
//!
//! Values are read in memory only, to hash them (see [`super::sources`]):
//! header values in [`header_values`], cookie values in
//! [`Recorder::sample`], storage values in [`Recorder::sample_page`] (which
//! runs [`STORAGE_SCRIPT`]). It never stores, logs or `Debug`-prints one. It
//! never reads request bodies (Chrome sends them regardless; see
//! [`network_enable`]) or page text. A server-rendered page's HTML body is
//! read only to reduce it to a layout (see [`super::html`]) and is dropped at
//! once. The other script it runs in a page reads DOM structure only (see
//! [`LANDMARK_SCRIPT`]).
//!
//! A closed window shows up as the browser having no pages left (or the
//! browser connection gone); see [`Recorder::record`].

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use chromiumoxide::Page;
use chromiumoxide::browser::Browser;
use chromiumoxide::cdp::browser_protocol::network::{
    EnableParams, EventDataReceived, EventLoadingFailed, EventLoadingFinished,
    EventRequestWillBeSent, EventResponseReceived, GetCookiesParams, GetResponseBodyParams,
    ResourceType,
};
use chromiumoxide::cdp::browser_protocol::page::EventLoadEventFired;
use futures::future::{Either, select};
use futures::{Stream, StreamExt};

use super::sources::{self, HeaderHash, QueryHash};
use super::{Index, IndexBuilder, pattern};
use crate::error::{Error, Result};

/// A JSON body of this many bytes or more is not read.
const MAX_BODY: usize = 5 * 1024 * 1024;
/// How long one `Network.getResponseBody` may take.
const BODY_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the browser's pages are listed.
const POLL: Duration = Duration::from_millis(250);
/// After a load event, how long a page gets to draw its landmarks.
const SETTLE: Duration = Duration::from_millis(500);
/// Page lists in a row with no page in them that mean the window is closed.
const GONE_AFTER: u32 = 3;
/// How long in-flight requests get to finish after a stop.
const DRAIN: Duration = Duration::from_millis(400);
/// Requests waiting for their end, per page, before the oldest are forgotten.
const MAX_PENDING: usize = 5000;
/// How many of the oldest waiting requests are forgotten at once when the
/// limit is reached.
const EVICT: usize = 500;

/// Request headers every browser sends; they say nothing about the app, so
/// their names are not recorded. Any name starting `sec-` is dropped too (see
/// [`header_names`]). `accept`, `content-type`, `authorization` and custom
/// names are kept.
pub const STANDARD_HEADERS: [&str; 14] = [
    "user-agent",
    "accept-encoding",
    "accept-language",
    "referer",
    "origin",
    "host",
    "connection",
    "content-length",
    "cookie",
    "dnt",
    "priority",
    "cache-control",
    "pragma",
    "upgrade-insecure-requests",
];

/// The script that finds landmarks. It reads DOM structure only: which
/// landmark tags and roles exist, and the `id` of each landmark element. It
/// never reads text, `aria-label`, `document.cookie` or web storage. Its
/// output is checked again by [`landmark_selectors`].
pub const LANDMARK_SCRIPT: &str = r#"(function () {
  var tags = ['header', 'nav', 'main', 'aside', 'footer'];
  var roles = ['banner', 'navigation', 'main', 'contentinfo'];
  var out = [];
  function add(s) { if (out.indexOf(s) < 0) { out.push(s); } }
  var query = tags.concat(roles.map(function (r) { return '[role="' + r + '"]'; })).join(',');
  tags.forEach(function (t) { if (document.querySelector(t)) { add(t); } });
  roles.forEach(function (r) {
    if (document.querySelector('[role="' + r + '"]')) { add('[role="' + r + '"]'); }
  });
  document.querySelectorAll(query).forEach(function (el) {
    if (el.id) { add('#' + el.id); }
  });
  return JSON.stringify(out);
})()"#;

/// The script that reads browser storage: `[area, key, value]` for each entry
/// of `localStorage` and `sessionStorage` of the page's own origin, as a JSON
/// string. The values are the one thing in this module that is read from a
/// page; Rust hashes them at once (see [`super::sources`]) and drops them. It
/// reads no cookie and no DOM.
pub const STORAGE_SCRIPT: &str = r#"(function () {
  var out = [];
  ['localStorage', 'sessionStorage'].forEach(function (area) {
    try {
      var store = window[area];
      for (var i = 0; i < store.length && out.length < 500; i++) {
        var key = store.key(i);
        var value = store.getItem(key);
        if (key !== null && value !== null && value.length <= 200000) {
          out.push([area, key, value]);
        }
      }
    } catch (e) {}
  });
  return JSON.stringify(out);
})()"#;

const LANDMARK_TAGS: [&str; 5] = ["header", "nav", "main", "aside", "footer"];
const LANDMARK_ROLES: [&str; 4] = ["banner", "navigation", "main", "contentinfo"];

/// Why recording stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// Every page is gone or the browser disconnected: the window was closed.
    Closed,
    /// The time limit passed.
    TimedOut,
    /// Ctrl-C.
    Interrupted,
    /// The exploration finished and the run was not asked to keep the window
    /// open.
    Crawled,
}

/// What the recorder counted that the index does not hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// JSON bodies read and reduced to a layout.
    pub bodies_read: u64,
    /// JSON bodies that could not be fetched, were too large or did not parse.
    pub bodies_failed: u64,
}

/// Records what a Chrome loads into an [`IndexBuilder`].
pub struct Recorder {
    shared: Arc<Shared>,
    attached: Mutex<HashSet<String>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

struct Shared {
    builder: Mutex<IndexBuilder>,
    app_origins: HashSet<String>,
    sign_in_paths: Vec<String>,
    /// The run's hasher, the builder's own (see [`super::sources`]).
    hasher: RandomState,
    read: AtomicU64,
    failed: AtomicU64,
}

impl Shared {
    fn builder(&self) -> MutexGuard<'_, IndexBuilder> {
        // A panic while the lock was held cannot leave the builder half
        // updated in a way that matters here, so a poisoned lock is used.
        self.builder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn is_app(&self, url: &str) -> bool {
        pattern::parse(url).is_some_and(|p| self.app_origins.contains(&p.origin))
    }
}

/// A request waiting for its response and its end.
struct Pending {
    method: String,
    url: String,
    resource_type: String,
    status: Option<u16>,
    mime: Option<String>,
    /// Request header names only; see [`header_names`].
    header_names: Vec<String>,
    /// The hashed values of a `fetch`/`XHR`'s headers; see [`header_values`].
    header_hashes: Vec<HeaderHash>,
    /// The hashed query values of a `fetch`/`XHR` or page load; see
    /// [`sources::query_hashes`].
    query_hashes: Vec<QueryHash>,
    /// The encoded length from a `loadingFinished` that arrived before the
    /// response did.
    finished_early: Option<f64>,
    /// The decoded bytes seen so far in `dataReceived` events.
    received: u64,
    /// Order of arrival, to forget the oldest first.
    seq: u64,
}

/// One event of one page.
enum Event {
    Will(Arc<EventRequestWillBeSent>),
    Response(Arc<EventResponseReceived>),
    Data(Arc<EventDataReceived>),
    Finished(Arc<EventLoadingFinished>),
    Failed(Arc<EventLoadingFailed>),
    Loaded,
}

impl Recorder {
    /// A recorder for an app. `app_origins` are URLs or origins of the app;
    /// `sign_in_paths` are path prefixes of its sign-in pages.
    pub fn new(app_origins: Vec<String>, sign_in_paths: Vec<String>) -> Self {
        let origins = app_origins
            .iter()
            .filter_map(|o| pattern::parse(o))
            .map(|p| p.origin)
            .collect();
        let builder = IndexBuilder::new(app_origins, sign_in_paths.clone());
        Self {
            shared: Arc::new(Shared {
                hasher: builder.hasher(),
                builder: Mutex::new(builder),
                app_origins: origins,
                sign_in_paths,
                read: AtomicU64::new(0),
                failed: AtomicU64::new(0),
            }),
            attached: Mutex::new(HashSet::new()),
            tasks: Mutex::new(Vec::new()),
        }
    }

    /// The app's origins, as given to [`Recorder::new`].
    pub fn origins(&self) -> Vec<String> {
        self.shared.app_origins.iter().cloned().collect()
    }

    /// Opens `url` in the browser's first tab (or a new one) with the
    /// recorder already listening, so the first request is not missed.
    ///
    /// # Errors
    /// [`Error::Index`] if no tab can be opened or listened to.
    pub async fn open(&self, browser: &Browser, url: &str) -> Result<Page> {
        let mut page = None;
        for _ in 0..8 {
            if let Ok(pages) = browser.pages().await
                && let Some(first) = pages.into_iter().next()
            {
                page = Some(first);
                break;
            }
            tokio::time::sleep(POLL).await;
        }
        let page = match page {
            Some(page) => page,
            None => browser
                .new_page("about:blank")
                .await
                .map_err(|e| chrome_error(&format!("could not open a tab ({e})")))?,
        };
        self.attach(&page).await?;
        page.goto(url)
            .await
            .map_err(|e| chrome_error(&format!("could not open the start page ({e})")))?;
        Ok(page)
    }

    /// Starts listening to one page. A page already attached is skipped.
    ///
    /// # Errors
    /// [`Error::Index`] if Chrome refuses `Network.enable` or a listener.
    pub async fn attach(&self, page: &Page) -> Result<()> {
        let id = page.target_id().inner().clone();
        if !lock(&self.attached).insert(id) {
            return Ok(());
        }
        let fail = |what: &str, e: chromiumoxide::error::CdpError| {
            chrome_error(&format!("could not listen to a tab: {what} ({e})"))
        };
        page.execute(network_enable())
            .await
            .map_err(|e| fail("Network.enable", e))?;
        let will = page
            .event_listener::<EventRequestWillBeSent>()
            .await
            .map_err(|e| fail("requestWillBeSent", e))?
            .map(Event::Will);
        let response = page
            .event_listener::<EventResponseReceived>()
            .await
            .map_err(|e| fail("responseReceived", e))?
            .map(Event::Response);
        let data = page
            .event_listener::<EventDataReceived>()
            .await
            .map_err(|e| fail("dataReceived", e))?
            .map(Event::Data);
        let finished = page
            .event_listener::<EventLoadingFinished>()
            .await
            .map_err(|e| fail("loadingFinished", e))?
            .map(Event::Finished);
        let failed = page
            .event_listener::<EventLoadingFailed>()
            .await
            .map_err(|e| fail("loadingFailed", e))?
            .map(Event::Failed);
        let loaded = page
            .event_listener::<EventLoadEventFired>()
            .await
            .map_err(|e| fail("loadEventFired", e))?
            .map(|_| Event::Loaded);
        let events = futures::stream::select_all(vec![
            will.boxed(),
            response.boxed(),
            data.boxed(),
            finished.boxed(),
            failed.boxed(),
            loaded.boxed(),
        ]);
        let task = tokio::spawn(watch(Arc::clone(&self.shared), page.clone(), events));
        lock(&self.tasks).push(task);
        Ok(())
    }

    /// Attaches to every page of `browser`, including ones that open later,
    /// until `stop` finishes or the window is closed.
    ///
    /// A closed window is seen as the browser listing no pages for three
    /// checks in a row (a closed tab list is empty even when the Chrome
    /// process stays up, as on macOS), or as the browser connection being
    /// gone, which makes the page list fail.
    pub async fn record(&self, browser: &Browser, stop: impl Future<Output = Stop>) -> Stop {
        let mut stop = Box::pin(stop);
        let mut empty = 0;
        let reason = loop {
            match select(Box::pin(tokio::time::sleep(POLL)), &mut stop).await {
                Either::Right((reason, _)) => break reason,
                Either::Left(_) => {}
            }
            let Ok(pages) = browser.pages().await else {
                break Stop::Closed;
            };
            if pages.is_empty() {
                empty += 1;
                if empty >= GONE_AFTER {
                    break Stop::Closed;
                }
                continue;
            }
            empty = 0;
            for page in &pages {
                // A page that cannot be listened to is skipped; the rest of
                // the browsing is still recorded.
                let _ = self.attach(page).await;
            }
        };
        if reason != Stop::Closed {
            tokio::time::sleep(DRAIN).await;
        }
        reason
    }

    /// Reads the browser storage of one page (if it is on an app origin) and
    /// the app's cookies, for [`super::sources`]. Called after a page has
    /// settled. Values are hashed and dropped; see [`STORAGE_SCRIPT`].
    pub async fn sample_page(&self, page: &Page) {
        sample_page(&self.shared, page).await;
    }

    /// [`Recorder::sample_page`] for every page of `browser`, once at the end.
    /// A browser that is already gone gives nothing.
    pub async fn sample(&self, browser: &Browser) {
        let Ok(pages) = browser.pages().await else {
            return;
        };
        for page in &pages {
            sample_page(&self.shared, page).await;
        }
    }

    /// Stops listening and returns the index and what was counted.
    pub fn finish(&self) -> (Index, Counts) {
        for task in lock(&self.tasks).drain(..) {
            task.abort();
        }
        let mut guard = self.shared.builder();
        let builder = std::mem::replace(
            &mut *guard,
            IndexBuilder::new(Vec::new(), self.shared.sign_in_paths.clone()),
        );
        let counts = Counts {
            bodies_read: self.shared.read.load(Ordering::Relaxed),
            bodies_failed: self.shared.failed.load(Ordering::Relaxed),
        };
        (builder.finish(), counts)
    }
}

/// `Network.enable` with `maxPostDataSize: 0`, which asks Chrome to leave the
/// request body out of `requestWillBeSent`. Measured against Chrome: this only
/// covers the legacy `postData` string, which chromiumoxide's `Request` does
/// not even have. Chrome still sends `postDataEntries` whatever the limit, so
/// the real protection is that the recorder never reads them: an event is
/// reduced to its method and URL and dropped.
#[doc(hidden)]
pub fn network_enable() -> EnableParams {
    EnableParams::builder().max_post_data_size(0).build()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn chrome_error(reason: &str) -> Error {
    Error::Index {
        reason: format!("Chrome could not be recorded: {reason}"),
        next: "Check that Google Chrome is installed and run w2t-index again.".to_owned(),
    }
}

/// One page's events, until the page goes away.
async fn watch(shared: Arc<Shared>, page: Page, mut events: impl Stream<Item = Event> + Unpin) {
    let mut pending: HashMap<String, Pending> = HashMap::new();
    let mut seq: u64 = 0;
    while let Some(event) = events.next().await {
        match event {
            Event::Will(ev) => on_will(&shared, &mut pending, &mut seq, &ev),
            Event::Response(ev) => {
                // The events come on separate streams, so a request can
                // finish "before" its response is seen: it waits for it.
                let id = ev.request_id.inner().clone();
                on_response(&shared, &mut pending, &ev);
                let early = pending.get(&id).and_then(|p| p.finished_early);
                if let Some(len) = early {
                    on_finished(&shared, &page, &mut pending, &id, len).await;
                }
            }
            Event::Data(ev) => {
                if let Some(p) = pending.get_mut(ev.request_id.inner()) {
                    p.received = p
                        .received
                        .saturating_add(u64::try_from(ev.data_length).unwrap_or(0));
                }
            }
            Event::Finished(ev) => {
                let id = ev.request_id.inner();
                match pending.get_mut(id) {
                    Some(p) if p.status.is_none() => {
                        p.finished_early = Some(ev.encoded_data_length)
                    }
                    _ => {
                        on_finished(&shared, &page, &mut pending, id, ev.encoded_data_length).await
                    }
                }
            }
            Event::Failed(ev) => {
                // A request that got a response but not its end still counts.
                if let Some(p) = pending.remove(ev.request_id.inner()) {
                    emit(&shared, p, None);
                }
            }
            Event::Loaded => {
                let (shared, page) = (Arc::clone(&shared), page.clone());
                tokio::spawn(async move {
                    landmarks(&shared, &page).await;
                    sample_page(&shared, &page).await;
                });
            }
        }
    }
}

fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

fn on_will(
    shared: &Shared,
    pending: &mut HashMap<String, Pending>,
    seq: &mut u64,
    ev: &EventRequestWillBeSent,
) {
    let id = ev.request_id.inner().clone();
    // A redirect reuses the request id: the hop that was redirected ends here.
    if let Some(redirect) = &ev.redirect_response {
        let method = pending
            .remove(&id)
            .map_or_else(|| ev.request.method.clone(), |p| p.method);
        if is_web(&redirect.url) {
            let resource_type = ev
                .r#type
                .as_ref()
                .map_or("Other", |t| t.as_ref())
                .to_owned();
            emit(
                shared,
                Pending {
                    method,
                    url: redirect.url.clone(),
                    resource_type,
                    status: u16::try_from(redirect.status).ok(),
                    mime: Some(redirect.mime_type.clone()),
                    header_names: Vec::new(),
                    header_hashes: Vec::new(),
                    query_hashes: Vec::new(),
                    finished_early: None,
                    received: 0,
                    seq: 0,
                },
                None,
            );
        }
    }
    if !is_web(&ev.request.url) {
        return;
    }
    if pending.len() >= MAX_PENDING {
        evict_oldest(shared, pending);
    }
    *seq += 1;
    pending.insert(
        id,
        Pending {
            method: ev.request.method.clone(),
            url: ev.request.url.clone(),
            resource_type: ev
                .r#type
                .as_ref()
                .map_or("Other", |t| t.as_ref())
                .to_owned(),
            status: None,
            mime: None,
            header_names: header_names(ev.request.headers.inner()),
            header_hashes: if matches!(ev.r#type, Some(ResourceType::Fetch | ResourceType::Xhr)) {
                header_values(&shared.hasher, ev.request.headers.inner())
            } else {
                Vec::new()
            },
            query_hashes: if matches!(
                ev.r#type,
                Some(ResourceType::Fetch | ResourceType::Xhr | ResourceType::Document)
            ) {
                sources::query_hashes(&shared.hasher, &ev.request.url)
            } else {
                Vec::new()
            },
            finished_early: None,
            received: 0,
            seq: *seq,
        },
    );
}

/// Forgets the oldest [`EVICT`] waiting requests and counts them in the index.
fn evict_oldest(shared: &Shared, pending: &mut HashMap<String, Pending>) {
    let mut order: Vec<u64> = pending.values().map(|p| p.seq).collect();
    order.sort_unstable();
    let Some(&cut) = order.get(EVICT.min(order.len()).saturating_sub(1)) else {
        return;
    };
    let before = pending.len();
    pending.retain(|_, p| p.seq > cut);
    shared
        .builder()
        .lost_in_flight(u64::try_from(before - pending.len()).unwrap_or(0));
}

fn on_response(
    shared: &Shared,
    pending: &mut HashMap<String, Pending>,
    ev: &EventResponseReceived,
) {
    let Some(p) = pending.get_mut(ev.request_id.inner()) else {
        return;
    };
    let status = u16::try_from(ev.response.status).ok();
    p.status = status;
    p.mime = Some(ev.response.mime_type.clone());
    p.resource_type = ev.r#type.as_ref().to_owned();
    // A page load. A redirect is not a page; the page it leads to is.
    if let (ResourceType::Document, Some(status)) = (&ev.r#type, status)
        && !(300..400).contains(&status)
        && is_web(&p.url)
    {
        shared.builder().document(&ev.response.url, status);
    }
}

async fn on_finished(
    shared: &Shared,
    page: &Page,
    pending: &mut HashMap<String, Pending>,
    id: &str,
    encoded_len: f64,
) {
    let Some(p) = pending.remove(id) else {
        return;
    };
    let app = shared.is_app(&p.url);
    let ok = p
        .status
        .is_some_and(|s| (200..300).contains(&s) && s != 204);
    let html_page = app
        && ok
        && p.resource_type == "Document"
        && p.mime.as_deref().is_some_and(is_html_mime)
        && encoded_len < MAX_BODY as f64
        && p.received < MAX_BODY as u64;
    if html_page {
        // The request is recorded first, as for any other; the body, if it
        // can be had, is reduced to a layout and dropped. A body that cannot
        // be had is not counted as a failure: the page is in `pages` anyway.
        let body = fetch_body(page, id).await;
        let method = p.method.clone();
        let url = p.url.clone();
        emit(shared, p, None);
        if let Some(bytes) = body {
            let parse_url = url.clone();
            let shape = tokio::task::spawn_blocking(move || {
                super::html::PageShape::of(&String::from_utf8_lossy(&bytes), &parse_url)
            })
            .await;
            if let Ok(shape) = shape {
                shared.builder().page_shape(&method, &url, shape);
            }
        }
        return;
    }
    // A JSON body is read on an app origin, and on any origin for a `fetch`
    // or `XHR`. A `fetch`/`XHR` that does not say it is JSON is read too (not
    // for images, media or fonts), and kept only if it looks like JSON.
    let says_json = p.mime.as_deref().is_some_and(is_json_mime);
    let fetched = matches!(p.resource_type.as_str(), "Fetch" | "XHR");
    let sniff = fetched && !says_json && p.mime.as_deref().is_none_or(may_hold_json);
    if !ok || !((app && says_json) || (fetched && says_json) || sniff) {
        emit(shared, p, None);
        return;
    }
    // Too large: skipped before Chrome is asked for the body.
    if encoded_len >= MAX_BODY as f64 || p.received >= MAX_BODY as u64 {
        if says_json {
            shared.failed.fetch_add(1, Ordering::Relaxed);
        }
        emit(shared, p, None);
        return;
    }
    let value = fetch_body(page, id)
        .await
        .filter(|bytes| says_json || looks_like_json(bytes))
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    match value {
        Some(value) => {
            shared.read.fetch_add(1, Ordering::Relaxed);
            emit(shared, p, Some(&value));
        }
        None => {
            // A sniffed body that was not JSON is not a failure.
            if says_json {
                shared.failed.fetch_add(1, Ordering::Relaxed);
            }
            emit(shared, p, None);
        }
    }
}

/// Gives a finished request to the builder.
fn emit(shared: &Shared, p: Pending, json: Option<&serde_json::Value>) {
    let Some(status) = p.status else {
        return;
    };
    let mut builder = shared.builder();
    builder.request_with_query(
        &p.method,
        &p.url,
        &p.resource_type,
        status,
        p.mime.as_deref().filter(|m| !m.is_empty()),
        json,
        !p.query_hashes.is_empty(),
    );
    builder.request_headers(&p.method, &p.url, &p.header_names);
    builder.explain_headers(&p.method, &p.url, &p.header_hashes);
    builder.explain_query(&p.method, &p.url, &p.query_hashes);
}

/// The names of a request's headers worth recording, from the `Headers`
/// object of `requestWillBeSent`: lower-cased, matching
/// `^[a-z0-9][a-z0-9-]{0,39}$`, without [`STANDARD_HEADERS`] or `sec-*`,
/// sorted and deduplicated. Only the object's keys are iterated: a value is
/// never bound, read, logged or printed.
pub fn header_names(headers: &serde_json::Value) -> Vec<String> {
    let Some(object) = headers.as_object() else {
        return Vec::new();
    };
    let mut names: Vec<String> = object.keys().filter_map(|k| kept_header_name(k)).collect();
    names.sort();
    names.dedup();
    names
}

/// The lower-cased name if it is one [`header_names`] records.
fn kept_header_name(key: &str) -> Option<String> {
    let name = key.to_ascii_lowercase();
    (super::header_name_ok(&name)
        && !name.starts_with("sec-")
        && !STANDARD_HEADERS.contains(&name.as_str()))
    .then_some(name)
}

/// The values of the headers [`header_names`] records, hashed at once (see
/// [`super::sources::header_hashes`]): a value is read here, in memory, and
/// dropped; only the name, the hash and the scheme word (`Bearer`) come out.
pub fn header_values(hasher: &RandomState, headers: &serde_json::Value) -> Vec<HeaderHash> {
    sources::header_hashes(hasher, headers, kept_header_name)
}

/// `application/json` or `.../x+json`.
fn is_json_mime(mime: &str) -> bool {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    mime == "application/json" || mime.ends_with("+json")
}

/// Whether a body of this MIME type may hold JSON: not an image, video, audio
/// or font.
fn may_hold_json(mime: &str) -> bool {
    let mime = mime.trim().to_ascii_lowercase();
    !["image/", "video/", "audio/", "font/"]
        .iter()
        .any(|p| mime.starts_with(p))
}

/// Whether the first byte that is not white space is `{` or `[`.
fn looks_like_json(body: &[u8]) -> bool {
    body.iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| matches!(b, b'{' | b'['))
}

/// `text/html`, with or without parameters.
fn is_html_mime(mime: &str) -> bool {
    mime.split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .eq_ignore_ascii_case("text/html")
}

/// The body of a finished request, or `None` if Chrome could not give it or
/// it is [`MAX_BODY`] bytes or more. The body is not logged.
async fn fetch_body(page: &Page, id: &str) -> Option<Vec<u8>> {
    let params = GetResponseBodyParams::new(id.to_owned());
    let reply = tokio::time::timeout(BODY_TIMEOUT, page.execute(params))
        .await
        .ok()?
        .ok()?
        .result;
    let bytes = if reply.base64_encoded {
        base64::engine::general_purpose::STANDARD
            .decode(reply.body.as_bytes())
            .ok()?
    } else {
        reply.body.into_bytes()
    };
    (bytes.len() < MAX_BODY).then_some(bytes)
}

/// Runs [`LANDMARK_SCRIPT`] on a page that has finished loading, if it is on
/// an app origin, and gives the selectors to the builder.
async fn landmarks(shared: &Shared, page: &Page) {
    tokio::time::sleep(SETTLE).await;
    let Ok(Some(url)) = page.url().await else {
        return;
    };
    if !shared.is_app(&url) {
        return;
    }
    let Ok(result) = page.evaluate(LANDMARK_SCRIPT).await else {
        return;
    };
    let Ok(raw) = result.into_value::<String>() else {
        return;
    };
    // The page may have navigated while the script ran: what it saw then
    // belongs to another page, or to another origin. Drop it.
    match page.url().await {
        Ok(Some(after)) if after == url && shared.is_app(&after) => {}
        _ => return,
    }
    let selectors = landmark_selectors(&raw);
    shared.builder().landmarks(&url, selectors);
}

/// Runs [`STORAGE_SCRIPT`] on a page that is on an app origin and reads the
/// app's cookies, for [`super::sources`]. Every value is hashed by the builder
/// and dropped with the vectors holding it at the end of this function.
async fn sample_page(shared: &Shared, page: &Page) {
    let Ok(Some(url)) = page.url().await else {
        return;
    };
    if !shared.is_app(&url) {
        return;
    }
    if let Ok(result) = page.evaluate(STORAGE_SCRIPT).await
        && let Ok(raw) = result.into_value::<String>()
    {
        // The page may have navigated while the script ran: what it saw then
        // belongs to another page, or to another origin. Drop it.
        let same = matches!(page.url().await, Ok(Some(after)) if after == url);
        if same && let Ok(entries) = serde_json::from_str::<Vec<(String, String, String)>>(&raw) {
            shared.builder().storage(
                entries
                    .iter()
                    .map(|(area, key, value)| (area.as_str(), key.as_str(), value.as_str())),
            );
        }
    }
    let origins: Vec<String> = shared.app_origins.iter().cloned().collect();
    if let Ok(reply) = page
        .execute(GetCookiesParams::builder().urls(origins).build())
        .await
    {
        shared.builder().cookies(
            reply
                .result
                .cookies
                .iter()
                .map(|c| (c.name.as_str(), c.value.as_str())),
        );
    }
}

/// Checks the script's output: a JSON array of strings, keeping only the
/// forms the script is meant to give (a landmark tag, a landmark role
/// attribute, or `#id` with a plain id). Anything else is dropped, so the
/// output can never carry text from the page.
pub fn landmark_selectors(raw: &str) -> Vec<String> {
    let Ok(items) = serde_json::from_str::<Vec<String>>(raw) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for s in items {
        if landmark_ok(&s) && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Whether `s` is one of the forms the landmark script can produce: a landmark
/// tag, a landmark `[role="…"]`, or `#id` where the id matches
/// `^[A-Za-z][A-Za-z0-9_-]*$`, is at most 32 characters and has at most 2
/// digits.
pub(super) fn landmark_ok(s: &str) -> bool {
    if LANDMARK_TAGS.contains(&s) {
        return true;
    }
    if let Some(role) = s
        .strip_prefix("[role=\"")
        .and_then(|r| r.strip_suffix("\"]"))
    {
        return LANDMARK_ROLES.contains(&role);
    }
    s.strip_prefix('#').is_some_and(|id| {
        let b = id.as_bytes();
        (1..=32).contains(&b.len())
            && b[0].is_ascii_alphabetic()
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            && b.iter().filter(|c| c.is_ascii_digit()).count() <= 2
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may panic; the crate denies it elsewhere
mod tests {
    use super::*;
    use std::hash::BuildHasher;

    #[test]
    fn the_script_reads_structure_only() {
        for banned in [
            "cookie",
            "localStorage",
            "sessionStorage",
            "innerText",
            "textContent",
            "aria-label",
            "getAttribute",
            "value",
        ] {
            assert!(
                !LANDMARK_SCRIPT.contains(banned),
                "the landmark script mentions {banned}"
            );
        }
        assert!(LANDMARK_SCRIPT.contains("JSON.stringify"));
    }

    #[test]
    fn landmark_output_keeps_only_plain_forms() {
        let raw = r##"["header","nav","main","#notes","[role=\"banner\"]","[role=\"button\"]","#user-42","#user-4829","#Jane Smith","#1abc","div","[aria-label=\"Jane\"]","#",
"#aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]"##;
        assert_eq!(
            landmark_selectors(raw),
            vec![
                "header",
                "nav",
                "main",
                "#notes",
                "[role=\"banner\"]",
                "#user-42"
            ]
        );
    }

    #[test]
    fn landmark_output_that_is_not_a_string_array_is_empty() {
        assert!(landmark_selectors("not json").is_empty());
        assert!(landmark_selectors("{\"a\":1}").is_empty());
        assert!(landmark_selectors("[1,2]").is_empty());
        assert_eq!(landmark_selectors("[\"main\",\"main\"]"), vec!["main"]);
    }

    #[test]
    fn the_storage_script_reads_storage_only() {
        for banned in [
            "cookie",
            "innerText",
            "textContent",
            "querySelector",
            "fetch",
        ] {
            assert!(
                !STORAGE_SCRIPT.contains(banned),
                "the storage script mentions {banned}"
            );
        }
        assert!(STORAGE_SCRIPT.contains("localStorage"));
        assert!(STORAGE_SCRIPT.contains("sessionStorage"));
        assert!(STORAGE_SCRIPT.contains("JSON.stringify"));
    }

    #[test]
    fn header_values_come_out_as_hashes_without_the_value() {
        let hasher = RandomState::new();
        let headers = serde_json::json!({
            "Authorization": "Bearer zq-token-secret-456",
            "X-Gateway-Key": "zq-gateway-key-123",
            "Accept": "application/json",
            "Cookie": "sid=zq-cookie-value-111",
            "User-Agent": "zq-agent-string-1",
        });
        let hashes = header_values(&hasher, &headers);
        let names: Vec<&str> = hashes.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&"authorization") && names.contains(&"x-gateway-key"));
        let auth = hashes.iter().find(|h| h.name == "authorization").unwrap();
        assert_eq!(auth.scheme, Some("Bearer"));
        assert_eq!(auth.hash, hasher.hash_one("zq-token-secret-456"));
    }

    #[test]
    fn bodies_that_look_like_json_are_sniffed() {
        assert!(looks_like_json(b"  \n{\"a\":1}"));
        assert!(looks_like_json(b"[1]"));
        assert!(!looks_like_json(b"<html>"));
        assert!(!looks_like_json(b"hello {"));
        assert!(!looks_like_json(b"   "));
        assert!(may_hold_json("text/plain"));
        assert!(may_hold_json(""));
        assert!(!may_hold_json("image/png"));
        assert!(!may_hold_json("Font/woff2"));
    }

    #[test]
    fn network_is_enabled_without_request_bodies() {
        let json = serde_json::to_string(&network_enable()).unwrap();
        assert_eq!(json, r#"{"maxPostDataSize":0}"#);
    }

    #[test]
    fn header_names_keep_app_headers_and_drop_standard_ones() {
        let headers = serde_json::json!({
            "X-Demo-Token": "zq-secret-header-123",
            "Authorization": "Bearer zq-secret-header-123",
            "Accept": "*/*",
            "Content-Type": "application/json",
            "x-requested-with": "XMLHttpRequest",
            "User-Agent": "u", "Accept-Encoding": "gzip", "Accept-Language": "en",
            "Referer": "r", "Origin": "o", "Host": "h", "Connection": "c",
            "Content-Length": "1", "Cookie": "sid=zq-secret-header-123", "DNT": "1",
            "Priority": "u=1", "Cache-Control": "no-cache", "Pragma": "no-cache",
            "Upgrade-Insecure-Requests": "1", "Sec-Fetch-Mode": "cors",
            "sec-ch-ua": "x",
            "bad name": "v", "a_b": "v", "-lead": "v", "": "v",
            "x-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa": "v",
        });
        assert_eq!(
            header_names(&headers),
            vec![
                "accept",
                "authorization",
                "content-type",
                "x-demo-token",
                "x-requested-with"
            ]
        );
        assert!(header_names(&serde_json::json!("x")).is_empty());
        assert_eq!(STANDARD_HEADERS.len(), 14);
    }

    #[test]
    fn html_mimes() {
        assert!(is_html_mime("text/html"));
        assert!(is_html_mime("Text/HTML; charset=utf-8"));
        assert!(!is_html_mime("text/plain"));
        assert!(!is_html_mime("application/xhtml+xml"));
    }

    #[test]
    fn json_mimes() {
        assert!(is_json_mime("application/json"));
        assert!(is_json_mime("Application/JSON; charset=utf-8"));
        assert!(is_json_mime("application/vnd.api+json"));
        assert!(!is_json_mime("text/html"));
        assert!(!is_json_mime("application/jsonp"));
        assert!(!is_json_mime(""));
    }

    #[test]
    fn only_web_urls_are_recorded() {
        assert!(is_web("http://127.0.0.1:1/x"));
        assert!(is_web("https://app.example.com/"));
        assert!(!is_web("data:text/plain,hi"));
        assert!(!is_web("chrome-extension://abc/x"));
        assert!(!is_web("blob:http://a/b"));
    }
}
