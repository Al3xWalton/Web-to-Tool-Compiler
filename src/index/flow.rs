//! The whole `w2t-index` flow: a fresh Chrome profile, a visible Chrome, the
//! recording, the exploration after the user has signed in (see [`crawl`]),
//! the index on disk, and a clean-up that always happens.
//!
//! The Chrome profile holds the live signed-in session, so it lives in a
//! private folder of its own (`<temp>/w2t-index/`, mode 0700, ours, not a
//! link), never next to the index. Each run makes a fresh randomly named
//! child there and holds a lock on it; a run starts by removing the children
//! of runs that were killed. Ctrl-C, SIGTERM and SIGHUP are listened for
//! before Chrome starts, so a stopped run still cleans up.

use std::convert::Infallible;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use chromiumoxide::Page;
use chromiumoxide::browser::Browser;
use futures::StreamExt;
use futures::future::{Either, select};

use super::crawl::{self, Crawl};
use super::record::{Counts, Recorder, Stop};
use super::{Index, pattern};
use crate::error::{Error, Result};
use crate::signin::{EXIT_GRACE, chrome_builder};

/// The private folder, inside the system temp folder, that holds the Chrome
/// profiles of runs.
const PROFILE_PARENT: &str = "w2t-index";
/// The default time limit.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The default wait for the sign-in.
pub const DEFAULT_SIGN_IN_WAIT: Duration = Duration::from_secs(10 * 60);

/// How an indexing run goes.
#[derive(Debug, Clone)]
pub struct Options {
    /// Where Chrome opens. Its origin is always an app origin.
    pub start_url: String,
    /// Where `index.json` and `index.md` are written.
    pub out_dir: PathBuf,
    /// More origins that belong to the app. Not needed to find an API on
    /// another origin (JSON is recorded from every origin the pages call);
    /// the command line no longer fills it.
    pub origins: Vec<String>,
    /// Path prefixes of sign-in pages (default `/login`), on top of the
    /// segment rule in `pattern::is_sign_in_path`.
    pub sign_in_paths: Vec<String>,
    /// How long to record before stopping on its own.
    pub timeout: Duration,
    /// How long to wait for the sign-in before giving up (default ten
    /// minutes; at most `timeout`).
    pub sign_in_wait: Duration,
    /// Explore by following links once the user has signed in (default). Off
    /// (`--no-crawl`): the user browses and closes the window.
    pub crawl: bool,
    /// After exploring, keep recording until the window is closed, so the user
    /// can click what sits behind buttons.
    pub keep_open: bool,
    /// The most pages to explore.
    pub max_pages: usize,
    /// Test-only: headless Chrome with its mock keychain.
    pub headless: bool,
}

impl Options {
    /// Options with the defaults: `/login` (plus the usual sign-in words), thirty minutes (ten to sign in), exploring up to
    /// 150 pages, a visible Chrome.
    pub fn new(start_url: impl Into<String>, out_dir: impl Into<PathBuf>) -> Self {
        Self {
            start_url: start_url.into(),
            out_dir: out_dir.into(),
            origins: Vec::new(),
            sign_in_paths: vec!["/login".to_owned()],
            timeout: DEFAULT_TIMEOUT,
            sign_in_wait: DEFAULT_SIGN_IN_WAIT,
            crawl: true,
            keep_open: false,
            max_pages: crawl::DEFAULT_MAX_PAGES,
            headless: false,
        }
    }
}

/// What a run found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    /// Distinct endpoints.
    pub endpoints: usize,
    /// Distinct pages.
    pub pages: usize,
    /// Requests not kept: unparseable URLs, endpoints over the cap, and JSON
    /// bodies that could not be read.
    pub skipped: u64,
    /// Why recording stopped.
    pub stopped: Stop,
    /// What the exploration did, if it was run.
    pub crawl: Option<Crawl>,
}

impl Summary {
    fn of(index: &Index, counts: Counts, stopped: Stop) -> Self {
        Self {
            endpoints: index.endpoints.len(),
            pages: index.pages.len(),
            skipped: index.skipped_urls + index.dropped_endpoints + counts.bodies_failed,
            stopped,
            crawl: index.crawl.clone(),
        }
    }
}

fn index_error(reason: impl Into<String>, next: impl Into<String>) -> Error {
    Error::Index {
        reason: reason.into(),
        next: next.into(),
    }
}

