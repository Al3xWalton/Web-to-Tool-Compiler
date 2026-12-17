# Choosing the operations

Do this after [investigate.md](investigate.md). Its output is a list of operations, each with the evidence it rests on. [build.md](build.md) turns the list into code.

## 1. List the candidate reads

- Start from what the user wants to ask the app, then match each question to what the investigation observed.
- An operation you did not observe does not go on the list.
- Prefer a few reads that answer real questions over a copy of the app's whole API.
- Leave writes out. Add one only if the user asks for that operation by name. Then follow [Writes](#writes).

## 2. Learn each read from two examples, check it with a third

For each candidate:
1. Take two example inputs (two ids, two dates, two search terms). Compare the app's requests and answers for them.
   - What differs between the two is an argument.
   - What stays the same is the endpoint and its fixed parameters.
   - A value that changes on every request with no input behind it is a nonce or a token. Never copy it. Find where it comes from, or drop the operation.
2. Take a third input and predict the request and the answer's shape. Check the prediction against what the app does.
3. If the third input fails the prediction, you have not understood the operation. Look again, or drop it.

Use values the user already has in their account, and ask them for inputs you cannot get from a list call.

## 3. Record the evidence

Keep one short table per tool in `evidence/operations.md` in the tool's folder, which the template's `.gitignore` already covers. One row per operation:

| Operation | Request | Inputs 1, 2 (learn) | Input 3 (check) | Answer fields | Evidence id |
|---|---|---|---|---|---|

- `Request` is the method, the path template and the fixed parameters.
- `Evidence id` is the `normalized_result.parent_evidence_id` of the REA result the row rests on.
- A read seen only while a page loaded ([investigate.md](investigate.md), step 4) has method, URL and status but no body shape. Write "shape from the real run" under `Answer fields`, for example `GET /api/me/courses, 200, shape from the real run`. The tool's first real call ([test.md](test.md)) fills it in, and it is not a checked operation until then.
- A read you could not observe gets a row too, with "not observed" in every input column, so it stays off the list ([step 1](#1-list-the-candidate-reads)).
- One more row for a who-am-I read, or "none" if the app has no read that returns the signed-in account's name or id.
- Export REA's evidence bundle into `evidence/` before closing the target. It can hold response bodies, so it never goes in git and is never shared without the user's yes.
- The table holds shapes and example ids, not account data. If a row needs real values to make sense, keep them in the table only because it is outside git.

## 4. Decide each operation's shape

Fill these in for every read, in the same table or beside it:

- **CLI command:** one lowercase word, or words joined with `-`, named for what it returns: `notes`, `note`, `today`. A read that takes an id is the singular of the list that gives the ids.
- **MCP tool:** the same name with `_` for `-`. The kit's own tools are `auth_status` and `usage`.
- **Arguments:** each has a name, a type and one sentence saying where its value comes from ("The note's id, from `notes`"). The CLI takes them as clap arguments, the MCP tool as a struct with the same fields. See `NoteArgs` in `../examples/demo-mcp.rs`.
- **Output type:** one struct that derives `Serialize` and `JsonSchema`, with a doc comment on every field. It must serialize to a JSON object, so wrap a list in a struct (`Notes { notes: Vec<Note> }` in `../examples/demo_shared/api.rs`) and name its key for its contents.
- **Untrusted fields:** every field that holds text other people wrote (titles, names, messages, rooms, page content) is third-party text. Mark the result with `untrusted` and `print_untrusted` ([build.md](build.md)), and name those fields in the tool's `guide.md` under "Untrusted text". A result with no third-party text uses `success` and `print_result`.
- **Errors:** list what the app does when the input is wrong (a 404), when the session lapsed (a 401, 403 or a redirect to the sign-in page) and when the answer has a new shape. Each maps to a kit `Error` ([build.md](build.md)).

## 5. Keep the lists in step

Every operation appears in four places, with the same name:
1. the `Command` enum in `crates/<name>-cli/src/main.rs`;
2. a tool in `crates/<name>-mcp/src/main.rs`;
3. `READ_TOOLS` in `crates/<name>-api/src/lib.rs`;
4. the "Tools" list in `crates/<name>-api/guide.md`, and a bullet under "Commands" in README.md.

## Writes

Only when the user asks. Before writing any code, tell the user what you plan to build and get their yes.
- The tool is labelled with `write_annotations()` (not read-only, destructive), so the host asks before each call. That prompt is the check.
- It runs only after the user has seen the exact action and its content and said yes.
- It is sent once. The tool refuses the same write for a short window afterwards. It reports done only when a read finds the result. The kit has no helper for these two; the tool does them itself.
- Never run a write during investigation or tests against the user's real account without their yes to that exact action.
