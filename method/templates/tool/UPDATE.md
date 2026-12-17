# Updating __name__ (for agents)

<!-- FILL: adapt from the founder's UPDATE.md only if something
below does not fit this tool, and delete these comments when done. The repository URL
below is FILL-github-user until the tool has a GitHub repository; with none, see
method/handover.md, "No repository yet". -->

You are updating an installed **__name__** (`__name__` and `__name__-mcp`) to
the newest version. Follow these steps in order. Run each command, check its
result, and stop with a clear message to the user if a step fails.

The user's sign-in is kept: updating replaces only the two programs.

## Quick path

<!-- FILL: needs a remote (`update` fetches `origin/main`). With no remote, delete
this section and steps 1 to 3, and make `UPDATE_STEPS` in the api crate's `lib.rs` match
(method/handover.md, "No repository yet"). -->

The built-in updater does all of this. Try it first:

```bash
~/.cargo/bin/__name__ update --apply
```

If it prints `Up to date.`, tell the user and stop. If it prints
`Updated.`, skip to step 5. If it fails, follow the steps below.

## 1. Find the code

Ask the installed build where it was built from:

```bash
~/.cargo/bin/__name__ update --json
```

Its `status.source_dir` is the clone. If that folder is gone (the clone was
moved or deleted), ask the user where they cloned __name__, or look for it:

```bash
find ~ -maxdepth 5 -name Cargo.toml -path '*/__name__/*' 2>/dev/null
```

Go to that folder and check it:

```bash
git remote get-url origin && git branch --show-current
```

This should print `https://github.com/FILL-github-user/__name__` (perhaps ending
in `.git`) and `main`. If it is on another branch, tell the user and stop. If
they never installed it, follow
https://github.com/FILL-github-user/__name__/blob/main/SETUP.md instead and stop here.

## 2. Check for a new version

```bash
git fetch origin main && git log --oneline HEAD..origin/main
```

Show the user the list: it is what changed. If it prints nothing, the code is
already new, but the installed build may still be older: go on to step 4 anyway.

## 3. Get the new code

Skip this step if step 2 printed nothing.

```bash
git pull --ff-only origin main
```

If this fails because of local changes, tell the user and stop. Do not
discard their changes.

## 4. Build and install

From the tool's folder (the clone, or the folder you were given):

```bash
make install
```

This rebuilds `__name__` and `__name__-mcp` into `~/.cargo/bin` (and signs them
on macOS, so the keychain permission is kept). It takes a few minutes. If it
says the binaries were not signed, run `make setup-signing && make install`.

Check it:

```bash
~/.cargo/bin/__name__ --version && ~/.cargo/bin/__name__ auth status
```

If `auth status` reports an expired session, ask the user to run
`__name__ auth login`.

## 5. Reload the MCP server

The running `__name__` MCP server is still the old version. Tell the user to
restart or reconnect their client (in Claude Code: `/mcp`, then reconnect
`__name__`). Once reconnected, call `usage` to read the guide, which may list
new tools.

Tell the user the update is done, and summarise the changes from step 2, or
the list `__name__ update --apply` printed.