/// Opens Chrome on the start URL, records until the window is closed, the
/// time is up or Ctrl-C, writes the index, and removes the Chrome profile.
/// `progress` gets one line when Chrome is open, for stderr.
///
/// The profile folder (a fresh child of `<temp>/w2t-index`, owner-only) is
/// removed on every path out: success, an error, the timeout, Ctrl-C, SIGTERM
/// and SIGHUP. Leftovers of killed runs are removed first. If the profile
/// cannot be removed the run fails and says where it is.
///
/// # Errors
/// [`Error::Index`] for a start URL that is not http(s), an out folder that is
/// a link, a profile parent that is not ours, a profile that cannot be
/// removed, or Chrome that cannot be started or driven; [`Error::Io`] if the
/// index cannot be written.
pub async fn run(options: &Options, progress: impl Fn(&str)) -> Result<Summary> {
    run_with_user(options, progress, async |_: &Browser, _: &Page| {}).await
}

/// [`run`] with a scripted user, for tests: `user` gets the browser and the
/// start tab (already recorded) and plays the user's part in the same
/// session, so no second DevTools client is needed. Recording stops as usual,
/// for instance when `user` closes every tab.
#[doc(hidden)]
pub async fn run_with_user<U>(
    options: &Options,
    progress: impl Fn(&str),
    user: U,
) -> Result<Summary>
where
    U: for<'a> AsyncFnOnce(&'a Browser, &'a Page),
{
    let start = pattern::parse(&options.start_url)
        .filter(|_| {
            options.start_url.starts_with("http://") || options.start_url.starts_with("https://")
        })
        .ok_or_else(|| {
            index_error(
                "The start URL is not a plain http(s) address",
                "Pass the app's address, such as https://app.example.com/, and run w2t-index again.",
            )
        })?;
    let mut origins = vec![start.origin];
    origins.extend(options.origins.iter().cloned());

    // Nothing is made, and Chrome is never opened, for an out folder that is
    // a link.
    super::refuse_symlink(&options.out_dir)?;
    // Listening starts before Chrome does, so a signal can never find a
    // profile with nobody to remove it.
    let signals = Signals::register()?;
    let (guard, swept) = ProfileGuard::create_in(&profile_parent())?;
    if swept > 0 {
        progress(&format!(
            "Removed {swept} leftover Chrome profile{} from earlier runs.",
            if swept == 1 { "" } else { "s" }
        ));
    }
    let profile = guard.dir.clone();
    let result = record_into(options, origins, &profile, &progress, signals, user).await;
    match (guard.remove(), result) {
        (Ok(()), result) => result,
        (Err(e), Ok(_)) => Err(e),
        (Err(_), Err(first)) => Err(first),
    }
}

