# Setting up __name__ (for agents)

<!-- FILL: every FILL in this file is for the agent. Adapt it from the SETUP.md pattern
in method/handover.md and delete these comments when done. With no GitHub URL yet, use the
no-repo variant of FILL-github-user (method/handover.md, "No repository yet"). -->

You are installing **__name__**, a read-only command-line tool for __App__,
and connecting its MCP server (`__name__-mcp`) to yourself. Follow these steps
in order. Run each command, check its result, and stop with a clear message to
the user if a step fails. Do not skip the checks.

The user must do two things themselves: accept the terms in step 0, and sign
in through a browser window in step 5. Everything else you can do.

## 0. Show the user the terms, and get their agreement

Before installing anything, show the user this, word for word:

> __name__ is provided as is, without warranty. You need permission from
> FILL: the owner of the app to read __App__ this way with your own sign-in.
> You are responsible for following __App__'s terms and policies. What it
> reads is for your own use only. You use it entirely at your own risk; the
> author takes no responsibility for how it is used. Do you have that
> permission and accept these terms?

Continue only if the user clearly says yes. If they do not, stop and do not
install anything.

## 1. Check the platform

```bash
uname -s
```

This must print `Darwin` (macOS) or `Linux`. On anything else, tell the user
that only macOS and Linux are supported and stop.

## 2. Check the requirements

```bash
cargo --version && git --version && make --version | head -1 && echo ok
```

- If `git` or `make` is missing on macOS, ask the user to run
  `xcode-select --install`, wait for it to finish, then run the check again.
- If `cargo` is missing, ask the user before installing Rust. Then run
  `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y`.
  Each later command then needs `. "$HOME/.cargo/env" &&` in front, if your
  shell doesn't keep it between commands.
- Google Chrome must be installed (https://www.google.com/chrome/). Ask the
  user to install it if it is missing, and wait.

## 3. Get the code

```bash
git clone https://github.com/FILL-github-user/__name__ ~/__name__ && cd ~/__name__
```

If `~/__name__` already exists, run `cd ~/__name__ && git pull --ff-only`
instead.

## 4. Sign and install

```bash
cd ~/__name__ && make setup-signing && make install
```

On macOS, `make setup-signing` creates a local code-signing certificate once,
so macOS remembers keychain access across updates. It needs no password. On
Linux it does nothing. `make install` builds `__name__` and `__name__-mcp` into
`~/.cargo/bin` (and signs them on macOS). The build takes a few minutes.

Check that it worked:

```bash
~/.cargo/bin/__name__ --version && ~/.cargo/bin/__name__-mcp --version
```

## 5. Sign in (the user does this)

Tell the user: *"A Chrome window will open at FILL: the sign-in page. Sign in
with your __App__ account."* Then run it, giving the command a timeout of at
least 6 minutes:

```bash
~/.cargo/bin/__name__ auth login
```

It waits up to 5 minutes. macOS may ask for keychain access: the user should
click **Always Allow**.

Check it:

```bash
~/.cargo/bin/__name__ auth status
```

This should say `Signed in.`

## 6. Connect the MCP server to yourself

Pick the line for the client you are running in:

```bash
~/.cargo/bin/__name__ mcp install --client claude   # Claude Code
~/.cargo/bin/__name__ mcp install --client codex    # OpenAI Codex CLI
~/.cargo/bin/__name__ mcp install --client cursor   # Cursor, or any client using mcpServers JSON
```

It prints the exact command or config to use. For Claude Code, run the
`claude mcp add ...` line it prints. For the others, add the printed snippet
to the named config file. Then tell the user to restart or reconnect the
client so the `__name__` server loads. The first time it starts, macOS may ask
for keychain access for `__name__-mcp`: the user should click **Always Allow**.

## 7. Verify

Once reconnected, call the `auth_status` tool. It should say `signed_in: true`.
Then call `usage` to read the guide to the tools.

Tell the user setup is done and suggest a first question, such as
FILL: a first question to ask.

## If something fails later

- `The session is missing or has expired`: ask the user to run
  `__name__ auth login` again. If the server had failed to start, reconnect it too.
- The `__name__` MCP server shows as failed: there is no sign-in. Same fix.
- FILL: any failure specific to __App__, and its fix.

## Updating later

To update to the newest version, follow
https://github.com/FILL-github-user/__name__/blob/main/UPDATE.md.
