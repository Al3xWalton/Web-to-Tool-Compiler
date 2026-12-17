//! `demo`: the example tool's command line. A real tool's `<name>-cli`
//! looks like this: its own commands beside the kit's `auth`, `update` and
//! `mcp install`, with every failure going through the kit's reporting.

#[path = "demo_shared/api.rs"]
mod api;
#[path = "demo_shared/login.rs"]
mod login;

use std::process::ExitCode;
use std::sync::LazyLock;
use std::time::Duration;

use clap::{Parser, Subcommand};
use serde_json::json;
use w2t_kit::cli::{
    self, AuthCommand, McpCommand, OutputArgs, UpdateArgs, print_result, print_untrusted,
    report_failure,
};
use w2t_kit::error::Result;
use w2t_kit::install::{McpTool, sibling_mcp_path};
use w2t_kit::session::SessionStore;
use w2t_kit::signin::{self, Options};

use api::{Client, DemoSession, GUIDE, READ_TOOLS, TOOL};

static VERSION: LazyLock<String> = LazyLock::new(|| api::BUILD.version_line());

/// Read the notes in the demo app.
#[derive(Debug, Parser)]
#[command(name = "demo", version = &**VERSION, about = "Read the notes in the demo app", after_long_help = GUIDE)]
struct Cli {
    #[command(flatten)]
    output: OutputArgs,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List every note.
    Notes,
    /// Show one note.
    Note {
        /// The note's id, from `notes`.
        id: u32,
    },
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
        Command::Notes => {
            let session: DemoSession = store.load()?;
            let notes = Client::new(&api::base_url())?
                .notes(&session.cookies)
                .await?;
            let human: Vec<String> = notes
                .notes
                .iter()
                .map(|n| format!("{}  {}\n    {}", n.id, n.title, n.body))
                .collect();
            print_untrusted(&mut out, json, &notes, &human.join("\n"));
        }
        Command::Note { id } => {
            let session: DemoSession = store.load()?;
            let note = Client::new(&api::base_url())?
                .note(&session.cookies, id)
                .await?;
            let human = format!("{}  {}\n{}", note.id, note.title, note.body);
            print_untrusted(&mut out, json, &note, &human);
        }
        Command::Auth(AuthCommand::Login { timeout }) => {
            let base = api::base_url();
            let options = Options::new().timeout(Duration::from_secs(timeout));
            let captured = signin::run(&login::sign_in(&base)?, &options, cli::progress).await?;
            let user = Client::new(&base)?.me(&captured.cookies).await?;
            store.save(&DemoSession {
                user: user.clone(),
                cookies: captured.cookies.clone(),
            })?;
            let human = cli::signed_in_line(&user);
            print_result(
                &mut out,
                json,
                &json!({"signed_in": true, "user": user}),
                &human,
            );
            if let Some(warning) = cli::profile_warning(&captured) {
                cli::progress(warning);
            }
        }
        Command::Auth(AuthCommand::Status) => {
            cli::auth_status(&mut out, json, TOOL, &store, None)?;
        }
        Command::Auth(AuthCommand::Logout) => cli::auth_logout(&mut out, json, &store)?,
        Command::Update(args) => {
            cli::update(&mut out, json, &api::BUILD, api::UPDATE_STEPS, args.apply)?;
        }
        Command::Usage => {
            print_result(&mut out, json, &json!({"guide": GUIDE}), GUIDE);
        }
        Command::Mcp(McpCommand::Install { client }) => {
            let tools: Vec<McpTool> = READ_TOOLS.iter().map(|t| McpTool::new(t, true)).collect();
            cli::mcp_install(
                &mut out,
                &mut std::io::stderr(),
                json,
                TOOL,
                client,
                &sibling_mcp_path(TOOL)?,
                &tools,
            );
        }
    }
    Ok(())
}
