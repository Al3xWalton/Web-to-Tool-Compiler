# Updating w2t (for agents)

You are updating an installed **w2t**, the Web-to-Tool Compiler, to the
newest version. Follow these steps in order. Run each command, check its
result, and stop with a clear message to the user if a step fails.

w2t has no `update` command: you update it with `git pull --ff-only` in the
clone and rebuild the indexer. That builds and runs the code on the
repository's `main` branch, so only do it for a repository the user trusts.

Tools you built earlier are separate programs. They keep working as they are,
and pick up the new kit only when they are rebuilt (step 6).

## 1. Find the clone

Ask the user where their clone of w2t is. Then check its remote:

```bash
cd <clone> && git remote get-url origin
```

This should print `https://github.com/Al3xWalton/Web-to-Tool-Compiler` or
`git@github.com:Al3xWalton/Web-to-Tool-Compiler` (with or without `.git`).
If it prints anything else, tell the user and stop. If they have no clone,
follow
https://github.com/Al3xWalton/Web-to-Tool-Compiler/blob/main/SETUP.md instead
and stop here.

## 2. Check the clone is clean, and on main

```bash
git status --porcelain --untracked-files=no
git symbolic-ref --short HEAD
```

- The first command must print nothing. If it lists files, the clone has
  uncommitted changes: tell the user and stop. Do not discard them.
- The second must print `main`. If it prints another branch, or fails because
  HEAD is detached, ask the user before running `git switch main`.

## 3. See what is new

```bash
git fetch origin main && git log --oneline HEAD..origin/main
```

If it prints nothing, tell the user w2t is already up to date and stop.
Otherwise show them the list: it is what changed.

## 4. Get the new code

```bash
git pull --ff-only origin main
```

If it fails because the histories have diverged, tell the user and stop.

## 5. Rebuild the indexer

```bash
cargo build --release --bin w2t-index && ./target/release/w2t-index --version
```

Then read `CHANGELOG.md` for what changed (the `Unreleased` section and any
version newer than the user's), and tell the user.

## 6. Tools built earlier

A tool built from w2t depends on the kit by the absolute path of this clone,
so the pull changed what it would build against, and it has not been rebuilt.
Rebuild one only if the user says yes to that tool: `make install` replaces
their installed binaries. For each tool they name, in the tool's own folder:

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
make install
```

Run `make install` only if the first line passes. Then tell the user to
restart or reconnect their client so the tool's MCP server loads, and to run
`<name> auth status`.

Tell the user the update is done, and summarise the changes from step 3.
