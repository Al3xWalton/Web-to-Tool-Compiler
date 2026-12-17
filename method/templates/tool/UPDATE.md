# Updating __name__ (for agents)

You are updating an installed **__name__** (`__name__` and `__name__-mcp`) to
the newest version. The tool has no remote, so `update` cannot see a newer
build and `update --apply` does not work. Follow these steps in order. Run each
command, check its result, and stop with a clear message to the user if a step
fails.

The user's sign-in is kept: updating replaces only the two programs.

## 1. Get the new code

The code is the folder the tool was built from (on branch `main`). Ask the user
where it is, and where the new version is. Either they copy the new folder over
it, or, if it is a git clone of a folder they updated, they pull there. Do not
discard changes in it that you did not make.

## 2. Build and install

From that folder:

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

## 3. Reconnect the MCP server

The running `__name__` MCP server is still the old version. Tell the user to
restart or reconnect their client (in Claude Code: `/mcp`, then reconnect
`__name__`). Once reconnected, call `usage` to read the guide, which may list
new tools.

Tell the user the update is done.