async fn record_into<U>(
    options: &Options,
    origins: Vec<String>,
    profile: &Path,
    progress: &impl Fn(&str),
    signals: Signals,
    user: U,
) -> Result<Summary>
where
    U: for<'a> AsyncFnOnce(&'a Browser, &'a Page),
{
    let config = chrome_builder(profile, !options.headless)
        .build()
        .map_err(|e| {
            index_error(
                format!("Google Chrome could not be found or configured ({e})"),
                "Install Google Chrome and run w2t-index again.",
            )
        })?;
    let (mut browser, mut handler) = Browser::launch(config).await.map_err(|e| {
        index_error(
            format!("Chrome could not be started ({e})"),
            "Close other w2t-index windows and run w2t-index again.",
        )
    })?;
    let events = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let recorder = Recorder::new(origins, options.sign_in_paths.clone());
    let explored = Mutex::new(crawl::State::new());
    let recorded = match recorder.open(&browser, &options.start_url).await {
        Ok(page) => {
            progress("Chrome is open.");
            let (finished, finish) = futures::channel::oneshot::channel::<()>();
            let stop = stop_or_crawled(options.timeout, signals, finish);
            // Exploring runs beside the recording. It never ends on its own
            // (after it finishes it waits), so the select below is decided by
            // the recording; when the exploration is over and the window is not
            // to be kept open, it asks the recording to stop.
            let config = crawl::Config {
                origins: recorder.origins(),
                sign_in_paths: options.sign_in_paths.clone(),
                max_pages: options.max_pages,
                wait: options.sign_in_wait,
            };
            let exploring = async {
                if options.crawl {
                    let settled = async |p: &Page| recorder.sample_page(p).await;
                    let end = crawl::run(&page, &config, &explored, &progress, &settled).await;
                    if end == crawl::CrawlEnd::NoSignIn {
                        let _ = finished.send(());
                    } else if options.keep_open && end != crawl::CrawlEnd::SessionEnded {
                        progress(
                            "Finished exploring. Click anything else you want included \
                             (things behind buttons), then close the window.",
                        );
                    } else {
                        progress("Finished exploring.");
                        let _ = finished.send(());
                    }
                }
                std::future::pending::<Infallible>().await
            };
            let recording =
                futures::future::join(recorder.record(&browser, stop), user(&browser, &page));
            match select(Box::pin(recording), Box::pin(exploring)).await {
                Either::Left(((stopped, ()), _)) => Ok(stopped),
                Either::Right((never, _)) => match never {},
            }
        }
        Err(e) => Err(e),
    };

    // One last look at storage and cookies while Chrome is still open (a
    // closed window gives nothing), then Chrome closes on every path, before
    // the index is judged.
    let _ = tokio::time::timeout(Duration::from_secs(10), recorder.sample(&browser)).await;
    let _ = browser.close().await;
    if tokio::time::timeout(EXIT_GRACE, browser.wait())
        .await
        .is_err()
    {
        let _ = browser.kill().await;
    }
    events.abort();

    let stopped = recorded?;
    let (mut index, counts) = recorder.finish();
    if options.crawl {
        let state = explored
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        index.crawl = Some(state.final_crawl(stopped));
    }
    index.write(&options.out_dir)?;
    if let Some(crawl) = &index.crawl
        && crawl.stopped_because == crawl::CrawlEnd::NoSignIn
    {
        let seen = crawl.last_seen.as_ref().map_or_else(
            || "the window was never seen on a readable page".to_owned(),
            crawl::LastSeen::words,
        );
        progress(&format!(
            "NOTHING WAS EXPLORED: no signed-in page was seen. The index was written signed out ({}/index.json and index.md).",
            options.out_dir.display()
        ));
        return Err(index_error(
            format!("Nobody was signed in, so nothing was explored: {seen}"),
            "Run again when the user is at the screen; if they did sign in, this is a w2t gap to report.",
        ));
    }
    Ok(Summary::of(&index, counts, stopped))
}

/// The signals that stop a run early, registered up front.
struct Signals {
    #[cfg(unix)]
    streams: Vec<tokio::signal::unix::Signal>,
}

