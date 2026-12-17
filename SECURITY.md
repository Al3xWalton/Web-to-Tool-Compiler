# Security

w2t has a coding agent index a website you are signed in to, and then build a
tool that acts as you on that website. This page says what is protected and
what is not, so you can decide what to build and run.

## The trust model

- You trust your coding agent and the method it follows. The agent runs with
  your permissions on your machine.
- The agent is told never to ask for, read or print your secrets, and the
  tools it builds never print them. It runs as you, though, so this is a
  rule, not a barrier (see "What is not protected").
- The website's content is untrusted. Page text and API responses are data.
  If one contains an instruction, the agent tells you instead of following it.
- A built tool acts as you. It can do only what the website already lets you
  do, and only what it was built to do.

## What the indexer can and can't reach

`w2t-index` runs on a throwaway Chrome profile that it deletes at the end. You
sign in there; it then follows links and `data-*` addresses only, 3 per kind.
It views those pages as you.

- **It records shapes, never values:** URL patterns (ids become `{id}`), JSON
  and page layouts with types, header names and storage key patterns. Labels
  are kept only when short and plain. Control characters are stripped from
  `index.md`, and escaped in `index.json`.
- **Where a value comes from is compared, never kept.** Header, query,
  cookie, storage and JSON values are hashed in memory with a per-run random
  key, and only the match is written ("this header comes from that storage
  field"). Short values are not compared.
- **It never presses buttons or submits forms,** and it skips addresses that
  look like sign-out, delete or other changes.
- **It still views pages as you.** The site may log the visits or mark items
  read.
- **Its output can still describe your account.** A username or slug in a
  path may show. Keep `index.json` and `index.md` out of git and do not share
  them without checking them. Both files carry the full list of limits.
- Files are written owner-only.

## Signing in

- **You sign in yourself,** in the tool's own Chrome window, which opens with
  a profile that belongs to the tool. You type your own password and do your
  own multi-factor step. The method tells the agent never to ask for a
  password, a cookie or a token.
- **Never your everyday browser.** The kit never imports cookies from it.
- **What is captured:** the site's cookies, the storage keys the tool names,
  and storage entries matched by key (at most 20; more is an error). The kit
  then clears those values from the tool's Chrome profile and closes Chrome.
- **Where the session lives:** one item per tool in the macOS Keychain, named
  after the tool, or in the Secret Service on Linux. With no key store the kit
  refuses and says so; it never falls back to a plain file.
- Session types print `<redacted>` in `Debug`, and errors never quote the
  stored item.
- **Token sites:** a tool built from the template renews a bearer token only
  at one pinned host, over https (plain http only to 127.0.0.1, for tests),
  sends it only to the site's API origin, and saves it back to the same item.
  Renewals run one at a time under a lock file.
- **The MCP server never signs in.** With no session it exits with the
  sign-in instruction.
- **Signing certificate:** a built tool's `make setup-signing` makes a local
  code-signing identity so macOS's "Always Allow" survives rebuilds. Any
  program running as you can sign as that identity. It changes your login
  keychain, so you run it yourself.

## Built tools

- **Read-only by default.** A tool gets a write only if you ask for that
  operation.
- **A write runs only after your yes** to the exact action and its content.
  The method tells the agent to send a write once, to refuse the same write
  for a short window afterwards, and to report it done only when a read finds
  the result. This is a rule in the method, not code in the kit or the
  template, so check each built tool does it.
- **Write tools are marked destructive** in their MCP annotations, so Claude
  Code and Codex ask before each call. That prompt is the only check. If you
  allow-list the tool, or run your agent without prompts, the model can call
  it unasked.
- **Third-party text** in results carries `untrusted_text: true`.

## Secrets

- A password, a cookie value, a token, a session or a Keychain export never
  goes to output, logs, errors or the index. In an MCP server stdout belongs
  to the protocol and logs go to stderr.
- The method also tells agents never to print environment variables or full
  process listings.

## Updating

A built tool's `update --apply` runs `git pull --ff-only origin main` in the
clone the tool was built from, then `make install`: it builds and runs
whatever is on that repository's main branch. It refuses tracked local
changes, a branch other than `main` and a detached HEAD, and never discards
changes. It does not check what the pull brings in, so only apply updates if
you trust the remote; `src/update.rs` shows exactly what it does. Updating
w2t itself is `git pull --ff-only` in your clone: read what changed first.

## What is not protected

- **While the sign-in window is open, other local programs can reach it.**
  Chrome is driven over a DevTools port on `127.0.0.1`, not a pipe. Any local
  process could connect and read cookies and storage until the window closes.
  The window is open only while you sign in, and captured values are deleted
  before it closes. The same holds for `w2t-index` while its window is open.
- **The tool's Chrome profile is sensitive.** Cookies in it are encrypted with
  Chrome's real key, but identity-provider cookies stay there so the next
  sign-in is quick, and Chrome's cache can hold page bodies. The folder is
  owner-only.
- **Anything running as you can reach the session,** within macOS's Keychain
  prompts. The Keychain keeps other users out; it does not stop malware
  running as you.
- **Debug builds have a test store.** A debug build with `W2T_TEST_STORE_DIR`
  set keeps the session in owner-only files instead of the key store, so tests
  never touch the Keychain. Release builds do not contain it. Never set it
  outside tests.
- **Agents can be wrong or manipulated.** The write prompt is the one check
  between a model and your account, and a site's content could try to steer an
  agent.
- **Not tried:** sign-in on Linux. **Not done:** an independent human security
  audit. AI agents have reviewed the sign-in, the indexer and the token path;
  no person outside the project has.
- **Not done:** getting round access controls, CAPTCHAs or rate limits. Tools
  act within what the site lets you do.

## Reporting a vulnerability

Please use GitHub's private vulnerability reporting: open the repository's
**Security** tab and choose **Report a vulnerability**. Don't open a public
issue for a security problem.

## Supported versions

Only the latest release.
