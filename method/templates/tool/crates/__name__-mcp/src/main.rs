//! `__name__-mcp`: the MCP server for __App__. The same reads as the CLI,
//! results marked untrusted, failures with a class and a next step, and no
//! sign-in of its own.

use std::process::ExitCode;
use std::sync::Arc;

use app_api::{Client, GUIDE, Session, TOOL, Whoami, connect, load_session};
use rmcp::handler::server::tool::schema_for_output;
use rmcp::model::{CallToolResult, ServerConfig};
use rmcp::{ServiceExt, tool, tool_handler, tool_router};
use serde_json::json;
use tokio::sync::Mutex;
use w2t_kit::build::BuildInfo;
use w2t_kit::error::Error;
use w2t_kit::mcp::{self, check_start, failure, success, untrusted};
use w2t_kit::session::SessionStore;
use w2t_kit::update::check_build;

/// The build: its version, and where it came from (stamped by `build.rs`).
static BUILD: BuildInfo = w2t_kit::build_info!();

// FILL: a tool that takes arguments gets an args struct like this one. The
// schema derive comes through rmcp, so no `schemars` dependency is needed, but
// the derive names `schemars` itself, so import it from rmcp first:
//
//     use rmcp::schemars;
//
//     /// Which thing.
//     #[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
//     struct ThingArgs {
//         /// The thing's id, from the listing.
//         id: u32,
//     }
//
// then take it as `Parameters(args): Parameters<ThingArgs>` (from
// `rmcp::handler::server::wrapper::Parameters`).

/// The server: where the session is kept, the app's client and the name to
/// greet the agent with.
struct Server {
    store: SessionStore,
    client: Client,
    user: Option<String>,
    /// Calls that use the session run one at a time, so a tool that renews it
    /// never has two calls spend one refresh token.
    session_calls: Arc<Mutex<()>>,
}

// Every tool is read-only: `read_only_hint` true, `destructive_hint` false.
// The server's tests check each one against the kit's `read_only_annotations()`
// and the list against `app_api::READ_TOOLS`.
#[tool_router]
impl Server {
    /// Who is signed in.
    #[tool(
        description = "Report whether a __name__ session is saved, who it belongs to and when it expires. Call first in a long job.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn auth_status(&self) -> CallToolResult {
        let _one_at_a_time = self.session_calls.lock().await;
        match self.store.load::<Session>() {
            Ok(s) => success(&json!({
                "signed_in": true,
                "user": s.user,
                "expires_at": s.expires_at,
            })),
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
        description = "Return the steps to update __name__, and say whether a newer build exists if that can be checked (the tool has no remote, so usually it cannot). It never installs. Call when the user asks to update, or a tool seems missing.",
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
            tokio::task::spawn_blocking(|| check_build(&BUILD, app_api::UPDATE_STEPS)).await;
        match checked {
            Ok(status) => success(&json!({
                "installed": BUILD.version_line(),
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

    // FILL: replace `whoami` with the app's real tools (and add each name to
    // `READ_TOOLS` in the api crate). Keep the shape: the annotations, an
    // `output_schema` for the result type, `untrusted` for third-party text
    // and `failure` for errors, so the result carries class, reason and next.
    /// Who the app says is signed in.
    #[tool(
        description = "Show the name __App__ gives the signed-in user (third-party text).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        ),
        output_schema = schema_for_output::<Whoami>()
    )]
    async fn whoami(&self) -> CallToolResult {
        let _one_at_a_time = self.session_calls.lock().await;
        let result = async {
            let session = load_session(&self.store, &self.client).await?;
            self.client.whoami(session.auth()).await
        }
        .await;
        match result {
            Ok(who) => untrusted(&who),
            Err(e) => failure(TOOL, &e),
        }
    }
}

#[tool_handler]
impl rmcp::ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        mcp::server_info(TOOL, &BUILD.version_line(), GUIDE, self.user.as_deref())
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    // `--version` answers and exits: without it the server would wait on stdin.
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{TOOL}-mcp {}", BUILD.version_line());
        return ExitCode::SUCCESS;
    }
    // The server never signs in: with no session it exits before the
    // handshake, stdout untouched, with the login instruction on stderr.
    // FILL: if the tool keeps a saved copy to answer from, pass `true`.
    let store = SessionStore::new(TOOL);
    if let Err(f) = check_start(&store, TOOL, false) {
        eprintln!("{TOOL}-mcp: {f}");
        return ExitCode::FAILURE;
    }
    match serve(store).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{TOOL}-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(store: SessionStore) -> Result<(), Box<dyn std::error::Error>> {
    let user = store.load::<Session>().ok().and_then(|s| s.user);
    let server = Server {
        store,
        client: connect()?,
        user,
        session_calls: Arc::new(Mutex::new(())),
    };
    let running = server.serve(rmcp::transport::stdio()).await?;
    running.waiting().await?;
    Ok(())
}
