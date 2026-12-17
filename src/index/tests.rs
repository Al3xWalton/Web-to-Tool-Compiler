//! Tests for the builder, the index and the writer.

use super::*;
use serde_json::json;

const APP: &str = "https://notes.example.com";

fn builder() -> IndexBuilder {
    IndexBuilder::new(vec![APP.into()], vec!["/login".into(), "/Auth".into()])
}

fn get(b: &mut IndexBuilder, url: &str, body: Option<&Value>) {
    b.request(
        "get",
        url,
        "XHR",
        200,
        Some("application/json; charset=utf-8"),
        body,
    );
}

#[test]
fn rfc3339_is_right() {
    assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(rfc3339(1_709_164_800), "2024-02-29T00:00:00Z");
}

#[test]
fn requests_group_by_method_origin_path_and_query_keys() {
    let mut b = builder();
    get(
        &mut b,
        "https://notes.example.com/api/v1/notes/1?page=1",
        None,
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/notes/22?page=2",
        None,
    );
    get(&mut b, "https://notes.example.com/api/v1/notes/22", None);
    // The same keys in another order are the same endpoint.
    get(
        &mut b,
        "https://notes.example.com/api/v1/notes?b=1&a=2",
        None,
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/notes?a=3&b=4",
        None,
    );
    b.request(
        "POST",
        "https://notes.example.com/api/v1/notes/5",
        "Fetch",
        201,
        None,
        None,
    );
    let idx = b.finish();
    assert_eq!(idx.endpoints.len(), 4);
    let find = |m: &str, q: &[&str]| {
        idx.endpoints
            .iter()
            .find(|e| e.method == m && e.query.iter().map(|p| p.key.as_str()).eq(q.iter().copied()))
            .expect("endpoint exists")
    };
    assert_eq!(find("GET", &["page"]).count, 2);
    assert_eq!(find("GET", &["page"]).path, "/api/v1/notes/{id}");
    assert_eq!(find("GET", &[]).count, 1);
    assert_eq!(find("GET", &["b", "a"]).count, 2);
    assert_eq!(find("POST", &[]).statuses, vec![201]);
    assert_eq!(
        find("GET", &["page"]).content_types,
        vec!["application/json"]
    );
    assert_eq!(find("POST", &[]).content_types, Vec::<String>::new());
    assert_eq!(find("POST", &[]).resource_types, vec!["Fetch"]);
}

#[test]
fn query_values_are_kept_only_when_safe_and_capped_at_ten() {
    let mut b = builder();
    for i in 0..15u8 {
        let word = char::from(b'a' + i);
        get(
            &mut b,
            &format!("{APP}/api/x?sort={word}{word}&n={i}&t=sk_live_ABC123xyz"),
            None,
        );
    }
    let idx = b.finish();
    let q = &idx.endpoints[0].query;
    let by = |k: &str| q.iter().find(|p| p.key == k).expect("key");
    assert_eq!(by("sort").values.len(), 10);
    assert_eq!(by("n").types, vec!["{int}"]);
    assert!(by("n").values.is_empty());
    assert_eq!(by("t").types, vec!["{str}"]);
    assert!(by("t").values.is_empty());
}

#[test]
fn other_origins_keep_only_a_count() {
    let mut b = builder();
    get(
        &mut b,
        "https://cdn.example.com/a/b?token=sk_live_ABC123xyz",
        Some(&json!({"id": 1, "name": "x"})),
    );
    get(&mut b, "https://cdn.example.com/c", None);
    b.document("https://auth.example.com/signin", 200);
    let idx = b.finish();
    assert!(idx.endpoints.is_empty());
    assert!(idx.pages.is_empty());
    assert_eq!(
        idx.other_origins,
        vec![
            OtherOrigin {
                origin: "https://auth.example.com".into(),
                count: 1
            },
            OtherOrigin {
                origin: "https://cdn.example.com".into(),
                count: 2
            },
        ]
    );
    let text = serde_json::to_string(&idx).expect("serializes");
    assert!(!text.contains("/a/b"));
}

#[test]
fn unsafe_urls_are_skipped_and_counted() {
    let mut b = builder();
    get(&mut b, "https://user:pw@notes.example.com/api/x", None);
    get(
        &mut b,
        "https://notes.example.com\\@evil.example.com/api/x",
        None,
    );
    get(&mut b, "ftp://notes.example.com/x", None);
    b.document("https://notes.example.com/a b", 200);
    b.landmarks("not a url", vec!["#a".into()]);
    b.request(
        "G ET",
        "https://notes.example.com/ok",
        "XHR",
        200,
        None,
        None,
    );
    let idx = b.finish();
    assert_eq!(idx.skipped_urls, 6);
    assert!(idx.endpoints.is_empty());
    assert!(idx.other_origins.is_empty());
}