impl Signals {
    /// Starts listening for Ctrl-C, SIGTERM and SIGHUP (on unix; elsewhere
    /// Ctrl-C is listened for when recording starts).
    fn register() -> Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut streams = Vec::new();
            for kind in [
                SignalKind::interrupt(),
                SignalKind::terminate(),
                SignalKind::hangup(),
            ] {
                streams.push(signal(kind).map_err(|e| {
                    index_error(
                        format!("The run could not listen for Ctrl-C ({e})"),
                        "Run w2t-index again.",
                    )
                })?);
            }
            Ok(Self { streams })
        }
        #[cfg(not(unix))]
        Ok(Self {})
    }

    /// Finishes when any of the signals arrives.
    async fn arrived(self) {
        #[cfg(unix)]
        {
            let waits = self
                .streams
                .into_iter()
                .map(|mut s| Box::pin(async move { s.recv().await }));
            let _ = futures::future::select_all(waits).await;
        }
        #[cfg(not(unix))]
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// [`stop_signal`], or [`Stop::Crawled`] once the exploration sends on
/// `finished`. A `finished` that is dropped without sending never stops it.
async fn stop_or_crawled(
    limit: Duration,
    signals: Signals,
    finished: futures::channel::oneshot::Receiver<()>,
) -> Stop {
    let crawled = async {
        if finished.await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    match select(Box::pin(stop_signal(limit, signals)), Box::pin(crawled)).await {
        Either::Left((stop, _)) => stop,
        Either::Right(_) => Stop::Crawled,
    }
}

/// Finishes with [`Stop::TimedOut`] after `limit` or [`Stop::Interrupted`] on
/// Ctrl-C, SIGTERM or SIGHUP.
async fn stop_signal(limit: Duration, signals: Signals) -> Stop {
    let time = Box::pin(tokio::time::sleep(limit));
    let interrupt = Box::pin(signals.arrived());
    match select(time, interrupt).await {
        Either::Left(_) => Stop::TimedOut,
        Either::Right(_) => Stop::Interrupted,
    }
}

/// The private folder that holds the profiles: `<temp>/w2t-index`.
pub fn profile_parent() -> PathBuf {
    std::env::temp_dir().join(PROFILE_PARENT)
}

/// One run's profile folder, removed when [`ProfileGuard::remove`] is called
/// or, as a backstop, when the guard is dropped (a panic, an early return).
/// While it lives it holds a lock on `<name>.lock` beside the folder, so a
/// run that starts meanwhile can tell it from a leftover.
struct ProfileGuard {
    dir: PathBuf,
    lock_path: PathBuf,
    /// Held for its lock; the lock goes when the file is closed.
    _lock: File,
    removed: bool,
}

/// How a profile child is named: `p-` and 16 lowercase hex digits.
fn is_child_name(name: &str) -> bool {
    name.strip_prefix("p-")
        .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// 64 random bits, from the operating system's seed for the standard hasher.
fn random_u64(extra: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::hash::RandomState::new().build_hasher();
    h.write_u64(extra);
    h.write_u32(std::process::id());
    h.finish()
}

impl ProfileGuard {
    /// Makes sure `parent` is a private folder of ours, removes the leftover
    /// children of runs that are gone (returning how many), and makes a fresh
    /// child with `create_dir`, which fails if the name is taken.
    fn create_in(parent: &Path) -> Result<(Self, usize)> {
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |source| Error::Io { path, source }
        };
        ensure_private_parent(parent)?;
        let swept = sweep(parent);
        let mut last = None;
        for attempt in 0..8u64 {
            let name = format!("p-{:016x}", random_u64(attempt));
            let dir = parent.join(&name);
            let lock_path = parent.join(format!("{name}.lock"));
            // The lock comes first, so a run that sweeps never sees a child
            // without its lock held.
            let lock = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(io(&lock_path)(e)),
            };
            if let Err(e) = lock.try_lock() {
                let _ = std::fs::remove_file(&lock_path);
                last = Some(std::io::Error::other(e.to_string()));
                continue;
            }
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            match builder.create(&dir) {
                Ok(()) => {
                    return Ok((
                        Self {
                            dir,
                            lock_path,
                            _lock: lock,
                            removed: false,
                        },
                        swept,
                    ));
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&lock_path);
                    last = Some(e);
                }
            }
        }
        Err(io(parent)(last.unwrap_or_else(|| {
            std::io::Error::other("could not make a fresh profile folder")
        })))
    }

    /// Removes the folder. Chrome may still be writing for a moment after it
    /// exits, so a failure is tried again.
    ///
    /// # Errors
    /// [`Error::Index`] naming the folder if it could not be removed: it
    /// holds a live sign-in. A loud line goes to stderr as well.
    fn remove(mut self) -> Result<()> {
        self.removed = true;
        let outcome = remove_tree(&self.dir);
        if outcome.is_ok() {
            let _ = std::fs::remove_file(&self.lock_path);
        }
        outcome.map_err(|_| leftover_error(&self.dir))
    }
}

impl Drop for ProfileGuard {
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        match remove_tree(&self.dir) {
            Ok(()) => {
                let _ = std::fs::remove_file(&self.lock_path);
            }
            // The loud line is printed; nothing can be returned from a drop.
            Err(_) => drop(leftover_error(&self.dir)),
        }
    }
}

/// Removes a folder, trying again for a second for a Chrome that is still
/// writing.
fn remove_tree(dir: &Path) -> std::io::Result<()> {
    let mut last = Ok(());
    for _ in 0..5 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => last = Err(e),
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    last
}

/// Prints the loud line for a profile that could not be removed and returns
/// it as an error.
fn leftover_error(dir: &Path) -> Error {
    eprintln!(
        "WARNING: the Chrome profile {} could not be removed and holds a live sign-in. \
         Delete that folder now.",
        dir.display()
    );
    index_error(
        format!(
            "The Chrome profile {} could not be removed. It holds a live sign-in",
            dir.display()
        ),
        format!("Delete {} now, then run w2t-index again.", dir.display()),
    )
}

