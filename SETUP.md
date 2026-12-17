# Setting up w2t (for agents)

You are installing **w2t**, the Web-to-Tool Compiler: a method and a Rust kit
with which you build a dedicated command-line tool and MCP server for one
website the user signs in to. Follow these steps in order. Run each command,
check its result, and stop with a clear message to the user if a step fails.
Do not skip the checks.

The user must do three things themselves: accept the terms in step 0, name the
website in step 5, and sign in in the Chrome window that opens in step 5.
Everything else you can do, except the things the method says are always their
call (the tool's name, `make setup-signing`, `make install`, and registering
the MCP server).

## 0. Show the user the terms, and get their agreement

Before installing anything, show the user this, word for word:

> w2t is provided as is, without warranty. A tool it builds acts on a website
> you sign in to, as you, and can do whatever the site lets your account do,
> within what you ask it to be built to do. You are responsible for following
> the terms and policies of every website you use it with; some sites forbid
> automated access. It is for your own accounts and your own use. You use it
> entirely at your own risk; the author takes no responsibility for how it is
> used. Do you accept these terms?

Continue only if the user clearly says yes. If they do not, stop and do not
install anything.

## 1. Check the platform

```bash
uname -s
```

- `Darwin` (macOS): supported. Go on.
- `Linux`: the kit is built and tested in CI, but sign-in has not been tried
  on Linux. Tell the user, ask whether to continue, and stop if they say no.
- Anything else, Windows included: tell the user that w2t is not supported
  there and stop.

## 2. Check the requirements

```bash
cargo --version && git --version && echo ok
```

- If `cargo` is missing, ask the user before installing Rust. Then run
  `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y`
  followed by `. "$HOME/.cargo/env"`.
- If `git` is missing, ask the user to install it and wait.
- Google Chrome must be installed (https://www.google.com/chrome/). Ask the
  user to install it if it is missing, and wait. It is what the user signs in
  with.
- `make` is needed only later, to install the tool you build. Check it then.

## 3. Get the code

Ask the user where to clone it, for example `~/Web-to-Tool-Compiler`. The
tools you build go in their own folders, never inside this one.

```bash
git clone https://github.com/Al3xWalton/Web-to-Tool-Compiler ~/Web-to-Tool-Compiler && cd ~/Web-to-Tool-Compiler
```

If the clone already exists, run
`cd ~/Web-to-Tool-Compiler && git pull --ff-only` instead (use the folder the
user named). If it refuses, tell the user and stop: do not discard their
changes.

## 4. Build the indexer

```bash
cargo build --release --bin w2t-index
```

The repository pins its Rust toolchain in `rust-toolchain.toml`, so the first
build also downloads it. It takes a few minutes.

Check that it worked:

```bash
./target/release/w2t-index --version
```

## 5. Build a tool (the user decides what for)

Ask the user which website they want a tool for. Then tell them what they
will do: only sign in, in a Chrome window that opens, with their own password
and multi-factor step. You never see a password, cookie or token, and never
ask for one.

Then follow [method/README.md](method/README.md) from step 1. It leads through
`investigate`, `operations`, `build`, `test` and `handover`, and says when to
ask the user first: before choosing the tool's name, before `make
setup-signing` and `make install`, before registering the MCP server, and
before any write.

Run the indexer only once the user says they are at the screen.

## Updating later

To update to the newest version, follow
https://github.com/Al3xWalton/Web-to-Tool-Compiler/blob/main/UPDATE.md. w2t has
no `update` command: that page is `git pull --ff-only` and a rebuild.

## If something fails later

Failures print as `error: <reason>. <next step>`.

- `The start URL is not a plain http(s) address`: pass the site's address,
  such as `https://app.example.com/`, and run `w2t-index` again.
- `Google Chrome could not be found or configured (...)`: install Google
  Chrome, then run `w2t-index` again.
- `Chrome could not be started (...)`: close other `w2t-index` windows, then
  run `w2t-index` again.
- `Nobody was signed in, so nothing was explored: ...`: no signed-in page was
  seen. Run again when the user is at the screen. If they did sign in, add the
  sign-in page's path with `--sign-in-path`, or tell the user this is a gap in
  w2t to report.
- `The Chrome profile <dir> could not be removed. It holds a live sign-in`:
  delete that folder now, then run `w2t-index` again.
- `<dir> is a link or not a folder`, from the folder `w2t-index` keeps its
  Chrome profiles in (under the system temp folder): delete that folder (it
  was not made by `w2t-index`), then run again. `<dir> belongs to another
  user`: set `TMPDIR` to a folder of your own, then run again.
- `<path> is a symbolic link`: `--out` must be a real folder, so pass one or
  remove the link, then run again.
- `--sign-in-minutes (N) can't be more than --minutes (M)`: lower
  `--sign-in-minutes` or raise `--minutes`.
- `new-tool: <folder> already exists; pick a new folder`, from
  `method/new-tool.sh`: use a folder that does not exist yet.
- `new-tool: the name must match ^[a-z][a-z0-9-]*$ ...`: pick a lowercase name
  of letters, digits and `-`, starting with a letter.
- ``new-tool: no owner: pass it as the fifth argument, or set `git config
  user.name` ``: pass the author's name as the fifth argument.
