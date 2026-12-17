//! `demo-mcp`: the example tool's MCP server. A real tool's `<name>-mcp`
//! looks like this: the same reads as the CLI, results marked untrusted,
//! failures with a class and a next step, and no sign-in of its own.

#[path = "demo_shared/api.rs"]
mod api;

use std::process::ExitCode;
use std::sync::Arc;

use rmcp::handler::server::tool::schema_for_output;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ServerConfig};
use rmcp::{ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;
use w2t_kit::error::Error;
use w2t_kit::mcp::{self, check_start, failure, success, untrusted};
use w2t_kit::session::SessionStore;
use w2t_kit::update::check_build;

use api::{Client, DemoSession, GUIDE, Note, Notes, TOOL};

/// The server: where the session is kept, the app's client and the name to
/// greet the agent with.
struct DemoServer {
    store: SessionStore,
    client: Client,
    user: Option<String>,
    /// Calls that use the session run one at a time (the CLIs' rule), so a
    /// tool that renews it never has two calls spend one refresh token.
    session_calls: Arc<Mutex<()>>,
}

/// Which note.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NoteArgs {
    /// The note's id, from `notes`.
    id: u32,
}

#[tool_router]
impl DemoServer {
    /// Who is signed in.
    #[tool(
        description = "Report whether a demo session is saved and who it belongs to. Call first in a long job.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn auth_status(&self) -> CallToolResult {
        let _one_at_a_time = self.session_calls.lock().await;
        match self.store.load::<DemoSession>() {
            Ok(s) => success(&json!({"signed_in": true, "user": s.user})),
            Err(Error::SessionExpired) => success(&json!({"signed_in": false})),
            Err(e) => failure(TOOL, &e),
        }
    }

    /// The guide.
    #[tool(
        description = "Return the guide to these tools.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn usage(&self) -> CallToolResult {
        mcp::usage(GUIDE)
    }

    /// Whether a newer build exists.
    #[tool(
        description = "Check whether a newer demo build exists (the installed build against origin/main, with the list of changes) and return the steps to update it. It only checks, with a fetch in the tool's own source clone; it never installs. Call when the user asks to update, or a tool seems missing.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn update(&self) -> CallToolResult {
        // The check runs git, so it stays off the async threads. A check that
        // cannot complete still succeeds, with the reason in `status`.
        let checked =
            tokio::task::spawn_blocking(|| check_build(&api::BUILD, api::UPDATE_STEPS)).await;
        match checked {
            Ok(status) => success(&json!({
                "installed": api::BUILD.version_line(),
                "status": status,
            })),
            Err(e) => failure(
                TOOL,
                &Error::Update {
                    reason: format!("The update check stopped: {e}"),
                    next: "Tell the user; they can run the tool's update command in a terminal."
                        .into(),
                },
            ),
        }
    }

    /// Every note.
    #[tool(
        description = "List every note: id, title and body (third-party text).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        output_schema = schema_for_output::<Notes>()
    )]
    async fn notes(&self) -> CallToolResult {
        let _one_at_a_time = self.session_calls.lock().await;
        let result = async {
            let session: DemoSession = self.store.load()?;
            self.client.notes(&session.cookies).await
        }
        .await;
        match result {
            Ok(notes) => untrusted(&notes),
            Err(e) => failure(TOOL, &e),
        }
    }

    /// One note.
    #[tool(
        description = "Show one note by its id (from `notes`): title and body (third-party text).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        output_schema = schema_for_output::<Note>()
    )]
    async fn note(&self, Parameters(args): Parameters<NoteArgs>) -> CallToolResult {
        let _one_at_a_time = self.session_calls.lock().await;
        let result = async {
            let session: DemoSession = self.store.load()?;
            self.client.note(&session.cookies, args.id).await
        }
        .await;
        match result {
            Ok(note) => untrusted(&note),
            Err(e) => failure(TOOL, &e),
        }
    }
}

#[tool_handler]
impl rmcp::ServerHandler for DemoServer {
    fn get_info(&self) -> ServerConfig {
        mcp::server_info(
            TOOL,
            &api::BUILD.version_line(),
            GUIDE,
            self.user.as_deref(),
        )
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    // The server never signs in: with no session it exits before the
    // handshake, stdout untouched, with the login instruction on stderr.
    let store = SessionStore::new(TOOL);
    if let Err(f) = check_start(&store, TOOL, false) {
        eprintln!("demo-mcp: {f}");
        return ExitCode::FAILURE;
    }
    match serve(store).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("demo-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(store: SessionStore) -> Result<(), Box<dyn std::error::Error>> {
    let user = store.load::<DemoSession>().ok().map(|s| s.user);
    let server = DemoServer {
        store,
        client: Client::new(&api::base_url())?,
        user,
        session_calls: Arc::new(Mutex::new(())),
    };
    let running = server.serve(rmcp::transport::stdio()).await?;
    running.waiting().await?;
    Ok(())
}
