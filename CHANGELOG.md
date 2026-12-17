# Changelog

## 0.1.1 (2026-12-17)

The licence is now MIT only, and agents can set up and update w2t from the
README.

- **Licence:** w2t is now MIT only; 0.1.0 was MIT OR Apache-2.0. The tool
  template is MIT only too. Tools already built keep their own licence.
- **`SETUP.md` and `UPDATE.md`,** for agents: they install and update w2t
  itself, and the README's set-up and update sentences point at them.
- **README.md and SECURITY.md** are laid out in a plainer, fixed order.

## 0.1.0 (2026-12-17)

w2t, the Web-to-Tool Compiler, is a method a coding agent follows to build a
command-line tool and MCP server for one website you sign in to, plus the
kit and indexer it uses. The first public release.

- **The kit, `w2t-kit`:** sign-in in the tool's own Chrome window, the session
  in the macOS Keychain or the Secret Service, MCP helpers, and the family
  commands (`auth login|status|logout`, `update`, `mcp install`, `--json`,
  `--version`) that every built tool shares.
- **The indexer, `w2t-index`:** you sign in; it explores the site by itself
  and writes `index.json` and `index.md`, recording URL patterns and layouts,
  never values. It never presses buttons or submits forms.
- **The method,** in `method/`: investigate, operations, build, test and
  handover pages for an agent to follow.
- **The template,** `method/templates/tool/`, and `method/new-tool.sh`, which
  copies it into a new tool workspace.
- **An example tool, `demo`,** in `examples/`, built only on the kit, with a
  fake app and an end-to-end test.
- **Tried on:** three real websites, two that sign in with cookies and one
  with renewing tokens. The second and third were built by a fresh agent
  following the method, with the person only signing in; the first was built
  while the method was still being fixed.
- **Not yet seen:** token renewal on a real session over an hour old, sign-in
  on Linux, and the method followed by Codex or Cursor.