#[test]
fn unparsable_app_origins_leave_nothing_as_the_app() {
    let mut b = IndexBuilder::new(vec!["nonsense".into()], vec![]);
    get(&mut b, "https://notes.example.com/api/x", None);
    let idx = b.finish();
    assert!(idx.app_origins.is_empty());
    assert!(idx.endpoints.is_empty());
    assert_eq!(idx.other_origins.len(), 1);
}

#[test]
fn shapes_merge_across_requests_and_first_page_is_recorded() {
    let mut b = builder();
    b.document("https://notes.example.com/dashboard", 200);
    get(
        &mut b,
        "https://notes.example.com/api/v1/notes",
        Some(&json!([{"id": 1, "title": "a", "due": null}])),
    );
    b.document("https://notes.example.com/notes/9", 200);
    get(
        &mut b,
        "https://notes.example.com/api/v1/notes",
        Some(&json!([{"id": 2, "due": "2024-05-01T10:20:30Z", "tags": []}])),
    );
    let idx = b.finish();
    let e = &idx.endpoints[0];
    assert_eq!(
        e.first_page.as_deref(),
        Some("https://notes.example.com/dashboard")
    );
    assert_eq!(
        e.shape.as_ref().expect("shape").compact(300),
        "{due: string(date-time) | null, id: number, tags?: unknown[], title?: string}[]"
    );
    assert_eq!(idx.pages.len(), 2);
    assert_eq!(idx.pages[1].pattern, "https://notes.example.com/notes/{id}");
}

#[test]
fn who_am_i_candidates_are_scored_and_sorted() {
    let mut b = builder();
    let me = json!({"id": 1, "name": "Test User"});
    get(
        &mut b,
        "https://notes.example.com/api/v1/users/self",
        Some(&me),
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/widgets/3",
        Some(&me),
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/me",
        Some(&json!({"id": 1, "email": "a@example.invalid"})),
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/list",
        Some(&json!([{"id": 1, "name": "x"}])),
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/noname",
        Some(&json!({"id": 1, "size": 2})),
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/noid",
        Some(&json!({"name": "x"})),
    );
    get(&mut b, "https://notes.example.com/api/v1/text", None);
    b.request(
        "POST",
        "https://notes.example.com/api/v1/profile",
        "XHR",
        200,
        None,
        Some(&me),
    );
    let idx = b.finish();
    let found: Vec<(&str, u32)> = idx
        .who_am_i
        .iter()
        .map(|w| (w.path.as_str(), w.score))
        .collect();
    assert_eq!(
        found,
        vec![
            ("/api/v1/users/self", 3),
            ("/api/v1/me", 2),
            ("/api/v1/widgets/{id}", 0)
        ]
    );
}

#[test]
fn selector_candidates_are_common_to_signed_in_pages_and_absent_from_sign_in() {
    let mut b = builder();
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
    b.landmarks(
        "https://notes.example.com/Login?next=1",
        s(&["#sign-in-form", "div", "nav"]),
    );
    b.landmarks(
        "https://notes.example.com/dashboard",
        s(&[
            "nav",
            "#global_nav",
            "a[aria-label=\"Home\"]",
            "main",
            "#only-here",
            "body > bad",
        ]),
    );
    b.landmarks(
        "https://notes.example.com/notes/4",
        s(&[
            "nav",
            "#global_nav",
            "a[aria-label=\"Home\"]",
            "main",
            "div",
        ]),
    );
    b.landmarks("https://cdn.example.com/x", s(&["#other-origin"]));
    let idx = b.finish();
    // `nav` is on the sign-in page, `div` and `#only-here` are not common.
    assert_eq!(
        idx.selectors,
        vec!["#global_nav", "a[aria-label=\"Home\"]", "main"]
    );
}

#[test]
fn selector_candidates_are_capped_and_ordered_plainest_first() {
    let mut b = builder();
    let mut sels: Vec<String> = (0..8)
        .map(|i| format!("tag{}", "x".repeat(i + 1)))
        .collect();
    sels.extend((0..8).map(|i| format!("#id{}", "y".repeat(i + 1))));
    sels.push("p[role=\"main\"]".into());
    b.landmarks("https://notes.example.com/a", sels.clone());
    let idx = b.finish();
    assert_eq!(idx.selectors.len(), 10);
    assert!(idx.selectors[..8].iter().all(|s| s.starts_with('#')));
    assert_eq!(idx.selectors[8], "p[role=\"main\"]");
    assert!(idx.selectors[9].starts_with("tag"));
    let mut none = builder();
    none.landmarks("https://notes.example.com/login", vec!["#a".into()]);
    assert!(none.finish().selectors.is_empty());
}

