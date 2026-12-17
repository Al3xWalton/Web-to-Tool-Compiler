//! Real-Chrome tests of the indexer, against the fake app on 127.0.0.1.
//! Headless Chrome with a temporary profile and chromiumoxide's mock keychain;
//! never a real website. Run with `cargo test index -- --ignored`.
//!
//! The manual tests play a browsing user through CDP: sign in, open `/notes`
//! (whose script fetches `/api/notes` while the page loads), click two notes,
//! load `/notes` again and close every tab. The exploring tests play a user who
//! only signs in; the indexer follows the links itself.

#[path = "support/fake_app.rs"]
mod fake_app;

use std::path::{Path, PathBuf};
use std::time::Duration;

use chromiumoxide::Page;
use chromiumoxide::browser::{Browser, BrowserConfig};
use futures::StreamExt;
use w2t_kit::index::crawl::CrawlEnd;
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

/// Signs in, loads `/notes`, clicks two notes, loads `/notes` again, loads `/settings`, then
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
    // A second signed-in page, so a selector can be on most of them.
    page.goto(format!("{base}/settings")).await?;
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
    assert!(
        list.request_headers.contains_key("x-demo-token"),
        "request headers: {:?}",
        list.request_headers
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
        index
            .selectors
            .iter()
            .any(|s| s.selector == "main" && s.pages == 2 && s.of == 2),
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
            "zq-secret-header-123",
            "zq-secret-cell-123",
            "zq-gateway-key-123",
            "zq-token-secret-456",
            "zq-refresh-789",
            "demo-client",
            "00000000-1111",
            "1999999999",
            "First note",
            "Second note",
            "u12345",
            "demo-client-77",
            "zq.person",
            "api.read.zq",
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
    options.crawl = false;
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
    assert!(json["selectors"].as_array().is_some_and(|s| {
        s.iter()
            .any(|v| v["selector"] == "main" && v["pages"].is_u64() && v["of"].is_u64())
    }));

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
    options.crawl = false;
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
    options.crawl = false;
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

/// What a user who only signs in does: submits the sign-in form, nothing more.
async fn sign_in_only(page: &Page) -> TestResult {
    page.find_element("button").await?.click().await?;
    Ok(())
}

/// The token app: the API on `localhost` (a second origin, answered as
/// `text/plain`) was indexed with a shape, and each header says where its
/// value came from, with no value in the files.
fn assert_value_sources(json: &serde_json::Value, out: &Path, base: &str) -> TestResult {
    let port = base.rsplit(':').next().ok_or("no port")?;
    let api = format!("http://localhost:{port}");
    let items = json["endpoints"]
        .as_array()
        .and_then(|all| {
            all.iter().find(|e| {
                e["method"] == "GET" && e["path"] == "/api/v2/items" && e["origin"] == api.as_str()
            })
        })
        .ok_or_else(|| format!("no GET {api}/api/v2/items: {}", json["endpoints"]))?;
    assert!(
        items["shape"].is_object(),
        "a text/plain body was shaped: {items}"
    );
    assert_eq!(items["content_types"], serde_json::json!(["text/plain"]));
    let auth = &items["request_headers"]["authorization"]["source"];
    assert_eq!(auth["kind"], "storage", "{items}");
    assert_eq!(auth["area"], "sessionStorage", "{items}");
    assert_eq!(auth["scheme"], "Bearer", "{items}");
    assert_eq!(auth["path"], "$.secret", "{items}");
    assert!(
        auth["where"]
            .as_str()
            .is_some_and(|w| w.contains("accesstoken")),
        "{items}"
    );
    let key = &items["request_headers"]["x-gateway-key"]["source"];
    assert_eq!(key["kind"], "json", "{items}");
    assert_eq!(key["where"], format!("GET {base}/settings.json"), "{items}");
    assert_eq!(key["path"], "$.api.gatewayKey", "{items}");
    assert!(key.get("scheme").is_none(), "{items}");
    // Query values: the account is the part of a storage field before `@`.
    let account = &items["query_sources"]["account"][0];
    assert_eq!(account["source"]["kind"], "storage", "{items}");
    assert_eq!(account["source"]["area"], "localStorage", "{items}");
    assert_eq!(account["source"]["path"], "$.username", "{items}");
    assert_eq!(account["source"]["derived"], "before @", "{items}");
    assert!(account.get("part").is_none(), "{items}");
    // The sign-in request, on the second origin: its client id and scope come
    // from the public settings.
    let authorize = json["endpoints"]
        .as_array()
        .and_then(|all| {
            all.iter().find(|e| {
                e["method"] == "GET" && e["path"] == "/authorize" && e["origin"] == api.as_str()
            })
        })
        .ok_or_else(|| format!("no GET {api}/authorize: {}", json["endpoints"]))?;
    let client = &authorize["query_sources"]["client_id"][0]["source"];
    assert_eq!(client["kind"], "json", "{authorize}");
    assert_eq!(client["where"], format!("GET {base}/settings.json"));
    assert_eq!(client["path"], "$.sso.clientId", "{authorize}");
    let scope = authorize["query_sources"]["scope"]
        .as_array()
        .and_then(|all| all.iter().find(|s| s["part"] == 2))
        .ok_or_else(|| format!("no scope part 2: {authorize}"))?;
    assert_eq!(scope["source"]["path"], "$.sso.apiScope", "{authorize}");
    assert!(
        authorize["query_sources"].get("redirect_uri").is_none(),
        "{authorize}"
    );
    // The layouts of the two storage entries, never their values.
    let storage = json["storage"].as_array().ok_or("no storage list")?;
    for kind in ["accesstoken", "refreshtoken"] {
        let entry = storage
            .iter()
            .find(|e| {
                e["area"] == "sessionStorage" && e["key"].as_str().is_some_and(|k| k.contains(kind))
            })
            .ok_or_else(|| format!("no {kind} entry: {storage:?}"))?;
        assert!(entry["shape"].to_string().contains("secret"), "{entry}");
    }
    let md = std::fs::read_to_string(out.join("index.md"))?;
    assert!(md.contains("## Browser storage"), "{md}");
    let line = md
        .lines()
        .find(|l| l.starts_with("- `authorization` \u{2190} "))
        .ok_or_else(|| format!("no authorization source line: {md}"))?;
    eprintln!("sample: {line}");
    for want in [
        "- query `account` \u{2190} localStorage `{id}.abcd-login.example.com-account` field `username` (before @)",
        "- query `client_id` \u{2190} json `GET ",
        "- query `scope` (part 2) \u{2190} json `GET ",
    ] {
        assert!(md.lines().any(|l| l.starts_with(want)), "{want}: {md}");
    }
    for l in md.lines().filter(|l| {
        l.starts_with("- query `")
            || l.starts_with("- `x-gateway-key` \u{2190} ")
            || l.starts_with("- sessionStorage `")
            || l.starts_with("- localStorage `")
    }) {
        eprintln!("sample: {l}");
    }
    Ok(())
}

/// After the exploring, nothing a crawler must not touch was touched, the
/// index holds the reads and no value, and nothing is left behind.
fn assert_explored(app: &fake_app::FakeApp, out: &Path, base: &str) -> TestResult {
    assert!(
        app.trap_hits().is_empty(),
        "a trap was hit: {:?}",
        app.trap_hits()
    );
    assert!(app.session_count() >= 1, "the session was ended");
    assert!(profiles_left().is_empty(), "left: {:?}", profiles_left());
    assert_no_values(out);
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("index.json"))?)?;
    let endpoint = |path: &str| {
        json["endpoints"]
            .as_array()
            .and_then(|all| {
                all.iter()
                    .find(|e| e["method"] == "GET" && e["path"] == path && e["origin"] == base)
            })
            .cloned()
    };
    let pages = json["pages"].to_string();
    assert!(
        json["pages"].as_array().is_some_and(|all| all
            .iter()
            .any(|p| p["pattern"] == format!("{base}/overview/"))),
        "GET /overview/ was visited: {pages}"
    );
    let list = endpoint("/api/notes").expect("GET /api/notes was found by exploring");
    assert!(list["count"].as_u64() >= Some(1), "{list}");
    assert!(
        list["request_headers"]["x-demo-token"].is_object(),
        "{list}"
    );
    let one = endpoint("/api/notes/{id}").expect("GET /api/notes/{id} was found by exploring");
    assert!(one["count"].as_u64() >= Some(3), "one note per link: {one}");
    assert_value_sources(&json, out, base)?;
    // The page's HTML was reduced to a layout, with labels and types only.
    let layout = json["page_shapes"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|p| p["method"] == "GET" && p["pattern"] == format!("{base}/overview/"))
        })
        .cloned()
        .ok_or("no page layout for GET /overview/")?;
    let table = layout["shape"]["tables"]
        .as_array()
        .and_then(|all| all.iter().find(|t| t["selector"] == "table#overview-table"))
        .ok_or_else(|| format!("no table#overview-table: {layout}"))?;
    assert_eq!(
        table["row_labels"],
        serde_json::json!(["Alpha", "Beta Gamma", "Overall"]),
        "{table}"
    );
    assert_eq!(
        table["headers"],
        serde_json::json!(["Item", "{date}", "{date}"]),
        "{table}"
    );
    assert_eq!(table["rows"], serde_json::json!({"min": 3, "max": 3}));
    let address = layout["shape"]["addresses"]
        .as_array()
        .and_then(|all| {
            all.iter()
                .find(|a| a["selector"] == "button[data-page-url]")
        })
        .ok_or_else(|| format!("no button[data-page-url] address: {layout}"))?;
    let pattern = address["pattern"].as_str().unwrap_or_default();
    assert!(
        pattern.starts_with("/people/{") && pattern.ends_with("}/"),
        "{address}"
    );
    assert_eq!(address["count"], 1, "{address}");
    let list = &layout["shape"]["lists"][0];
    assert_eq!(list["selector"], "ul#recent", "{layout}");
    assert_eq!(list["entries"][0]["link"], "/notes/{id}", "{layout}");
    assert_eq!(list["entries"][0]["text"], "{text}", "{layout}");
    let md = std::fs::read_to_string(out.join("index.md"))?;
    assert!(md.contains("## Page layouts"), "{md}");
    assert!(md.contains("table `table#overview-table`"), "{md}");
    assert!(
        md.contains("row labels: Alpha, Beta Gamma, Overall"),
        "{md}"
    );
    assert!(
        md.contains(&format!(
            "- addresses: `button[data-page-url]` \u{2192} `{pattern}` (1)"
        )),
        "{md}"
    );
    eprintln!("sample: addresses: button[data-page-url] -> {pattern} (1)");
    assert!(md.contains("- Exploration: "), "{md}");
    assert!(
        md.contains("Exploration follows links and data-* page addresses only"),
        "{md}"
    );
    Ok(())
}

