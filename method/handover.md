# Handing over

Do this after [test.md](test.md). The template already holds README.md, SETUP.md and UPDATE.md in the founder's format. Your job is to fill them with what is true for this tool, then report.

## Rules for all three files

- Plain, concrete and short. Bold only for the lead-in of a key bullet. No badges, emojis, tables of contents or marketing.
- Backticks for every command, file and example question.
- Never write "unofficial". Say what the tool does. Keep "Not affiliated with or endorsed by …" and "Use at your own risk".
- Write only commands and steps the tool has. Do not invent a URL. For `FILL-github-user`, see [No repository yet](#no-repository-yet).
- Delete every `<!-- FILL ... -->` comment. At the end, `grep -rn FILL . --exclude-dir=target --exclude-dir=evidence` and `grep -rni unofficial .` print nothing.

## No repository yet

The founder's tools stay local until they say otherwise, so there may be no GitHub URL. Ask the user. With a URL, write the GitHub form already in the template (`https://github.com/<user>/<name>`). With none, keep nothing invented and use the folder:
- **README.md:** the two "with an agent" blocks say "by following `SETUP.md` in `<absolute path of the tool's folder>`" and "`UPDATE.md` in" the same folder. The first install step is `cd <that path>`, not `git clone`.
- **SETUP.md:** step 3 says "The code is in `<that path>`; use it", and the last line points at `UPDATE.md` there. The later `~/<name>` paths become that path.
- **UPDATE.md:** with no remote, `git fetch origin main` and `update --apply` cannot work. Delete the "Quick path" and steps 1 to 3 (the template marks them), say "the folder you were given, on branch `main`; the user copies the new folder over it", keep step 4 (`make install`, run from that folder with a `cd`), and drop the GitHub SETUP link. Update `UPDATE_STEPS` in the api crate's `lib.rs` to match. Add to README.md's `## Limits`: "There is no remote yet, so `update` cannot see a newer build: copy the new folder over the old one and run `make install`."
- Add the remote later and these lines change to the GitHub form.

Either way, the FILL grep prints nothing.

## README.md

Sections in this order (the template has them):

1. **`# <name>` and one paragraph,** wrapped at about 78 columns. It says the tool is a command-line tool and MCP server for the app, names `<name>` and lists concretely what it reads, says `<name>-mcp` gives the same tools to an agent with two example questions in backticks, and ends with what it never does ("it only reads: nothing is ever sent, booked or changed").
2. **Set it up with an agent / Update it with an agent.** A one-sentence block pointing at SETUP.md, then one pointing at UPDATE.md, then a line on `<name> update` and `update --apply`.
3. **`## Use at your own risk`.** Four bullets: you need permission from the app's owner to read it this way with your own sign-in; you follow the app's terms; what it reads is for your own use only; you use it entirely at your own risk. Fill in who the owner is; if you cannot tell, write "the owner of <App>". If an institution runs the app for its users, write for example "the app's maker and the organisation that runs your site".
4. **`## Requirements`.** macOS or Linux, `rust`, Google Chrome (for sign-in), an account with the app. Add what the tool really needs, nothing else.
5. **`## To install`.** Steps, each a caption in sentence case with no full stop, then one `bash` block: clone, `make setup-signing && make install`, `<name> auth login`, one or two first real commands with a sample of their output, `<name> mcp install --client claude`. Sample output is invented or scrubbed, never live account data.
6. **`## Commands`.** One line on `--json`, then one bullet per command: `` `cmd <args>`: what it does. `` Keep the last three bullets: `auth login | status | logout`, `mcp install --client claude|codex|cursor` with `update [--apply]`, and `--help`.
7. **`## Limits`** (the optional topic section; add others only if the data needs explaining). See below.
8. **`## Notes`.** How long the sign-in lasts and what to do when it lapses. "**Provided as is.** … There is no warranty: see `LICENSE-MIT` and `LICENSE-APACHE`." "Not affiliated with or endorsed by <App>." The licence line last.

## Limits

The template's `## Limits` has the first bullets and a FILL for the rest. Honest and specific. Include:
- the tool reads what the app's own pages use, which the app can change at any time, and then reads fail with `decode`;
- how long a sign-in lasts, and that the user signs in again after it lapses;
- what the tool does not do: any write, anything the investigation did not observe;
- every path from your [test report](test.md) that was not run for real: Codex, Linux, an expired session, a tool;
- what it does not cover of the app (a feature, an account type), if you know.

Never list a limit you did not find, and never leave out one you did.

## SETUP.md and UPDATE.md

- **SETUP.md** is the agent-facing install: step 0 shows the terms word for word and gets a yes, then platform, requirements, code, `make setup-signing && make install`, sign in (the user does this), connect the MCP server, verify with `auth_status` and `usage`. Fill in the owner in the terms, the sign-in page's description, a first question to suggest, and any failure specific to the app with its fix.
- **UPDATE.md** fits unchanged except the repo URL. Change it only if something does not fit this tool. Keep `UPDATE_STEPS` in `crates/<name>-api/src/lib.rs` in step with it.

## The commands the user runs

Tell the user these, in this order. Each is theirs to run:

```
make setup-signing                         # once; creates a local signing identity in their login keychain
make install                               # builds and installs <name> and <name>-mcp to ~/.cargo/bin
<name> auth login                          # signs in, in the tool's own Chrome window
<name> mcp install --client claude|codex|cursor   # prints the registration; they run what it prints
```

Later: `<name> update` checks for a newer build, and `<name> update --apply` installs it.

## The licence

The template is `MIT OR Apache-2.0`: `license` in the workspace `Cargo.toml`, `LICENSE-MIT`, `LICENSE-APACHE`, and the last line of README.md. Tell the user it is a default. If they want another, they change all four together; do not choose for them.

## The final report

Tell the user, in this order:

1. **The tool:** its name, its folder, and its commands and MCP tools.
2. **What works:** each read, in one line.
3. **What was run for real:** which commands and tools, as the user's session, and what you checked.
4. **What was not run,** and why. Say it plainly; do not round it up.
5. **What they need to do:** the commands above, and anything still `FILL`.
6. **Where the evidence is:** `evidence/`, outside git, sensitive, not to be shared without their yes.
7. **Open questions:** the repo, the licence, any operation they may want, anything you could not tell.