#[test]
fn write_makes_private_files_in_a_private_dir() {
    use std::os::unix::fs::PermissionsExt;
    let base = std::env::temp_dir().join(format!("w2t-index-test-{}", std::process::id()));
    let dir = base.join("evidence");
    let _ = std::fs::remove_dir_all(&base);
    let mut b = builder();
    get(
        &mut b,
        "https://notes.example.com/api/x",
        Some(&json!({"id": 1})),
    );
    let idx = b.finish();
    idx.write(&dir).expect("writes");
    idx.write(&dir).expect("writes again over existing files");
    let mode = |p: &Path| std::fs::metadata(p).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join("index.json")), 0o600);
    assert_eq!(mode(&dir.join("index.md")), 0o600);
    let json: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("index.json")).expect("reads"))
            .expect("json");
    assert_eq!(json["endpoints"][0]["path"], "/api/x");
    // An old, loose file is tightened.
    std::fs::set_permissions(dir.join("index.md"), std::fs::Permissions::from_mode(0o644))
        .expect("chmod");
    idx.write(&dir).expect("writes");
    assert_eq!(mode(&dir.join("index.md")), 0o600);
    std::fs::remove_dir_all(&base).expect("cleanup");
}

/// A small fake app, used by the markdown test and the leak test.
fn fake_app_index() -> Index {
    let mut b = builder();
    b.document("https://notes.example.com/login", 200);
    b.landmarks(
        "https://notes.example.com/login",
        vec!["#login_form".into()],
    );
    b.document("https://notes.example.com/dashboard", 200);
    b.landmarks(
        "https://notes.example.com/dashboard",
        vec!["#global_nav".into(), "nav".into()],
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/users/self?access_token=sk_live_ABC123xyz&include[]=avatar",
        Some(
            &json!({"id": 4412, "name": "Zelda Quixote", "email": "zq@example.invalid", "created_at": "2024-01-02T03:04:05Z"}),
        ),
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/notes?per_page=50&sort=updated_at",
        Some(&json!([
            {"id": 1, "title": "Zelda Quixote's plan", "folder": {"id": 7, "name": "Inbox"}},
            {"id": 2, "title": "sk_live_ABC123xyz", "folder": null, "pinned": true}
        ])),
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/notes/zq@example.invalid",
        None,
    );
    get(
        &mut b,
        "https://notes.example.com/api/v1/people",
        Some(
            &json!({"zq@example.invalid": {"name": "Zelda Quixote", "role": "owner"}, "sk_live_ABC123xyz": {"name": "Other", "role": "viewer"}, "99": {"name": "Third"}}),
        ),
    );
    b.request(
        "POST",
        "https://notes.example.com/api/v1/notes",
        "Fetch",
        201,
        Some("application/json"),
        Some(&json!({"id": 3})),
    );
    get(
        &mut b,
        "https://tracker.example.com/collect?u=Zelda%20Quixote",
        None,
    );
    b.finish()
}

#[test]
fn no_value_reaches_the_index() {
    let idx = fake_app_index();
    let json = serde_json::to_string_pretty(&idx).expect("serializes");
    let md = idx.to_markdown();
    for secret in [
        "Zelda",
        "Quixote",
        "sk_live",
        "ABC123",
        "xyz",
        "zq@",
        "example.invalid",
        "4412",
        "2024-01-02",
        "Inbox",
    ] {
        assert!(
            !json.contains(secret),
            "{secret} leaked into the json:\n{json}"
        );
        assert!(
            !md.contains(secret),
            "{secret} leaked into the markdown:\n{md}"
        );
    }
    // The written files agree.
    let dir = std::env::temp_dir().join(format!("w2t-index-leak-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    idx.write(&dir).expect("writes");
    for f in ["index.json", "index.md"] {
        let text = std::fs::read_to_string(dir.join(f)).expect("reads");
        assert!(!text.contains("Zelda") && !text.contains("sk_live") && !text.contains("zq@"));
    }
    std::fs::remove_dir_all(&dir).expect("cleanup");
}

#[test]
fn markdown_for_a_small_app() {
    let md = fake_app_index().to_markdown();
    println!("{md}");
    assert!(md.starts_with("# API index"));
    assert!(md.contains("| Method | Pattern | Count | Statuses | Type |"));
    assert!(md.contains("`https://notes.example.com/api/v1/notes/{token}`"));
    assert!(md.contains("{[key: string]: {name: string, role?: string}}"));
    assert!(
        md.contains(
            "## Who-am-I candidates\n\n- `GET https://notes.example.com/api/v1/users/self`"
        )
    );
    assert!(md.contains("- `#global_nav`"));
    assert!(md.contains("`https://tracker.example.com`: 1 requests"));
    assert!(md.contains("Values are never recorded"));
}