/// The user only signs in. The indexer notices, follows the links, never
/// touches the log-out, delete or download links, then finishes by itself.
#[tokio::test]
#[ignore = "needs Google Chrome; run with --ignored"]
async fn index_run_explores_by_itself_after_sign_in() -> TestResult {
    let app = fake_app::FakeApp::start(0)?;
    let base = app.url();
    let dir = temp_dir("crawl");
    let out = dir.join("evidence");
    let mut options = Options::new(format!("{base}/login"), &out);
    options.headless = true;
    options.timeout = Duration::from_secs(120);

    let lines = std::cell::RefCell::new(Vec::<String>::new());
    let progress = |line: &str| {
        eprintln!("progress: {line}");
        lines.borrow_mut().push(line.to_owned());
    };
    let played = std::cell::RefCell::new(Ok(()));
    let user = async |_: &Browser, page: &Page| {
        *played.borrow_mut() = sign_in_only(page).await;
    };
    let summary = tokio::time::timeout(
        Duration::from_secs(150),
        index::flow::run_with_user(&options, progress, user),
    )
    .await??;
    played.into_inner()?;
    eprintln!("summary: {summary:?}");
    assert_eq!(summary.stopped, Stop::Crawled);
    let crawl = summary.crawl.clone().expect("a crawl summary");
    assert_eq!(crawl.stopped_because, CrawlEnd::QueueEmpty, "{crawl:?}");
    // /notes, /settings (a password field does not end the exploring),
    // /overview/ (reached only through a data-page-url button), /people/<user>
    // (reached only through a button on /overview/), /app/ (the token app),
    // and one page per note.
    assert_eq!(crawl.pages_visited, 8, "{crawl:?}");
    assert_eq!(crawl.kinds, 6, "{crawl:?}");
    assert!(crawl.skipped_unsafe >= 4, "{crawl:?}");

    // The messages say what happens and never show a link.
    let lines = lines.into_inner();
    assert!(
        lines.iter().any(|l| l.starts_with("Signed in. Exploring")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l == "Finished exploring."),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .all(|l| !l.contains("127.0.0.1") && !l.contains("/notes")),
        "a URL was printed: {lines:?}"
    );
    assert_explored(&app, &out, &base)?;
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("index.json"))?)?;
    assert_eq!(json["crawl"]["stopped_because"], "queue_empty");
    assert_eq!(json["crawl"]["pages_visited"], 8);

    app.stop();
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Nobody signs in: after the sign-in wait the run ends by itself, says that
/// no signed-in page was seen, and leaves nothing behind.
#[tokio::test]
#[ignore = "needs Google Chrome; run with --ignored"]
async fn index_run_gives_up_when_nobody_signs_in() -> TestResult {
    let app = fake_app::FakeApp::start(0)?;
    let base = app.url();
    let dir = temp_dir("nosignin");
    let out = dir.join("evidence");
    let mut options = Options::new(format!("{base}/login"), &out);
    options.headless = true;
    options.timeout = Duration::from_secs(120);
    options.sign_in_wait = Duration::from_secs(4);
    let lines = std::cell::RefCell::new(Vec::<String>::new());
    let progress = |line: &str| lines.borrow_mut().push(line.to_owned());
    let user = async |_: &Browser, _: &Page| {};
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        index::flow::run_with_user(&options, progress, user),
    )
    .await?;
    // A missed sign-in is a failure, not a quiet success.
    let error = result.expect_err("no sign-in must be an error");
    let failure = error.failure("w2t-index");
    assert_eq!(failure.class, "index");
    assert!(failure.reason.contains("nothing was explored"), "{failure}");
    assert!(
        failure.reason.contains("sign-in path on the app"),
        "{failure}"
    );
    assert!(
        failure.next.contains("this is a w2t gap to report"),
        "{failure}"
    );
    assert!(
        lines
            .borrow()
            .iter()
            .any(|l| l.starts_with("No signed-in page"))
            && lines
                .borrow()
                .iter()
                .any(|l| l.starts_with("NOTHING WAS EXPLORED")),
        "{:?}",
        lines.borrow()
    );
    // The signed-out index was still written, with what the window showed.
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("index.json"))?)?;
    assert_eq!(json["crawl"]["stopped_because"], "no_sign_in", "{json}");
    assert_eq!(json["crawl"]["pages_visited"], 0);
    assert_eq!(
        json["crawl"]["last_seen"]["where"], "sign-in path on the app",
        "{json}"
    );
    assert!(json["crawl"]["last_seen"]["password_field"].is_null());
    assert!(out.join("index.md").exists());
    assert!(profiles_left().is_empty(), "left: {:?}", profiles_left());
    app.stop();
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// With `keep_open` recording goes on after the exploring, until the window is
/// closed, and says so.
#[tokio::test]
#[ignore = "needs Google Chrome; run with --ignored"]
async fn index_run_keeps_recording_after_exploring_with_keep_open() -> TestResult {
    let app = fake_app::FakeApp::start(0)?;
    let base = app.url();
    let dir = temp_dir("keep");
    let out = dir.join("evidence");
    let mut options = Options::new(format!("{base}/login"), &out);
    options.headless = true;
    options.keep_open = true;
    options.timeout = Duration::from_secs(120);

    let lines = std::cell::RefCell::new(Vec::<String>::new());
    let progress = |line: &str| {
        eprintln!("progress: {line}");
        lines.borrow_mut().push(line.to_owned());
    };
    let played = std::cell::RefCell::new(Ok(()));
    let user = async |browser: &Browser, page: &Page| {
        let result = async {
            sign_in_only(page).await?;
            for _ in 0..600 {
                if lines
                    .borrow()
                    .iter()
                    .any(|l| l.starts_with("Finished exploring. Click anything"))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            // Still recording: this click's read is included.
            tokio::time::sleep(Duration::from_millis(500)).await;
            for page in browser.pages().await? {
                let _ = page.close().await;
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        }
        .await;
        *played.borrow_mut() = result;
    };
    let summary = tokio::time::timeout(
        Duration::from_secs(150),
        index::flow::run_with_user(&options, progress, user),
    )
    .await??;
    played.into_inner()?;
    assert_eq!(summary.stopped, Stop::Closed);
    let crawl = summary.crawl.expect("a crawl summary");
    assert_eq!(crawl.stopped_because, CrawlEnd::QueueEmpty, "{crawl:?}");
    assert!(
        lines
            .borrow()
            .iter()
            .any(|l| l.contains("then close the window")),
        "{:?}",
        lines.borrow()
    );
    assert_explored(&app, &out, &base)?;

    app.stop();
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