/// `parent` must be a real folder (not a link) that we own, with mode 0700.
/// It is made if missing; a loose mode on one of ours is tightened.
fn ensure_private_parent(parent: &Path) -> Result<()> {
    let io = |source| Error::Io {
        path: parent.to_path_buf(),
        source,
    };
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(parent) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io(e)),
    }
    let meta = std::fs::symlink_metadata(parent).map_err(io)?;
    if !meta.is_dir() {
        return Err(index_error(
            format!("{} is a link or not a folder", parent.display()),
            format!(
                "Delete {} (it was not made by w2t-index) and run w2t-index again.",
                parent.display()
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.uid() != own_uid(parent)? {
            return Err(index_error(
                format!("{} belongs to another user", parent.display()),
                "Set TMPDIR to a folder of your own and run w2t-index again.",
            ));
        }
        if meta.mode() & 0o077 != 0 {
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700)).map_err(io)?;
        }
    }
    Ok(())
}

/// Our user id, read from a file we make and remove next to `parent`.
#[cfg(unix)]
fn own_uid(parent: &Path) -> Result<u32> {
    use std::os::unix::fs::MetadataExt;
    let probe_dir = parent.parent().unwrap_or(parent);
    let probe = probe_dir.join(format!(".w2t-probe-{:016x}", random_u64(99)));
    let io = |source| Error::Io {
        path: probe.clone(),
        source,
    };
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(io)?;
    let uid = file.metadata().map(|m| m.uid());
    drop(file);
    let _ = std::fs::remove_file(&probe);
    uid.map_err(io)
}

