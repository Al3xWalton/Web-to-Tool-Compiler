# Testing, then running for real

Do this after [build.md](build.md). First the tests, which touch no real account. Then the real run, which does.

## 1. Unit tests with fixtures

- **Record fixtures from the investigation,** one per read, in `crates/<name>-api/tests/fixtures/`. Copy the shape of the real answer, then replace every real name, id, email, number and token with invented values. Never commit live account data. Keep the unscrubbed original in `evidence/`, outside git.
- **Serve them from a local fake app.** The template's `test_support.rs` has an `app(answer)` helper that serves raw replies on `127.0.0.1`, with `json(..)` and `reply(..)` to build them. Pass `json` an `include_str!("../tests/fixtures/<file>.json")`.
- **An HTML read's fixture** is a small `.html` file written from the layout (the selectors, header and row labels, cell kinds) with made-up values, never a saved page. Add one with its table missing, and one with a cell that does not parse: both must give `decode`.
- **Per read, test:** the good answer decodes (use the two learning inputs and the checking input from `evidence/operations.md`); 401 gives `session_expired` and 403 gives `refused`; a 404 gives `input`; a body of the wrong shape gives `decode`; no error text holds a cookie value. The template's tests show each.
- **Test the untrusted text.** Add a fixture whose text reads like an instruction, as note 2 does in `../tests/support/fake_app.rs`, and check the result is marked `untrusted_text: true`.
- **A token app also tests** (the template has each; keep them passing, and adapt to the app): a renewal sends the grant and keeps the new tokens; a rotated refresh token is kept, and the old one stays when none comes; `invalid_grant` is `session_expired`; no token or key appears in an error or in `Debug`; `needs_refresh` at 5 minutes; a plain-http token endpoint, or one on any host but `TOKEN_HOST`, is refused before anything is sent; two renewals at once make one grant; a path such as `@evil.com/x` or `//evil.com/x`, and a plain-http base, are refused; a bearer read sends `Authorization` and the settings header, and no cookie, only to the API origin (never the app's); settings are read only from the app's origin; an app URL or API base with a path works; the session is read from captured storage through the app's `TokenLayout`.
- **Test the sign-in spec** as `login.rs` does: the start URL, the checks and the capture. The real Chrome window is not tested here.

## 2. Server tests

- The template's `crates/<name>-mcp/tests/startup.rs` checks two things. With no session the server exits before the handshake: empty stdout, `<name> auth login` on stderr. With a seeded session it serves exactly `READ_TOOLS`, each with `read_only_annotations()` and an output schema, and the guide as instructions. Keep both passing.
- Add a test that calls each tool through a real MCP client, against a fake app, as `../tests/e2e.rs` does for `demo`. `startup.rs` has the helpers: `seed(dir)`, `connect(dir, &store, extra_env)` and `call(&client, "tool", json!({..}))`, and `usage_returns_the_guide_through_a_real_client` is the example. Cover one good call, one bad input and one lapsed session per tool. The fake app is the tool's own, small and std only:
  - a `TcpListener` on `127.0.0.1:0` (the OS picks the port), one thread per connection, every answer closing the connection;
  - the observed routes, with made-up bodies of the observed shapes;
  - a 401 (or the app's observed sign-in redirect) when the request lacks the test cookie, and a 404 for an unknown id;
  - no network beyond loopback.

  Model it on w2t's `../tests/support/fake_app.rs`, but do not copy its routes. Put it in `crates/<name>-cli/tests/support/fake_app.rs` (a subfolder, so cargo does not build it as a test of its own). Pull it in with `#[path = "support/fake_app.rs"] mod fake_app;` from `crates/<name>-cli/tests/cli.rs`, and with `#[path = "../../<name>-cli/tests/support/fake_app.rs"]` from the server's tests.
- Add the same for the CLI in `crates/<name>-cli/tests/cli.rs`: run each command with `--json` against the fake app, and check the output, as the `cli_*` tests in `../tests/e2e.rs` do.

## 3. The test store

A debug build keeps the session in 0600 files in an owner-only folder instead of the Keychain when `W2T_TEST_STORE_DIR` is set. Release builds, which `make install` makes, do not contain it.

- Seed it in a test with `SessionStore::test_store(TOOL, &dir)`, and give the child process both `W2T_TEST_STORE_DIR` and `W2T_KEYCHAIN_ACCOUNT` (`store.account()`) with `Command::env`, as the seeded test in `startup.rs` does. `dir` must exist with mode 0700.
- Use it in tests only. Never `export` it, put it in a shell profile, the Makefile or a script, and never set it for a real run. Seed only invented cookies.

## 4. Run each command for real

This uses the user's real account and Keychain. Ask first, and say what you will run.

1. **The user installs.** Ask them to run `make setup-signing` (once) and `make install`. They may click "Always Allow" when macOS asks, and macOS may ask again after each `make install`. A read that hangs with no output is usually that dialog waiting: ask the user to answer it (Always Allow), and do not retry in a loop. Check `<name> --version` shows a commit.
2. **The user signs in.** You may run `<name> auth login` yourself, after telling the user a Chrome window is about to open and they should sign in there. It waits up to 5 minutes (`--timeout <seconds>`). You never see what they type. If it times out, the signed-in selector may never match: revisit it ([investigate.md](investigate.md), step 2) before a second try. Otherwise report the error text and its `next`, once.
3. **Check the session.** Run `<name> auth status` and `<name> auth status --json`. It must say when the session ends, or that the end is not known (browser-session cookies). For a token app it shows when renewal ends.
4. **Run every read once** with `--json`, using inputs from a list call, and see only counts:
   ```
   <name> --json <read> 2>/dev/null | python3 -I -c 'import json,sys; d=json.load(sys.stdin); print({k: len(v) if isinstance(v, list) else type(v).__name__ for k, v in d.items()})'
   ```
   For a failure print only `class` and `reason` (`d.get("class"), d.get("reason")`). Never print a read's output, never redirect stderr into what you read (`2>&1`), and never add debug output that prints a page or a response. Report counts and pass or fail, not the user's data. On a failed read, take the client's one-line reason (status, server, title) before changing code. A read built returning raw JSON ([build.md](build.md)) gets its shape here: call it once, write its types, fixtures and guide text from what came back (invented values only, as in step 1), and only then finish the gate. Then run one with a bad input and check the failure has a `class`, a `reason` and a `next`.
   - **Value formats, by mask only.** To learn a format (a date style, whether a weekday number starts at 0 or 1) without seeing values, print at most 5 masks of one chosen JSON field: digits become `9`, letters `a`, other characters stay, cut to 40 characters. `2026-12-17T10:30` gives `9999-99-99a99:99`:
     ```
     <name> --json <read> 2>/dev/null | python3 -I -c 'import json,re,sys; d=json.load(sys.stdin)
     def walk(x,k):
         if isinstance(x,dict):
             for n,v in x.items(): yield from walk(v,k)
             if k in x: yield x[k]
         elif isinstance(x,list):
             for i in x: yield from walk(i,k)
     m=lambda v: re.sub(r"[A-Za-z]","a",re.sub(r"[0-9]","9",str(v)))[:40]
     print(sorted({m(v) for v in walk(d,"<field>")})[:5])'
     ```
     It is the sanctioned way to learn a format. Never print a mask for a free-text field (names, titles, messages): a mask of those is still their shape.
   - **Token app, renewal:** a read made more than an hour after sign-in proves the access token was renewed and saved. Do not wait for it unless the user agrees; if the run cannot wait, report renewal as "covered by tests only" and say so.
5. **Check each result:**
   - an HTML read is confirmed by counts only: rows, columns, and how many cells parsed or failed. Never print the values;
   - the fields match the app. Ask the user to compare one item with what the app shows them;
   - third-party text results carry `untrusted_text: true`;
   - no cookie, token or session appears in any output;
   - the command ends in about 20 seconds or less.
6. **Treat the output as account data.** Keep it out of git and out of fixtures. Do not log the user out; if you need to test a lapsed session, ask first.

## 5. Call each MCP tool once

Calling the tools from Claude Code or Codex needs the user's yes to run the server.

- **Claude Code, without registering:** write a file outside git, for example `evidence/mcp.json`, that holds only a path:
  ```json
  {"mcpServers": {"<name>": {"command": "<absolute path to <name>-mcp>", "args": []}}}
  ```
  Ask the user to start a session with `claude --strict-mcp-config --mcp-config evidence/mcp.json` and say: "Call every tool of the `<name>` server once and show me the results." `--mcp-config` loads the server for that session only and writes no config. Claude Code asks the user before each tool call; that is their yes. macOS may ask to allow `<name>-mcp` Keychain access.
- **Codex, and Claude Code if the flag fails:** `<name> mcp install --client codex` (or `claude`) prints the registration. It is the user's call to run it. If they decline, report these tools as not run.
- **What to check:** `tools/list` shows exactly `READ_TOOLS`; `auth_status` says signed in; `usage` returns the guide; every read returns structured results; third-party text is marked `untrusted_text: true`; a bad input returns an error with `next`; with the session removed the server exits with `<name> auth login` on stderr (the tests cover this, and do not run it against the user's real session).

## 6. Report what was and was not run

For the final report ([handover.md](handover.md)), list every CLI command and MCP tool with one of: run for real and what you checked; covered by tests only; not run, and why. Do not write "works" for anything in the last two groups. Also list the paths not exercised: Codex, Linux, an expired session, writes.
