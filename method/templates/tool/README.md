# __name__

<!-- FILL: every FILL in this file is for the agent. Follow method/handover.md in your clone of the w2t repository;
delete these comments when done. Never write "unofficial" in public text.
With no GitHub URL yet, use the no-repo variant of FILL-github-user (handover.md, "No repository yet"). -->

A command-line tool and MCP server for __App__. `__name__` reads
FILL: a concrete list of what the tool reads, from the app.
`__name__-mcp` gives the same tools to an AI agent, so it can answer questions
like `FILL: an example question` or `FILL: another`. It signs in through your
browser, and it only reads: nothing is ever FILL: sent, booked or changed.

**Set it up with an agent.** Paste this into Claude Code, Codex or Cursor:

```
Download and set up the __App__ CLI and its MCP server by following https://github.com/FILL-github-user/__name__/blob/main/SETUP.md
```

**Update it with an agent.** Paste this to get the newest version:

```
Update the __App__ CLI and its MCP server to the newest version by following https://github.com/FILL-github-user/__name__/blob/main/UPDATE.md
```

Or run `__name__ update` to see what's new and `__name__ update --apply` to
install it.

## Use at your own risk

This tool is provided **as is, without warranty of any kind**. By using it
you accept that:

- **You need permission from FILL: the owner of the app** to read __App__ this
  way with your own sign-in. Get that permission before you use the tool.
- You are responsible for following __App__'s terms and policies.
- What it reads is for your own use only. Do not share or redistribute it.
- **You use it entirely at your own risk.** The author takes no
  responsibility for how it is used, or for any consequence of using it,
  including action taken by __App__ or any other party.

## Requirements

- macOS or Linux
- [`rust`](https://www.rust-lang.org/tools/install)
- Google Chrome (for sign-in)
- FILL: an account with __App__

## To install

Clone this repository

```bash
git clone https://github.com/FILL-github-user/__name__ && cd ./__name__
```

Create a local signing certificate (once, macOS only), then build and install `__name__` and
`__name__-mcp` to `~/.cargo/bin`

```bash
make setup-signing && make install
```

Sign in. A Chrome window opens for your __App__ sign-in

```bash
__name__ auth login
```

See who is signed in

```bash
__name__ whoami
```

```
FILL: the real output of the first command
```

Connect an agent (prints the exact command or config for your client)

```bash
__name__ mcp install --client claude
```

## Commands

Add `--json` to any command for machine-readable output.

- `whoami`: FILL: replace with one bullet per app command.
- `auth login | status | logout`: manage the sign-in, kept in the system key store.
- `mcp install --client claude|codex|cursor`, `update [--apply]`, `usage` (print the guide).
- `--help`: see every option.

## Limits

- FILL: what the tool does not do or cover, one bullet each (see method/handover.md, "Limits").
- It reads what __App__'s own pages use, which __App__ can change at any time;
  then reads fail with `decode`.
- It only reads: no writes, and nothing the investigation did not observe.

## Notes

- FILL: how long the sign-in lasts, and what to do when it lapses.
- **Provided as is.** It reads what __App__'s own pages use, which __App__ can
  change at any time. There is no warranty: see `LICENSE-MIT` and `LICENSE-APACHE`.
- Not affiliated with or endorsed by __App__.
- MIT OR Apache-2.0. See `LICENSE-MIT` and `LICENSE-APACHE`.
