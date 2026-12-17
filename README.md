# Web-to-Tool-Compiler

A method a coding agent follows to build a dedicated command-line tool and MCP
server for one website you sign in to: the Web-to-Tool Compiler, `w2t`. A
tool it builds gives you a `<name>` command and `<name>-mcp`, an MCP server
with the same tools, so an agent can answer questions like `what is on my
account page?` from the real site. Built tools only read, unless you ask for
a specific write, and the method tells the agent to run a write only after you
say yes to that exact action (your agent's prompt is the check). See
[SECURITY.md](SECURITY.md) for what is and isn't protected.

**Build a tool with an agent.** Paste this into Claude Code, Codex or Cursor,
with the website you want a tool for:

```
Build a command-line tool and MCP server for <website> by following https://github.com/Al3xWalton/Web-to-Tool-Compiler/blob/main/method/README.md
```

## Use at your own risk

This is provided **as is, without warranty of any kind**. By using it you
accept that:

- **It acts on websites you sign in to, as you.** A tool it builds can do
  whatever the site lets your account do, within what you asked it to be
  built to do. Check what you ask an agent to build.
- You are responsible for following the terms and policies of every website
  you use it with. Some sites forbid automated access.
- It is for your own accounts and your own use.
- **You use it entirely at your own risk.** The author takes no
  responsibility for how it is used, or for any consequence of using it,
  including action taken by a website or any other party.

## Requirements

- macOS
- [`rust`](https://www.rust-lang.org/tools/install) (the repository pins its
  toolchain in `rust-toolchain.toml`, and `rustup` fetches it)
- Google Chrome (for sign-in)
- `git`
- a coding agent: Claude Code, Codex or Cursor (only to build a tool by
  following the method)

On Linux the kit is built and tested in CI, but sign-in has not been tried
there. Windows is not supported.

## To use

Clone this repository

```bash
git clone https://github.com/Al3xWalton/Web-to-Tool-Compiler && cd ./Web-to-Tool-Compiler
```

Index a website yourself: Chrome opens, you sign in, and `w2t-index` follows
the site's links by itself and writes `index.json` and `index.md` into the
folder, recording the shapes of what the site returns, never the values

```bash
cargo run --release --bin w2t-index -- https://app.example.com --out ./index
```

Start a tool by hand: copy the template into a new folder, named `demo` here
for the site "Demo" (the folder must not exist yet)

```bash
method/new-tool.sh ../demo demo "Demo" https://app.example.com
```

Or let an agent do all of it: paste the sentence above, then sign in when
Chrome opens. The agent follows [method/README.md](method/README.md), which
leads through [investigate](method/investigate.md),
[operations](method/operations.md), [build](method/build.md),
[test](method/test.md) and [handover](method/handover.md).

## Commands

- `w2t-index <URL> --out <DIR>`: open a visible Chrome on the site at `<URL>`
  and write `index.json` and `index.md` into `<DIR>`. You sign in; it then
  explores the site by itself. It follows links only, 3 per kind of page: it
  never presses buttons or submits forms. Opening a page counts as viewing it,
  so the site may log the visit or mark items read.
  - `--sign-in-path <PATH>`: a path prefix of a sign-in page (repeatable;
    `/login` by default). Paths with a segment such as `login`, `sso`, `saml`,
    `oauth` or `auth` count anyway.
  - `--minutes <N>`: stop on its own after `N` minutes (30 by default, 1 to
    240).
  - `--sign-in-minutes <N>`: give up if no signed-in page is seen within `N`
    minutes (10 by default, at most `--minutes`).
  - `--max-pages <N>`: explore at most `N` pages (150 by default, 1 to 500).
  - `--no-crawl`: don't explore; you browse the site yourself, then close the
    window.
  - `--keep-open`: after exploring, keep the window open so you can click what
    sits behind buttons; close it to finish. Not with `--no-crawl`.
  - `--origin <ORIGIN>`: ignored, and kept so old commands still run.
  - `--version`
- `method/new-tool.sh <target-dir> <name> "<App>" <app-url> ["<owner>"]`: copy
  `method/templates/tool/` to a new folder, fill in the names and run
  `git init` there (no remote, no commit). `<name>` matches
  `^[a-z][a-z0-9-]*$`. `<owner>` defaults to `git config user.name` (the
  script stops if neither is set).
- `--help`: see every option (`cargo run --release --bin w2t-index -- --help`).

## What it has been tried on

It has been tried on three real websites, none of them named here: two that
sign in with cookies and one with tokens that renew. On the second and third,
a fresh agent built a working tool from the method while the person only
signed in. The first was built while the method was still being fixed.

Not yet seen:

- token renewal on a real session more than an hour old;
- sign-in on Linux;
- the method followed by Codex or Cursor.

It is for websites only. The indexer never presses buttons or submits forms,
so anything reachable only through a script or a form is missed, and the agent
says so. The index lists only what was visited.

## Notes

- **Provided as is.** Websites change without notice, and a tool built from
  this can stop working when its site does. There is no warranty: see
  `LICENSE-MIT` and `LICENSE-APACHE`.
- Not affiliated with or endorsed by any website it is used with.
- To report a security problem, see [SECURITY.md](SECURITY.md).
- MIT OR Apache-2.0, at your option. See `LICENSE-MIT` and `LICENSE-APACHE`.
