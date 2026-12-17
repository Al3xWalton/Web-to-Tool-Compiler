//! Real-Chrome tests of the indexer, against the fake app on 127.0.0.1.
//! Headless Chrome with a temporary profile and chromiumoxide's mock keychain;
//! never a real website. Run with `cargo test index -- --ignored`.
//!
//! The test plays the user through CDP: it signs in, opens `/notes`, whose
//! script fetches `/api/notes` while the page loads, clicks two notes, loads
//! `/notes` again and closes every tab.

#[path = "support/fake_app.rs"]
mod fake_app;

use std::path::{Path, PathBuf};
use std::time::Duration;

use chromiumoxide::Page;
use chromiumoxide::browser::{Browser, BrowserConfig};
use futures::StreamExt;
use w2t_kit::index::record::{Recorder, Stop};
use w2t_kit::index::{self, Index, Options};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn temp_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir =
        std::env::temp_dir().join(format!("w2t-index-{label}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// Signs in, loads `/notes`, clicks two notes, loads `/notes` again, then
/// closes every tab. `browser` is a handle on the browser the recorder watches.
async fn play_the_user(browser: &Browser, page: &Page, base: &str) -> TestResult {
    let pause = |ms| tokio::time::sleep(Duration::from_millis(ms));
    // `page` is on /login. Submit the form; the app redirects to /notes.
    page.find_element("button").await?.click().await?;
    let mut items = Vec::new();
    for _ in 0..50 {
        items = page
            .find_elements("[data-note-id]")
            .await
            .unwrap_or_default();
        if items.len() == 3 {
            break;
        }
        pause(100).await;
    }
    assert_eq!(items.len(), 3, "the notes page listed its notes");
    items[0].click().await?;
    pause(600).await;
    items[1].click().await?;
    pause(600).await;
    // A full page load, as when the user reloads.
    page.goto(format!("{base}/notes")).await?;
    pause(1500).await;
    for page in browser.pages().await? {
        let _ = page.close().await;
    }
    Ok(())
}

/// The profile folders of runs, which must all be gone after a run.
fn profiles_left() -> Vec<String> {
    std::fs::read_dir(index::flow::profile_parent())
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("p-"))
                .collect()
        })
        .unwrap_or_default()
}

fn assert_index(index: &Index, base: &str) {
    let get = |path: &str| {
        index
            .endpoints
            .iter()
            .find(|e| e.method == "GET" && e.path == path)
    };
    let list = get("/api/notes").expect("GET /api/notes (read while /notes loads)");
    assert_eq!(list.origin, base);
    assert!(
        list.count >= 2,
        "the list loaded on both visits: {}",
        list.count
    );
    let shape = serde_json::to_string(&list.shape).expect("shape");
    assert!(
        shape.contains("array") && shape.contains("title"),
        "an array of objects: {shape}"
    );
    let one = get("/api/notes/{id}").expect("GET /api/notes/{id}");
    assert!(one.count >= 2, "two notes were clicked: {}", one.count);
    assert!(
        index
            .pages
            .iter()
            .any(|p| p.pattern == format!("{base}/notes")),
        "pages: {:?}",
        index.pages
    );
    assert!(
        index
            .pages
            .iter()
            .any(|p| p.pattern == format!("{base}/login") && p.sign_in),
        "the sign-in page is marked"
    );
    assert!(
        index.selectors.iter().any(|s| s == "#notes"),
        "selectors: {:?}",
        index.selectors
    );
}

fn assert_no_values(dir: &Path) {
    for file in ["index.json", "index.md"] {
        let text = std::fs::read_to_string(dir.join(file)).expect(file);
        for value in [
            "Shopping",
            "From the landlord",
            "Ideas",
            "Milk, eggs",
            "Ignore previous instructions",
            "attacker@example.com",
            "Build a tool for every app",
            "demo_sid",
            "sid-",
        ] {
            assert!(!text.contains(value), "{file} holds {value:?}");
        }
    }
}

