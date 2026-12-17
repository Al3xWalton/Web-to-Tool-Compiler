//! `__name__`: the command line for __App__. The app's own commands sit
//! beside the kit's `auth`, `update` and `mcp install`, and every failure
//! goes through the kit's reporting.

use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::Duration;

use app_api::{
    Client, GUIDE, Session, TOOL, base_url, load_session, mcp_tools, session_from_capture, sign_in,
};
use clap::{Parser, Subcommand};
use serde_json::json;
use w2t_kit::build::BuildInfo;
use w2t_kit::cli::{
    self, AuthCommand, McpCommand, OutputArgs, UpdateArgs, print_result, print_untrusted,
    report_failure,
};
use w2t_kit::error::Result;
use w2t_kit::install::sibling_mcp_path;
use w2t_kit::session::SessionStore;
use w2t_kit::signin::{self, Options};

/// The build: its version, and where it came from (stamped by `build.rs`).
static BUILD: BuildInfo = w2t_kit::build_info!();
static VERSION: LazyLock<String> = LazyLock::new(|| BUILD.version_line());

// FILL: one line saying what the tool does, for `--help`.
/// Read __App__ from the command line.
#[derive(Debug, Parser)]
#[command(name = "__name__", version = &**VERSION, about = "Read __App__ from the command line", after_long_help = GUIDE)]
struct Cli {
    #[command(flatten)]
    output: OutputArgs,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    // ---- the app's commands ------------------------------------------------
    // FILL: replace `whoami` with the app's real commands, one per read. Keep
    // each one in step with a tool in the MCP server and a name in `READ_TOOLS`.
    /// Show who is signed in.
    Whoami,

    // ---- the kit's commands, unchanged --------------------------------------
    /// Sign in, check or remove the session.
    #[command(subcommand)]
    Auth(AuthCommand),
    /// Check for a newer build; --apply installs it.
    Update(UpdateArgs),
    /// Print the guide to the tool.
    Usage,
    /// Add the MCP server to an agent.
    #[command(subcommand)]
    Mcp(McpCommand),
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let json = cli.output.json;
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => ExitCode::from(report_failure(
            &mut std::io::stdout(),
            &mut std::io::stderr(),
            json,
            TOOL,
            &e,
        )),
    }
}

async fn run(cli: Cli) -> Result<()> {
    let json = cli.output.json;
    let mut out = std::io::stdout();
    let store = SessionStore::new(TOOL);
    match cli.command {
        Command::Whoami => {
            let client = Client::new(&base_url())?;
            let session = load_session(&store, &client).await?;
            let who = client.whoami(session.auth()).await?;
            print_untrusted(&mut out, json, &who, &who.name);
        }
        Command::Auth(AuthCommand::Login { timeout }) => {
            let base = base_url();
            let options = Options::new().timeout(Duration::from_secs(timeout));
            let captured = signin::run(&sign_in(&base)?, &options, cli::progress).await?;
            // FILL: if the app has no read that says who is signed in, drop the
            // call: save `Session::new(None, ..)` and print "Signed in." instead.
            let mut session = session_from_capture(&captured, None)?;
            let who = Client::new(&base)?.whoami(session.auth()).await?;
            session.user = Some(who.name.clone());
            store.save(&session)?;
            let human = cli::signed_in_line(&who.name);
            print_result(
                &mut out,
                json,
                &json!({"signed_in": true, "user": who.name}),
                &human,
            );
            if let Some(warning) = cli::profile_warning(&captured) {
                cli::progress(warning);
            }
        }
        Command::Auth(AuthCommand::Status) => {
            // The expiry comes from the session itself; no session, no expiry.
            let expires_at = store.load::<Session>().ok().and_then(|s| s.expires_at);
            cli::auth_status(&mut out, json, TOOL, &store, expires_at)?;
        }
        Command::Auth(AuthCommand::Logout) => cli::auth_logout(&mut out, json, &store)?,
        Command::Update(args) => {
            cli::update(&mut out, json, &BUILD, app_api::UPDATE_STEPS, args.apply)?;
        }
        Command::Usage => {
            print_result(&mut out, json, &json!({"guide": GUIDE}), GUIDE);
        }
        Command::Mcp(McpCommand::Install { client }) => {
            cli::mcp_install(
                &mut out,
                &mut std::io::stderr(),
                json,
                TOOL,
                client,
                &sibling_mcp_path(TOOL)?,
                &mcp_tools(),
            );
        }
    }
    Ok(())
}