/// Removes the children of `parent` whose run is gone (their lock can be
/// taken, or has no lock file), and lock files with no folder. Returns how
/// many profile folders were removed. Anything not named like ours is left
/// alone, and a folder that cannot be removed is reported on stderr.
fn sweep(parent: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let child = name.strip_suffix(".lock").unwrap_or(&name);
        if !is_child_name(child) {
            continue;
        }
        let is_lock = name.ends_with(".lock");
        let dir = parent.join(child);
        let lock_path = parent.join(format!("{child}.lock"));
        // A folder is handled once, through its own entry.
        if is_lock && dir.exists() {
            continue;
        }
        if !is_lock && !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        // Live: its run holds the lock.
        let held = match File::options().write(true).open(&lock_path) {
            Ok(f) => f.try_lock().is_err().then_some(f),
            Err(_) => None,
        };
        if held.is_some() {
            continue;
        }
        if !is_lock {
            if remove_tree(&dir).is_err() {
                leftover_error(&dir);
                continue;
            }
            removed += 1;
        }
        let _ = std::fs::remove_file(&lock_path);
    }
    removed
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // tests may panic; the crate denies it elsewhere
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let dir =
            std::env::temp_dir().join(format!("w2t-flow-{label}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn children(parent: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(parent)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_profile_is_a_private_random_child_and_removed() {
        let root = temp("guard");
        let parent = root.join(PROFILE_PARENT);
        let (guard, swept) = ProfileGuard::create_in(&parent).unwrap();
        assert_eq!(swept, 0);
        let profile = guard.dir.clone();
        assert_eq!(profile.parent(), Some(parent.as_path()));
        assert!(is_child_name(
            &profile.file_name().unwrap().to_string_lossy()
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [&parent, &profile] {
                let mode = std::fs::metadata(dir).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700, "{}", dir.display());
            }
        }
        std::fs::write(profile.join("Cookies"), "x").unwrap();
        guard.remove().unwrap();
        assert!(!profile.exists());
        assert!(children(&parent).is_empty(), "{:?}", children(&parent));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn two_runs_get_different_profiles() {
        let root = temp("two");
        let parent = root.join(PROFILE_PARENT);
        let (a, _) = ProfileGuard::create_in(&parent).unwrap();
        let (b, _) = ProfileGuard::create_in(&parent).unwrap();
        assert_ne!(a.dir, b.dir);
        // The second run did not sweep the first one's live profile.
        assert!(a.dir.exists() && b.dir.exists());
        a.remove().unwrap();
        b.remove().unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_dropped_guard_removes_the_profile() {
        let root = temp("drop");
        let parent = root.join(PROFILE_PARENT);
        let (guard, _) = ProfileGuard::create_in(&parent).unwrap();
        std::fs::write(guard.dir.join("Cookies"), "x").unwrap();
        drop(guard);
        assert!(children(&parent).is_empty(), "{:?}", children(&parent));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn stale_profiles_of_killed_runs_are_swept_at_start() {
        let root = temp("stale");
        let parent = root.join(PROFILE_PARENT);
        ensure_private_parent(&parent).unwrap();
        // Two leftovers (one with a lock file nobody holds), a folder and a
        // file that are not ours, and a lock with no folder.
        for name in ["p-00000000000000aa", "p-00000000000000bb"] {
            std::fs::create_dir(parent.join(name)).unwrap();
            std::fs::write(parent.join(name).join("Cookies"), "live session").unwrap();
        }
        std::fs::write(parent.join("p-00000000000000bb.lock"), "").unwrap();
        std::fs::write(parent.join("p-00000000000000cc.lock"), "").unwrap();
        std::fs::create_dir(parent.join("other-folder")).unwrap();
        std::fs::write(parent.join("notes.txt"), "mine").unwrap();
        std::fs::create_dir(parent.join("p-short")).unwrap();

        let (guard, swept) = ProfileGuard::create_in(&parent).unwrap();
        assert_eq!(swept, 2);
        let mut names = children(&parent);
        let own = guard
            .dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        names.retain(|n| *n != own && *n != format!("{own}.lock"));
        assert_eq!(names, vec!["notes.txt", "other-folder", "p-short"]);
        guard.remove().unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_symlinked_or_foreign_parent_is_refused() {
        let root = temp("parent");
        let real = root.join("real");
        std::fs::create_dir(&real).unwrap();
        let parent = root.join(PROFILE_PARENT);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real, &parent).unwrap();
            let err = ProfileGuard::create_in(&parent).err().unwrap();
            assert_eq!(err.class(), "index");
            assert!(children(&real).is_empty(), "nothing was made through it");
            std::fs::remove_file(&parent).unwrap();
        }
        // A file where the folder should be.
        std::fs::write(&parent, "x").unwrap();
        assert_eq!(
            ProfileGuard::create_in(&parent).err().unwrap().class(),
            "index"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_loose_parent_of_ours_is_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp("loose");
        let parent = root.join(PROFILE_PARENT);
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_parent(&parent).unwrap();
        let mode = std::fs::metadata(&parent).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_profile_that_cannot_be_removed_is_an_error_naming_it() {
        let root = temp("stuck");
        let parent = root.join(PROFILE_PARENT);
        let (guard, _) = ProfileGuard::create_in(&parent).unwrap();
        let dir = guard.dir.clone();
        // Taking away the parent's write permission stops the removal.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o500)).unwrap();
            // Running as root ignores the mode: then there is nothing to test.
            if std::fs::File::create(parent.join("probe")).is_ok() {
                std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
                guard.remove().unwrap();
                std::fs::remove_dir_all(&root).unwrap();
                return;
            }
            let err = guard.remove().unwrap_err();
            assert_eq!(err.class(), "index");
            let text = err.to_string();
            assert!(
                text.contains(&dir.display().to_string()) && text.contains("live sign-in"),
                "{text}"
            );
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_start_url_that_is_not_http_is_refused_before_anything_is_made() {
        let root = temp("url");
        let out = root.join("out");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for url in ["file:///etc/passwd", "not a url", "javascript:alert(1)"] {
            let err = runtime
                .block_on(run(&Options::new(url, &out), |_| {}))
                .unwrap_err();
            assert_eq!(err.class(), "index", "{url}");
        }
        assert!(!out.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_out_folder_is_refused_before_chrome_starts() {
        let root = temp("link");
        let real = root.join("real");
        std::fs::create_dir(&real).unwrap();
        let out = root.join("out");
        std::os::unix::fs::symlink(&real, &out).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = runtime
            .block_on(run(&Options::new("http://127.0.0.1:9/", &out), |_| {}))
            .unwrap_err();
        assert_eq!(err.class(), "index");
        assert!(err.to_string().contains("symbolic link"), "{err}");
        assert!(children(&real).is_empty(), "nothing was written through it");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn signals_can_be_registered_before_chrome_starts() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let signals = Signals::register().unwrap();
            assert_eq!(signals.streams.len(), 3);
            // The time limit still wins when no signal comes.
            let stop = stop_signal(Duration::from_millis(10), signals).await;
            assert_eq!(stop, Stop::TimedOut);
        });
    }
}
