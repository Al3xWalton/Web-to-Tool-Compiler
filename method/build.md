# Building the tool

Do this after [operations.md](operations.md), in the folder [README.md](README.md) step 1 made. Paths starting `../` are in w2t's `Codebase/`; the rest are in the tool's folder.

## 1. Start from the scaffold

[README.md](README.md) step 1 made the tool's folder. In it:

1. `grep -rn FILL . --exclude-dir=target --exclude-dir=evidence` lists every place that needs the app. Repeat it as you work; it must print nothing at the end.
2. The template ships one example read, `whoami`. Replace it; do not keep it unless the app really has it.

## 2. Write in this order

1. **The client and the session** (`crates/<name>-api/src/lib.rs`, `client.rs`).
   - `DEFAULT_URL` is the app URL you gave `new-tool.sh` (it may have a path); `<NAME>_URL` overrides it. `app_origin()` is its origin. `API_URL` (`None` = the app's origin) is where reads go; `<NAME>_API_URL` overrides it, and with `<NAME>_URL` set the constant is ignored, so a fake app is never bypassed. The CLI and server call `connect()` for the client.
   - `Session` holds the user's display name (`Option`, `None` if the app has no who-am-I read, see below), the cookies and `expires_at`. The expiry belongs in the session so `auth status` can show it. `Session::new` sets `expires_at` to the earliest cookie expiry; cookies with no expiry (browser-session cookies) leave it `None`, and `auth status` says the end is not known. That is the default: only if the app's sessions have a fixed length, set it to login time plus that length.
   - **Who is signed in.** `auth login` calls the `whoami` read and stores the name, and `auth status` shows it. Point `whoami` at the app's who-am-I read from the investigation. If there is none (an app that shows the name only in HTML pages has none: do not scrape a page just for the name), six places change, and `auth status` then shows no user:
     - the CLI's `auth login`: drop the `whoami` call, save `Session::new(None, ..)`, print "Signed in." with no name instead of `signed_in_line`;
     - `whoami` out of `READ_TOOLS` and the server, and the `Whoami` re-export in the api `lib.rs`;
     - the MCP `auth_status` description: "Report whether a <name> session is saved and when it expires. Call first in a long job.";
     - the guide's `auth_status` line: "whether a sign-in is saved, and when it runs out. Call it first in a long job.";
     - `startup.rs`: seed `None` in `seed`, and the last assertion (the instructions have no "Signed in as" line).
   - Cookies reach the app only through `w2t_kit::session::cookie_header`, as in `Client::get`. Reads take an `Auth` (`session.auth()`): the cookies, or a bearer token. No error, log line or test output holds a cookie value.
   - `Client` sends `User-Agent: <name>/<version>` and `Accept: application/json` on every request; without a User-Agent some apps' edges answer 403. `Client::get` maps failures to `w2t_kit::error::Error`: 401 and any 3xx redirect (none is followed) are `SessionExpired`; **403 is `Refused` (class `refused`), not an expired session**, with a reason built from facts only (status, content type, `server`, a short error word or the page title); a 404 on an id is `Input`, anything else is `Http`, a changed shape is `Decode`. On 429 or 503 it waits (`Retry-After`, at most 30 s, else 2 s then 4 s) and tries up to 3 times, then says the app is busy.
   - **HTML reads:** `Client::get_html(path, auth)` is `get` for a page: it sends `Accept: text/html` and returns the body as a `String` (at most 5 MB), with the same User-Agent, status mapping and retry. See "HTML reads" below.
   - **Lists:** `get` reads one JSON value; `get_list` follows `Link: rel="next"` on the same origin only, and fails loudly at 50 pages (`Http`: narrow the request).
2. **The sign-in spec** (`login.rs`, function `sign_in`). Fill in the sign-in page, the paths that mean "still signing in", and the selector from the index's candidates ([investigate.md](investigate.md) step 2) that exists only once signed in. The one check is `page_past_sign_in`: the page is on the app's host, off those paths, and the selector matches. No cookie names are needed: the kit copies every cookie Chrome would send to `Capture.cookie_urls`.
   - **`cookie_urls`:** the app's base URL, plus any other origin the index showed the reads use, so the URLs cover only the tool's own cookies. Everything sent to them is captured, then deleted from the profile.
   - **`storage`:** only local or session storage keys (`StorageKey::local` or `StorageKey::session`) the reads use.
   - The unit test in `login.rs` checks the spec. See `../examples/demo_shared/login.rs`.
   - **Token apps** (the index shows a header's value from storage `…-accesstoken-…`; [investigate.md](investigate.md)) take the bearer path below instead of cookies.
3. **The reads, each with fixture tests.** One `Client` method per read, calling `get`. See `notes` and `note` in `../examples/demo_shared/api.rs`. Test them as [test.md](test.md) says.
   - **JSON quirks.** Some apps send XML-style JSON: a list field that is one object, an array or `""` when empty; `""` for null; blank rows. When a real read shows such a shape, use `json::one_or_many` and `json::empty_as_none` (`crates/<name>-api/src/json.rs`) with `#[serde(default, deserialize_with = "...")]`, and add a fixture test with a blank row. In a real test, a blank row silently dropped every room until a fixture caught it.
   - A read whose row says "shape from the real run" ([operations.md](operations.md)) has no types yet. Build it returning the raw JSON (`serde_json::Value`), marked `// FILL: shape from the real run`, and give it its types at the real run ([test.md](test.md) step 4). Until then it is not finished, and the gate alone does not show that.
4. **The CLI commands** (`crates/<name>-cli/src/main.rs`) and **the MCP tools** (`crates/<name>-mcp/src/main.rs`). One of each per read, with the names from [operations.md](operations.md). Update `guide.md`.
   - Guide text: what a result means goes next to the tool that returns it in `guide.md`, not under "When something fails".
   - A tool with arguments needs an args struct that starts with `use rmcp::schemars;` and derives `schemars::JsonSchema`. The commented example is in the template's MCP `main.rs`; `NoteArgs` in `../examples/demo-mcp.rs` is a working one.
   - The tool's own command tests go in `crates/<name>-cli/tests/cli.rs`, against a fake app ([test.md](test.md)).

Do not touch `auth`, `update`, `usage` or `mcp` in the CLI, or `auth_status`, `update` and `usage` in the server, except to add a `READ_TOOLS` entry, pass the session's expiry or make the no-who-am-I changes above. The template is for a tool with no remote: `UPDATE.md`, `UPDATE_STEPS` and the guide's `update` line already say so ([handover.md](handover.md) has the form for a remote).

**What the index cannot show:** response headers (paging links), body prefixes, value formats such as dates and id kinds, and header values. Confirm each in the real run ([test.md](test.md)). 

### Token apps

The template's `token.rs` (always compiled and tested) and the bearer path of `Client` do the work. A cookie app never calls them and leaves the `TOKEN APP` comments alone (they are not `FILL`s). A token app resolves each one (`grep -rn "TOKEN APP" crates`):
- **`login.rs`:** use the commented alternative. `SignedIn::storage_match` on the access entry (no selector), and `Capture.storage_matches` for the access and refresh entries, from the index's "Browser storage" keys (`StorageMatch::session` or `local`, on the app's **origin**, with the key's fixed parts, such as `-accesstoken-`).
- **`session_from_capture`** (`lib.rs`): the commented `TokenLayout` (the two matches, the `secret` and expiry field names from the storage layouts, `refresh_lifetime_secs` if the entry has no end) and `Session::with_token`.
- **A who-am-I name from the account entry.** If the index shows an account entry holding a name (`…-login.example.com-{tenant}`) and its token entries share its prefix, match it apart with `excluding`, on the right area, and add that match to `Capture.storage_matches` so it is captured:
  ```rust
  // Check the area (local or session) in the index's Browser storage; do not assume it.
  let account = StorageMatch::local(&origin, &["-login.example.com-"])
      .excluding(&["-accesstoken-", "-refreshtoken-", "-idtoken-"]);
  let user = storage_field(captured, &account, "name"); // the field from the layout
  ```
- **`refresh_spec`** (`lib.rs`): the settings URL, the dotted paths of the authority and the client id (the index's value sources), the scope, and the app's origin for `Origin`. Never type a client id in code. The identity provider's host is the one thing that **is** typed: `TOKEN_HOST` in `lib.rs`, from the token endpoint the index saw. `refresh` refuses any other host before it sends the refresh token, so the settings only fill the tenant path.
- **`connect()`:** a `SettingHeader` for each header whose source is JSON (`x-gateway-key`), its URL on the app's origin. Read once, at run time.
- **The API's origin.** If it is not the app's, set `API_URL`. The bearer token and setting headers go only to the API origin, and the settings are read only from the app origin; the client refuses any other URL before sending. `cookie_urls` is not needed.
- **Reads are unchanged:** they take `session.auth()`. The CLI and server load the session with `load_session`, which renews the access token when under 5 minutes remain and **saves the session back**: a rotated refresh token is the only valid one. The load, renewal and save run under a lock file (`session.lock`), so the CLI and the server never spend one refresh token twice. A save that fails is tried once more, then reported as a sign-in problem.
- **Never log, print or put a token in an error, a fixture or a test name.** `TokenSession` and `Auth` hide theirs in `Debug`; keep it that way.

## 3. Patterns every tool follows

- **One tool list.** `READ_TOOLS` in `lib.rs` holds every MCP tool name. `mcp_tools()` turns it into what `mcp install` prints, and a test checks that the server serves exactly those names (the template's `crates/<name>-mcp/tests/startup.rs`; `../tests/e2e.rs` for `demo`). A tool added in only one place fails that test.
- **MCP results are a `CallToolResult`.** Each `#[tool(...)]` has `annotations(read_only_hint = true, destructive_hint = false, open_world_hint = true)` and `output_schema = schema_for_output::<T>()`, and returns `untrusted(&value)` for third-party text, `success(&value)` otherwise, and `failure(TOOL, &e)` on error, all from `w2t_kit::mcp`. Do not return `Json<T>` or `Err(ErrorData)`: they cannot mark text untrusted or carry `class`, `reason` and `next`. See `notes` in `../examples/demo-mcp.rs`. A test checks every tool's annotations equal `read_only_annotations()`.
- **CLI output** goes through `print_untrusted` for third-party text and `print_result` otherwise, and every failure through `report_failure`. Results go to stdout; progress and warnings go to stderr with `cli::progress`. `--json` stays clean.
- **HTML reads.** For a read whose row names a page and selectors:
  - fetch with `get_html`; add `scraper` to the api crate only when a read is HTML, at the version w2t's own `Cargo.toml` uses (`0.29`, `default-features = false`), and parse with `scraper::Html` and `Selector`;
  - select with the layout's selectors, and take field names from the headers and row labels;
  - parse `{number}` and `{date}` cells into typed fields. A cell that does not parse is `Error::Decode`, naming the column, never a silent zero or an empty field;
  - a page whose table or list is missing (the selector matches nothing, or the column count is wrong) is a decode error ("the page changed"), never empty data;
  - the page text is third-party text: mark results that carry it untrusted;
  - **a user's own token in a path** (`/section/{token}/`, seen once, no A/B/C): the token comes from a page layout's `addresses` ([investigate.md](investigate.md)). Fetch that page with `get_html` and read the attribute with `scraper` at run time. Keep only values that start with the pattern's fixed prefix, and check the token's characters (letters, digits, `-`, `_`) before it goes in a path. Never debug-print a page to find it; if no layout lists it, stop and report an indexer gap;
  - fixtures are small HTML files written from the layout with made-up values ([test.md](test.md)).
- **stdout belongs to MCP.** In `<name>-mcp`, never `println!`. Log to stderr.
- **The session lock.** Each tool that uses the session holds `self.session_calls.lock().await` for its whole run, so two calls never spend one refresh token.
- **`check_start`.** `main` in the server calls `check_start(&store, TOOL, false)` before serving, so with no session it exits before the handshake with the login instruction. Pass `true` only if the tool keeps a saved copy to answer from, and then every result says it is stale. The server never signs in and makes no network call before the handshake.
- **The expiry.** `auth status` gets `session.expires_at` (`cli::auth_status(&mut out, json, TOOL, &store, expires_at)`). `../examples/demo.rs` passes `None`; a real tool does not.
- **The version.** `crates/<name>-cli/build.rs` and `crates/<name>-mcp/build.rs` call `w2t_kit::build::stamp()`, and `w2t_kit::build_info!()` gives `--version` the commit.

## 4. The gate

Run it after every change and before every commit, in the tool's folder:

```
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
```

`make test` checks the same without rewriting files. Fix every warning. The first successful build writes `Cargo.lock`. After the scaffold commit ([README.md](README.md) step 1), commit it at once, alone, as `build(lock): Add Cargo.lock`, because `make install` builds with `--locked`.

## 5. Commits

Commit only when the user wants commits in this folder. The commit rules are the founder's:

- Title `type(scope): Summary`. Types: `feat`, `fix`, `refactor`, `perf`, `docs`, `test`, `build`, `ci`, `chore`, `style`, `ops`, `revert`.
- Then a blank line, a clarification line under 50 characters, a blank line, at most 4 detail lines under 250 characters in total, a blank line, and one `+`, `?` or `-` bullet per change. No footer.
- One purpose per commit. A dependency change is one `build(deps)` commit holding `Cargo.toml` and `Cargo.lock` together; the code that uses it is its own commit.
  ```
  build(deps): Add scraper for HTML reads

  Needed by the notes page parser

  The page is HTML, not JSON, so it is parsed.

  + scraper 0.29 in the api crate
  + Cargo.lock updated
  ```
- No `Co-Authored-By` and no AI credit. Commit as the repo's configured author.
- Stage files by name: `git add <file>`. Only the first scaffold commit ([README.md](README.md) step 1) may use `git add -A`. Check `git status --short`, then `git diff --cached --name-only`. Nothing from `target/`, `evidence/`, `.claude/` or `CLAUDE.md` may appear, and no screenshot or real response.
- Never rewrite history, `git reset --hard`, or revert the user's changes.