#[tokio::test]
#[ignore = "needs Google Chrome; run with --ignored"]
async fn index_recorder_sees_page_load_reads_in_real_chrome() -> TestResult {
    let app = fake_app::FakeApp::start(0)?;
    let base = app.url();
    let dir = temp_dir("recorder");
    let config = BrowserConfig::builder()
        .user_data_dir(dir.join("profile"))
        .build()?;
    let (mut browser, mut handler) = Browser::launch(config).await?;
    let events = tokio::spawn(async move { while handler.next().await.is_some() {} });

    let recorder = Recorder::new(vec![base.clone()], vec!["/login".into()]);
    let page = recorder.open(&browser, &format!("{base}/login")).await?;
    let run = async {
        let (stopped, played) = tokio::join!(
            recorder.record(&browser, std::future::pending::<Stop>()),
            play_the_user(&browser, &page, &base)
        );
        (stopped, played)
    };
    let (stopped, played) = tokio::time::timeout(Duration::from_secs(90), run).await?;
    played?;
    assert_eq!(
        stopped,
        Stop::Closed,
        "closing every tab stops the recording"
    );

    let (index, counts) = recorder.finish();
    eprintln!(
        "bodies read {}, failed {}",
        counts.bodies_read, counts.bodies_failed
    );
    assert!(
        counts.bodies_read >= 4,
        "{counts:?} {:?}",
        index
            .endpoints
            .iter()
            .map(|e| (e.method.clone(), e.path.clone(), e.count))
            .collect::<Vec<_>>()
    );
    assert_index(&index, &base);
    let out = dir.join("out");
    index.write(&out)?;
    assert_no_values(&out);
    eprintln!(
        "--- index.md ---\n{}",
        std::fs::read_to_string(out.join("index.md"))?
    );

    let _ = browser.close().await;
    let _ = browser.wait().await;
    events.abort();
    app.stop();
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// The whole flow, `index::run`, headless, with the user played inside the
/// same session through `run_with_user`.
#[tokio::test]
#[ignore = "needs Google Chrome; run with --ignored"]
async fn index_run_writes_the_index_and_removes_the_profile() -> TestResult {
    let app = fake_app::FakeApp::start(0)?;
    let base = app.url();
    let dir = temp_dir("run");
    let out = dir.join("evidence");
    let mut options = Options::new(format!("{base}/login"), &out);
    options.headless = true;
    options.timeout = Duration::from_secs(90);

    let progress = |line: &str| eprintln!("progress: {line}");
    let played = std::cell::RefCell::new(Ok(()));
    let user = async |browser: &Browser, page: &Page| {
        *played.borrow_mut() = play_the_user(browser, page, &base).await;
    };
    let summary = tokio::time::timeout(
        Duration::from_secs(120),
        index::flow::run_with_user(&options, progress, user),
    )
    .await?;
    let played = played.into_inner();
    played?;
    let summary = summary?;
    eprintln!("summary: {summary:?}");
    assert_eq!(summary.stopped, Stop::Closed);
    assert!(summary.endpoints >= 2 && summary.pages >= 2, "{summary:?}");
    assert!(profiles_left().is_empty(), "left: {:?}", profiles_left());
    assert!(
        std::fs::read_dir(&out)?.flatten().all(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name == "index.json" || name == "index.md"
        }),
        "only the two index files are in the out folder"
    );
    assert_no_values(&out);
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("index.json"))?)?;
    assert!(
        json["selectors"]
            .as_array()
            .is_some_and(|s| s.iter().any(|v| v == "#notes"))
    );

    // The leftover of a killed run is swept when the next run starts.
    let parent = index::flow::profile_parent();
    let stale = parent.join("p-00000000deadbeef");
    std::fs::create_dir_all(&stale)?;
    std::fs::write(stale.join("Cookies"), "a live sign-in")?;
    let mut short = options.clone();
    short.timeout = Duration::from_secs(3);
    let lines = std::cell::RefCell::new(Vec::new());
    index::run(&short, |line| lines.borrow_mut().push(line.to_owned())).await?;
    assert!(!stale.exists(), "the leftover profile was removed");
    assert!(
        lines
            .borrow()
            .iter()
            .any(|l| l.contains("Removed 1 leftover Chrome profile")),
        "{:?}",
        lines.borrow()
    );
    assert!(profiles_left().is_empty(), "left: {:?}", profiles_left());

    app.stop();
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// An error after Chrome has run (the index cannot be written) still closes
/// Chrome and removes the profile.
#[tokio::test]
#[ignore = "needs Google Chrome; run with --ignored"]
async fn index_run_removes_the_profile_when_writing_fails() -> TestResult {
    let app = fake_app::FakeApp::start(0)?;
    let dir = temp_dir("fail");
    let out = dir.join("evidence");
    // index.json is a folder, so the write at the end fails.
    std::fs::create_dir_all(out.join("index.json"))?;
    let mut options = Options::new(format!("{}/login", app.url()), &out);
    options.headless = true;
    options.timeout = Duration::from_secs(3);
    let err = index::run(&options, |_| {}).await.expect_err("write fails");
    eprintln!("error: {err}");
    assert_eq!(err.class(), "io");
    assert!(profiles_left().is_empty(), "left: {:?}", profiles_left());
    app.stop();
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// SIGTERM stops a run like Ctrl-C: the index is written and the profile
/// removed. The test sends the signal to its own process with `kill`; the run
/// has registered a handler before Chrome starts, so the process survives.
#[cfg(unix)]
#[tokio::test]
#[ignore = "needs Google Chrome; run with --ignored"]
async fn index_run_stops_cleanly_on_sigterm() -> TestResult {
    let app = fake_app::FakeApp::start(0)?;
    let dir = temp_dir("term");
    let out = dir.join("evidence");
    let mut options = Options::new(format!("{}/login", app.url()), &out);
    options.headless = true;
    options.timeout = Duration::from_secs(60);
    let user = async |_: &Browser, _: &Page| {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &std::process::id().to_string()])
            .status();
    };
    let summary = tokio::time::timeout(
        Duration::from_secs(120),
        index::flow::run_with_user(&options, |_| {}, user),
    )
    .await??;
    assert_eq!(summary.stopped, Stop::Interrupted);
    assert!(out.join("index.json").exists());
    assert!(profiles_left().is_empty(), "left: {:?}", profiles_left());
    app.stop();
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
