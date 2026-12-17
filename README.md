# Web-to-Tool Compiler

A method and a Rust kit with which a coding agent builds a dedicated
command-line tool and MCP server for one website you sign in to. A tool it
builds gives you a `<name>` command and `<name>-mcp`, an MCP server with the
same tools, so an agent can answer questions like `what is on my account
page?` or `which of my items are due this week?` from the real site.
Built tools only read, unless you ask for a specific write: the method tells
the agent to run a write only after you say yes to that exact action. See
[SECURITY.md](SECURITY.md) for what is and isn't protected.

**Set it up with an agent.** Paste this into Claude Code, Codex or Cursor:

```
Download and set up the Web-to-Tool Compiler (w2t) by following https://github.com/Al3xWalton/Web-to-Tool-Compiler/blob/main/SETUP.md, then build a tool for the website I name.
```

**Update it with an agent.** Paste this to get the newest version:

```
Update the Web-to-Tool Compiler (w2t) to the newest version by following https://github.com/Al3xWalton/Web-to-Tool-Compiler/blob/main/UPDATE.md
```

w2t has no `update` command of its own. To update it by hand, run
`git pull --ff-only` in your clone, then rebuild the indexer. A tool you have
already built picks up a newer kit only when it is rebuilt.

## Use at your own risk

This tool is provided **as is, without warranty of any kind**.
By using it you accept that:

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

## To install

Clone this repository

```bash
git clone https://github.com/Al3xWalton/Web-to-Tool-Compiler && cd ./Web-to-Tool-Compiler
```

Build the indexer, then check it runs

```bash
cargo build --release --bin w2t-index
./target/release/w2t-index --version
```

Index a website yourself: Chrome opens, you sign in, and `w2t-index` follows
the site's links by itself and writes `index.json` and `index.md` into the
folder, recording the shapes of what the site returns, never the values

```bash
./target/release/w2t-index https://app.example.com --out ./index
```

Start a tool by hand: copy the template into a new folder, named `demo` here
for the site "Demo" (the folder must not exist yet)

```bash
method/new-tool.sh ../demo demo "Demo" https://app.example.com
```

Or let an agent do it all: paste the set-up sentence above, then sign in when
Chrome opens.

## Commands

`w2t-index` only follows links: it never presses buttons or submits forms.
Opening a page counts as viewing it, so the site may log the visit or mark
items read.

- `w2t-index <URL> --out <DIR>`: open a visible Chrome on the site at `<URL>`
  and write `index.json` and `index.md` into `<DIR>`. You sign in; it then
  explores the site by itself, following links, 3 per kind of page.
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
- `method/new-tool.sh <target-dir> <name> "<App>" <app-url> ["<owner>"]`: copy
  `method/templates/tool/` to a new folder, fill in the names and run
  `git init` there (no remote, no commit). `<name>` matches
  `^[a-z][a-z0-9-]*$`. `<owner>` defaults to `git config user.name` (the
  script stops if neither is set).
- `--version`: print the version of `w2t-index`.
- `--help`: see every option (`./target/release/w2t-index --help`).

## How it works

An agent follows [method/README.md](method/README.md), which leads through
five pages:

- [investigate](method/investigate.md): index the site with `w2t-index`
  (you only sign in), then read the index for the reads, who-am-I, the
  signed-in check and the origins;
- [operations](method/operations.md): choose the tool's operations, each tied
  to the evidence for it;
- [build](method/build.md): build the tool from the template;
- [test](method/test.md): test it, then run it for real;
- [handover](method/handover.md): hand it over to you.

The kit, the `w2t-kit` crate in `src/`, holds what every built tool shares:
sign-in in the tool's own Chrome window, the session in the macOS Keychain or
the Linux Secret Service, helpers for the MCP server, and the commands every
tool has (`auth login|status|logout`, `update`, `mcp install`, `--json`,
`--version`).

The indexer records URL patterns and the layouts of what the site returns,
never values. It never presses buttons or submits forms, so anything reachable
only through a script or a form is missed, and the agent says so. The index
lists only what was visited.

A tool it builds is its own folder, never inside your clone of this
repository: `crates/<name>-api`, `crates/<name>-cli` and `crates/<name>-mcp`,
with a Makefile, a README, SETUP.md and UPDATE.md. The `demo` tool in
`examples/` is a worked example, built only on the kit with a fake app.

It has been tried on three real websites, none of them named here: two that
sign in with cookies and one with tokens that renew. On the second and third,
a fresh agent built a working tool from the method while the person only
signed in. The first was built while the method was still being fixed. Not yet
seen:

- token renewal on a real session more than an hour old;
- sign-in on Linux;
- the method followed by Codex or Cursor.

## Notes

- **Provided as is.** Websites change without notice, and a tool built from
  this can stop working when its site does. There is no warranty: see
  `LICENSE`.
- Not affiliated with or endorsed by any website it is used with.
- To report a security problem, see [SECURITY.md](SECURITY.md).
- MIT. See `LICENSE`.
