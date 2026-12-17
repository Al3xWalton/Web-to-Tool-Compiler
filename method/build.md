# Building the tool

Do this after [operations.md](operations.md). Paths starting `../` are in w2t's `Codebase/`; the rest are in the new tool's folder.

## 1. Scaffold

From w2t's `Codebase/`:

```
method/new-tool.sh <target-dir> <name> "<App>" <base-url> ["<owner>"]
```

- `<target-dir>` must not exist, and must not be inside `Codebase/`.
- `<name>` is the tool's name, which the user chose: `^[a-z][a-z0-9-]*$`.
- `"<App>"` is the app's display name. `<base-url>` starts with `http://` or `https://`.
- `"<owner>"` is the author. It defaults to `git config user.name`.
- No value may contain `"`, `\` or `|`.

The tool's workspace depends on the kit by absolute path (`w2t-kit` in its `Cargo.toml`). Then:

1. `cd <target-dir> && grep -rn FILL .` lists every place that needs the app. Repeat it as you work; it must print nothing at the end.
2. Ask the user before `git init` or adding a remote. If they want a repo, check `git config user.name` and `user.email` are theirs.

The template ships one example read, `whoami`. Replace it; do not keep it unless the app really has it.

## 2. Write in this order

1. **The client and the session** (`crates/<name>-api/src/lib.rs`, `client.rs`).
   - Set `DEFAULT_URL` and `COOKIE_NAME`. The base URL can be overridden with `<NAME>_URL`.
   - `Session` holds the user's display name, the cookies and `expires_at`. The expiry belongs in the session so `auth status` can show it. If the app's sessions have a fixed length but use browser-session cookies, set `expires_at` to login time plus that length.
   - Cookies reach the app only through `w2t_kit::session::cookie_header`, as in `Client::get`. No error, log line or test output holds a cookie value.
   - Map the app's failures to `w2t_kit::error::Error`: 401/403 or a redirect to sign-in is `SessionExpired`, a 404 on an id is `Input`, anything else is `Http`, a changed shape is `Decode`.
2. **The sign-in spec** (`login.rs`, function `sign_in`). Fill in the sign-in page, the paths that mean "still signing in", a CSS selector (or `cookies_present`, or `storage_key` with `StorageKey::local` or `StorageKey::session`) that exists only once signed in, and `Capture`: the cookie URLs and storage keys the app's API needs. Capture only what the reads use. Take them from the investigation. The kit owns the window; the unit test in `login.rs` checks the spec. See `../examples/demo_shared/login.rs`.
3. **The reads, each with fixture tests.** One `Client` method per read, calling `get`. See `notes` and `note` in `../examples/demo_shared/api.rs`. Test them as [test.md](test.md) says.
4. **The CLI commands** (`crates/<name>-cli/src/main.rs`) and **the MCP tools** (`crates/<name>-mcp/src/main.rs`). One of each per read, with the names from [operations.md](operations.md). Update `guide.md`.

Do not touch `auth`, `update`, `usage` or `mcp` in the CLI, or `auth_status`, `update` and `usage` in the server, except to add a `READ_TOOLS` entry or pass the session's expiry.

## 3. Patterns every tool follows

- **One tool list.** `READ_TOOLS` in `lib.rs` holds every MCP tool name. `mcp_tools()` turns it into what `mcp install` prints, and a test checks that the server serves exactly those names (the template's `crates/<name>-mcp/tests/startup.rs`; `../tests/e2e.rs` for `demo`). A tool added in only one place fails that test.
- **MCP results are a `CallToolResult`.** Each `#[tool(...)]` has `annotations(read_only_hint = true, destructive_hint = false, open_world_hint = true)` and `output_schema = schema_for_output::<T>()`, and returns `untrusted(&value)` for third-party text, `success(&value)` otherwise, and `failure(TOOL, &e)` on error, all from `w2t_kit::mcp`. Do not return `Json<T>` or `Err(ErrorData)`: they cannot mark text untrusted or carry `class`, `reason` and `next`. See `notes` in `../examples/demo-mcp.rs`. A test checks every tool's annotations equal `read_only_annotations()`.
- **CLI output** goes through `print_untrusted` for third-party text and `print_result` otherwise, and every failure through `report_failure`. Results go to stdout; progress and warnings go to stderr with `cli::progress`. `--json` stays clean.
- **stdout belongs to MCP.** In `<name>-mcp`, never `println!`. Log to stderr.
- **The session lock.** Each tool that uses the session holds `self.session_calls.lock().await` for its whole run, so two calls never spend one refresh token.
- **`check_start`.** `main` in the server calls `check_start(&store, TOOL, false)` before serving, so with no session it exits before the handshake with the login instruction. Pass `true` only if the tool keeps a saved copy to answer from, and then every result says it is stale. The server never signs in and makes no network call before the handshake.
- **The expiry.** `auth status` gets `session.expires_at` (`cli::auth_status(&mut out, json, TOOL, &store, expires_at)`). `../examples/demo.rs` passes `None`; a real tool does not.
- **The version.** `crates/<name>-cli/build.rs` and `crates/<name>-mcp/build.rs` call `w2t_kit::build::stamp()`, and `w2t_kit::build_info!()` gives `--version` the commit.
- **Fast start.** No network call before the MCP handshake. Each read answers well inside 30 seconds; the client timeout is 20.

## 4. The gate

Run it after every change and before every commit, in the tool's folder:

```
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
```

`make test` checks the same without rewriting files. Fix every warning. The first successful build writes `Cargo.lock`; commit it, because `make install` builds with `--locked`.

## 5. Commits

Commit only when the user wants commits in this folder. The commit rules are the founder's:

- Title `type(scope): Summary`. Types: `feat`, `fix`, `refactor`, `perf`, `docs`, `test`, `build`, `ci`, `chore`, `style`, `ops`, `revert`.
- Then a blank line, a clarification line under 50 characters, a blank line, at most 4 detail lines under 250 characters in total, a blank line, and one `+`, `?` or `-` bullet per change. No footer.
- One purpose per commit. A `Cargo.lock` change is its own `build(...)` commit.
- No `Co-Authored-By` and no AI credit, in messages or code. Commit as the repo's configured author.
- Stage files by name: `git add <file>`, never `git add -A`. Check `git status --short`, then `git diff --cached --name-only`. Nothing from `target/`, `evidence/`, `.claude/` or `CLAUDE.md` may appear, and no REA output, screenshot or real response.
- Never rewrite history, `git reset --hard`, or revert the user's changes.
