//! The whole `w2t-index` flow: a fresh Chrome profile, a visible Chrome, the
//! recording, the index on disk, and a clean-up that always happens.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chromiumoxide::Page;
use chromiumoxide::browser::Browser;
use futures::StreamExt;
use futures::future::{Either, select};

use super::record::{Counts, Recorder, Stop};
use super::{Index, pattern};
use crate::error::{Error, Result};
use crate::signin::{EXIT_GRACE, chrome_builder};

/// The profile folder's name inside the output folder.
pub const PROFILE_DIR: &str = ".w2t-index-profile";
/// The default time limit.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How an indexing run goes.
#[derive(Debug, Clone)]
pub struct Options {
    /// Where Chrome opens. Its origin is always an app origin.
    pub start_url: String,
    /// Where `index.json` and `index.md` are written.
    pub out_dir: PathBuf,
    /// More origins that belong to the app.
    pub origins: Vec<String>,
    /// Path prefixes of sign-in pages (default `/login`).
    pub sign_in_paths: Vec<String>,
    /// How long to record before stopping on its own.
    pub timeout: Duration,
    /// Test-only: headless Chrome with its mock keychain.
    pub headless: bool,
}

impl Options {
    /// Options with the defaults: `/login`, thirty minutes, a visible Chrome.
    pub fn new(start_url: impl Into<String>, out_dir: impl Into<PathBuf>) -> Self {
        Self {
            start_url: start_url.into(),
            out_dir: out_dir.into(),
            origins: Vec::new(),
            sign_in_paths: vec!["/login".to_owned()],
            timeout: DEFAULT_TIMEOUT,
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
}

impl Summary {
    fn of(index: &Index, counts: Counts, stopped: Stop) -> Self {
        Self {
            endpoints: index.endpoints.len(),
            pages: index.pages.len(),
            skipped: index.skipped_urls + index.dropped_endpoints + counts.bodies_failed,
            stopped,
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
/// The profile folder (`<out>/.w2t-index-profile`) is made owner-only and
/// removed on every path out: success, an error, the timeout and Ctrl-C.
///
/// # Errors
/// [`Error::Index`] for a start URL that is not http(s), a profile folder
/// that already holds files, or Chrome that cannot be started or driven;
/// [`Error::Io`] if the index cannot be written.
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

    let profile = options.out_dir.join(PROFILE_DIR);
    let guard = ProfileGuard::create(&profile)?;
    let result = record_into(options, origins, &profile, &progress, user).await;
    guard.remove();
    result
}

async fn record_into<U>(
    options: &Options,
    origins: Vec<String>,
    profile: &Path,
    progress: &impl Fn(&str),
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
    let recorded = match recorder.open(&browser, &options.start_url).await {
        Ok(page) => {
            progress("Chrome is open.");
            let (stopped, ()) = futures::future::join(
                recorder.record(&browser, stop_signal(options.timeout)),
                user(&browser, &page),
            )
            .await;
            Ok(stopped)
        }
        Err(e) => Err(e),
    };

    // Chrome closes on every path, before the index is judged.
    let _ = browser.close().await;
    if tokio::time::timeout(EXIT_GRACE, browser.wait())
        .await
        .is_err()
    {
        let _ = browser.kill().await;
    }
    events.abort();

    let stopped = recorded?;
    let (index, counts) = recorder.finish();
    index.write(&options.out_dir)?;
    Ok(Summary::of(&index, counts, stopped))
}

/// Finishes with [`Stop::TimedOut`] after `limit` or [`Stop::Interrupted`] on
/// Ctrl-C. If Ctrl-C cannot be listened for, only the time limit applies.
async fn stop_signal(limit: Duration) -> Stop {
    let time = Box::pin(tokio::time::sleep(limit));
    let interrupt = Box::pin(async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    });
    match select(time, interrupt).await {
        Either::Left(_) => Stop::TimedOut,
        Either::Right(_) => Stop::Interrupted,
    }
}

/// The profile folder, removed when [`ProfileGuard::remove`] is called or, as
/// a backstop, when the guard is dropped (a panic, an early return).
struct ProfileGuard {
    dir: PathBuf,
    removed: bool,
}

impl ProfileGuard {
    /// Creates the folder owner-only. Refuses a folder that already holds
    /// anything: it could be a real Chrome profile.
    fn create(dir: &Path) -> Result<Self> {
        let io = |source| Error::Io {
            path: dir.to_path_buf(),
            source,
        };
        match std::fs::read_dir(dir) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Err(index_error(
                        format!("{} already exists and is not empty", dir.display()),
                        format!(
                            "Move or delete {} (a leftover from an earlier run), then run w2t-index again.",
                            dir.display()
                        ),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(e)),
        }
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir).map_err(io)?;
        #[cfg(unix)]
        std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .map_err(io)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            removed: false,
        })
    }

    /// Removes the folder. Chrome may still be writing for a moment after it
    /// exits, so a failure is tried again.
    fn remove(mut self) {
        self.removed = true;
        for _ in 0..5 {
            if !self.dir.exists() || std::fs::remove_dir_all(&self.dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for ProfileGuard {
    fn drop(&mut self) {
        if !self.removed {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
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

    #[test]
    fn the_profile_is_owner_only_and_removed() {
        let root = temp("guard");
        let profile = root.join(PROFILE_DIR);
        let guard = ProfileGuard::create(&profile).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&profile).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        std::fs::write(profile.join("Cookies"), "x").unwrap();
        guard.remove();
        assert!(!profile.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_dropped_guard_removes_the_profile() {
        let root = temp("drop");
        let profile = root.join(PROFILE_DIR);
        drop(ProfileGuard::create(&profile).unwrap());
        assert!(!profile.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_profile_folder_with_files_is_refused_and_kept() {
        let root = temp("busy");
        let profile = root.join(PROFILE_DIR);
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("Preferences"), "x").unwrap();
        let err = ProfileGuard::create(&profile).err().unwrap();
        assert_eq!(err.class(), "index");
        assert!(err.to_string().contains("not empty"));
        assert!(profile.join("Preferences").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_empty_profile_folder_is_reused() {
        let root = temp("empty");
        let profile = root.join(PROFILE_DIR);
        std::fs::create_dir_all(&profile).unwrap();
        ProfileGuard::create(&profile).unwrap().remove();
        assert!(!profile.exists());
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
}
