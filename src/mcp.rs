//! Helpers for a tool's `<name>-mcp` server, built on `rmcp`, so every w2t
//! tool answers, fails, labels and starts up the same way.
//!
//! - **Results:** [`success`] and [`untrusted`] give a structured result;
//!   [`failure`] turns an [`Error`] into a tool-level error carrying
//!   `{class, reason, next}`; [`mark_untrusted`] adds `untrusted_text: true`
//!   to a JSON object that holds third-party text.
//! - **Annotations:** [`read_only_annotations`] and [`write_annotations`]
//!   tell a client whether a tool only reads. Codex, in its default `auto`
//!   approval mode, uses them to decide whether to ask first.
//! - **The server:** [`server_info`] builds the `initialize` answer with the
//!   guide as instructions; [`usage`] is what the `usage` tool returns.
//! - **Start-up:** [`check_start`] is called by `main` before serving, so a
//!   tool with no session exits before the MCP handshake.
//!
//! # Annotations on a tool
//!
//! `rmcp`'s `#[tool(...)]` takes the hints as literals in a nested
//! `annotations(...)`, not as an expression, so a helper cannot be called
//! there. A tool writes the same four values the helpers return (a test
//! below keeps the two in step):
//!
//! ```ignore
//! // A read: Codex (default `auto` mode) runs it without asking.
//! #[tool(
//!     description = "...",
//!     annotations(read_only_hint = true, destructive_hint = false, open_world_hint = true)
//! )]
//! async fn week(&self, Parameters(args): Parameters<WeekArgs>) -> CallToolResult { /* ... */ }
//!
//! // A write: Codex (default `auto` mode) asks before each call.
//! #[tool(
//!     description = "...",
//!     annotations(read_only_hint = false, destructive_hint = true, open_world_hint = true)
//! )]
//! ```
//!
//! # Output schemas
//!
//! `Json<T>` (from `rmcp`) suits a result with no third-party text and no
//! `class`/`next` failures: return `Result<Json<T>, ErrorData>` (or
//! `Json<T>`) with `T: Serialize + schemars::JsonSchema` serializing to a JSON
//! object, and the macro takes `T`'s schema as the tool's `outputSchema` and
//! `Json` sends `T` as structured content. It cannot add `untrusted_text` to
//! the result, and an `Err(ErrorData)` is a protocol error, not a tool error
//! carrying `class`, `reason` and `next`.
//!
//! A w2t tool therefore returns a hand-built [`CallToolResult`]
//! ([`success`], [`untrusted`] or [`failure`]) and declares the schema with
//! `output_schema = rmcp::handler::server::tool::schema_for_output::<T>()` in
//! `#[tool(...)]`, as `method/build.md` says. `examples/demo-mcp.rs` does
//! this.
//!
//! # Serialising calls
//!
//! A call that can renew the session must hold a `tokio::sync::Mutex<()>`
//! for its whole run, so two calls never spend one refresh token. That
//! lock belongs to the tool's server struct, not to this module.

use rmcp::model::{
    CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig, ToolAnnotations,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::error::{Error, Failure};
use crate::session::SessionStore;

/// The longest "Signed in as" name added to the instructions. It is a
/// third-party display name, so it is cut and stripped of control
/// characters.
const MAX_NAME_CHARS: usize = 80;

/// A successful tool result: `value` as structured content, and the same
/// JSON as text for clients that read only text.
///
/// A value that cannot be serialised becomes a `decode` failure result.
#[must_use]
pub fn success<T: Serialize>(value: &T) -> CallToolResult {
    match serde_json::to_value(value) {
        Ok(v) => CallToolResult::structured(v),
        Err(e) => failure_result(&Failure {
            class: "decode",
            reason: format!("The result could not be encoded: {e}"),
            next: "Tell the user; this is a bug in the tool.".to_owned(),
        }),
    }
}

/// Like [`success`], for a result that carries third-party text (titles,
/// names, rooms, page content): an object gains `untrusted_text: true`.
#[must_use]
pub fn untrusted<T: Serialize>(value: &T) -> CallToolResult {
    match serde_json::to_value(value) {
        Ok(v) => CallToolResult::structured(mark_untrusted(v)),
        Err(_) => success(value),
    }
}

/// `value` with `untrusted_text: true` added when it is a JSON object, with
/// its other keys kept. Any other value is returned unchanged.
#[must_use]
pub fn mark_untrusted(mut value: Value) -> Value {
    if let Value::Object(map) = &mut value {
        map.insert("untrusted_text".to_owned(), Value::Bool(true));
    }
    value
}

/// A tool-level error result for `err`, from the tool called `tool`.
///
/// The structured content is `{class, reason, next}`. The text is the
/// reason and the next step as one readable message, for clients that show
/// only text. It is a tool error, not a protocol error, so the agent reads
/// it.
#[must_use]
pub fn failure(tool: &str, err: &Error) -> CallToolResult {
    failure_result(&err.failure(tool))
}

fn failure_result(f: &Failure) -> CallToolResult {
    let mut result = CallToolResult::structured_error(json!({
        "class": f.class,
        "reason": f.reason,
        "next": f.next,
    }));
    result.content = vec![ContentBlock::text(f.to_string())];
    result
}

/// Annotations for a tool that only reads from the app: read-only, not
/// destructive, and open-world because it talks to an outside app.
#[must_use]
pub fn read_only_annotations() -> ToolAnnotations {
    ToolAnnotations::default()
        .read_only(true)
        .destructive(false)
        .open_world(true)
}

/// Annotations for a tool that changes something in the user's account:
/// not read-only, destructive, and open-world. Codex, in its default `auto`
/// mode, asks before each call; other clients decide from their own settings.
#[must_use]
pub fn write_annotations() -> ToolAnnotations {
    ToolAnnotations::default()
        .read_only(false)
        .destructive(true)
        .open_world(true)
}

/// The server's answer to `initialize`: a server called `<tool>-mcp` at
/// `version_line` (from `BuildInfo::version_line`), offering tools, with the
/// tool's guide as its instructions.
///
/// `signed_in_as` is added as a last line, "Signed in as NAME.", when given.
/// It must be a display name and nothing more, never a username, token or
/// anything from the session.
#[must_use]
pub fn server_info(
    tool: &str,
    version_line: &str,
    guide: &str,
    signed_in_as: Option<&str>,
) -> ServerConfig {
    ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        .with_server_info(Implementation::new(format!("{tool}-mcp"), version_line))
        .with_instructions(instructions(guide, signed_in_as))
}

/// The guide, with the "Signed in as" line when a name is given.
fn instructions(guide: &str, signed_in_as: Option<&str>) -> String {
    let name: Option<String> = signed_in_as
        .map(|n| {
            n.chars()
                .filter(|c| !c.is_control())
                .take(MAX_NAME_CHARS)
                .collect::<String>()
        })
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty());
    match name {
        Some(n) => format!("{}\n\nSigned in as {n}.", guide.trim_end()),
        None => guide.to_owned(),
    }
}

/// What a tool's `usage` tool returns: the guide, as text.
#[must_use]
pub fn usage(guide: &str) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(guide)])
}

/// The check `main` runs before serving, with no network call.
///
/// The server never signs in. With a session saved it starts. With none, it
/// starts only if the tool has `saved_copy` to answer from (its tools then
/// say the answer is stale). Otherwise it returns the [`Failure`], whose
/// text is the login instruction: `main` prints it to stderr and exits
/// non-zero before the handshake, leaving stdout empty.
///
/// A key store that cannot be read counts as no session, and its own
/// failure is the one returned.
///
/// # Errors
/// A [`Failure`] naming `<tool> auth login` (or the key-store step) when the
/// server cannot usefully start.
pub fn check_start(store: &SessionStore, tool: &str, saved_copy: bool) -> Result<(), Failure> {
    decide(store.exists(), tool, saved_copy)
}

/// [`check_start`]'s rule, apart from the key store so tests need none.
fn decide(
    session: crate::error::Result<bool>,
    tool: &str,
    saved_copy: bool,
) -> Result<(), Failure> {
    match session {
        Ok(true) => Ok(()),
        _ if saved_copy => Ok(()),
        Ok(false) => Err(Error::SessionExpired.failure(tool)),
        Err(e) => Err(e.failure(tool)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::ErrorData;
    use rmcp::handler::server::wrapper::{Json, Parameters};
    use rmcp::{schemars, tool, tool_router};
    use serde::Deserialize;

    #[derive(Serialize, schemars::JsonSchema)]
    struct Week {
        title: String,
    }

    #[derive(Deserialize, schemars::JsonSchema)]
    struct NoArgs {}

    struct Demo;

    #[tool_router]
    impl Demo {
        #[tool(
            description = "A read.",
            annotations(
                read_only_hint = true,
                destructive_hint = false,
                open_world_hint = true
            )
        )]
        fn week(&self, Parameters(_): Parameters<NoArgs>) -> Result<Json<Week>, ErrorData> {
            Ok(Json(Week { title: "t".into() }))
        }

        #[tool(
            description = "A write.",
            annotations(
                read_only_hint = false,
                destructive_hint = true,
                open_world_hint = true
            )
        )]
        fn book(&self, Parameters(_): Parameters<NoArgs>) -> Result<Json<Week>, ErrorData> {
            Ok(Json(Week { title: "t".into() }))
        }
    }

    fn text_of(r: &CallToolResult) -> String {
        r.content
            .first()
            .and_then(|c| c.as_text())
            .map(|t| t.text.clone())
            .expect("the result has a text block")
    }

    #[test]
    fn success_is_structured_and_text() {
        let r = success(&json!({"a": 1}));
        assert_eq!(r.is_error, Some(false));
        assert_eq!(r.structured_content, Some(json!({"a": 1})));
        assert_eq!(text_of(&r), r#"{"a":1}"#);
    }

    #[test]
    fn failure_carries_class_reason_and_next() {
        let r = failure("mytool", &Error::SessionExpired);
        assert_eq!(r.is_error, Some(true));
        let s = r.structured_content.clone().expect("structured content");
        assert_eq!(s["class"], "session_expired");
        assert_eq!(s["reason"], "The session is missing or has expired");
        assert!(
            s["next"]
                .as_str()
                .expect("next is text")
                .contains("`mytool auth login`")
        );
        let text = text_of(&r);
        assert!(text.starts_with("The session is missing or has expired. "));
        assert!(text.contains("`mytool auth login`"));
    }

    #[test]
    fn untrusted_adds_the_flag_and_keeps_keys() {
        let v = mark_untrusted(json!({"events": [1], "from": "x"}));
        assert_eq!(
            v,
            json!({"events": [1], "from": "x", "untrusted_text": true})
        );
        assert_eq!(
            mark_untrusted(json!([1])),
            json!([1]),
            "non-objects unchanged"
        );
        let r = untrusted(&json!({"k": "v"}));
        assert_eq!(
            r.structured_content,
            Some(json!({"k": "v", "untrusted_text": true}))
        );
    }

    #[test]
    fn annotation_helpers_have_exact_hints() {
        let r = read_only_annotations();
        assert_eq!(
            (
                r.read_only_hint,
                r.destructive_hint,
                r.open_world_hint,
                r.idempotent_hint
            ),
            (Some(true), Some(false), Some(true), None)
        );
        let w = write_annotations();
        assert_eq!(
            (
                w.read_only_hint,
                w.destructive_hint,
                w.open_world_hint,
                w.idempotent_hint
            ),
            (Some(false), Some(true), Some(true), None)
        );
    }

    #[test]
    fn the_tool_attribute_matches_the_helpers_and_declares_an_output_schema() {
        let router = Demo::tool_router();
        let read = router.get("week").expect("week is registered");
        assert_eq!(read.annotations, Some(read_only_annotations()));
        let write = router.get("book").expect("book is registered");
        assert_eq!(write.annotations, Some(write_annotations()));
        let schema = read
            .output_schema
            .as_ref()
            .expect("Json<T> gives an output schema");
        assert_eq!(schema.get("type"), Some(&json!("object")));
        assert!(
            schema
                .get("properties")
                .is_some_and(|p| p.get("title").is_some())
        );
    }

    #[test]
    fn server_info_names_version_and_instructions() {
        let info = server_info(
            "mytool",
            "0.1.0 (1a2b3c4 2026-11-10)",
            "# Guide\nUse it.\n",
            None,
        );
        assert_eq!(info.server_info.name, "mytool-mcp");
        assert_eq!(info.server_info.version, "0.1.0 (1a2b3c4 2026-11-10)");
        assert!(info.capabilities.tools.is_some());
        assert_eq!(info.instructions.as_deref(), Some("# Guide\nUse it.\n"));

        let info = server_info(
            "mytool",
            "0.1.0",
            "# Guide\nUse it.\n",
            Some("  Ada\u{7} Lovelace "),
        );
        assert_eq!(
            info.instructions.as_deref(),
            Some("# Guide\nUse it.\n\nSigned in as Ada Lovelace.")
        );
        let blank = server_info("mytool", "0.1.0", "G", Some("  "));
        assert_eq!(blank.instructions.as_deref(), Some("G"));
    }

    #[test]
    fn signed_in_name_is_cut_to_the_limit() {
        let long = "x".repeat(500);
        let text = instructions("G", Some(&long));
        assert_eq!(
            text,
            format!("G\n\nSigned in as {}.", "x".repeat(MAX_NAME_CHARS))
        );
    }

    #[test]
    fn usage_returns_the_guide() {
        let r = usage("the guide");
        assert_eq!(r.is_error, Some(false));
        assert_eq!(text_of(&r), "the guide");
    }

    #[test]
    fn start_up_rule() {
        assert!(
            decide(Ok(true), "mytool", false).is_ok(),
            "a session starts it"
        );
        assert!(decide(Ok(true), "mytool", true).is_ok());
        assert!(
            decide(Ok(false), "mytool", true).is_ok(),
            "a saved copy starts it"
        );
        let f = decide(Ok(false), "mytool", false).expect_err("no session, no copy refuses");
        assert_eq!(f.class, "session_expired");
        assert!(f.to_string().contains("`mytool auth login`"));
        let f = decide(Err(Error::NoKeyStore), "mytool", false).expect_err("no key store refuses");
        assert_eq!(f.class, "no_key_store");
        assert!(decide(Err(Error::NoKeyStore), "mytool", true).is_ok());
    }
}
