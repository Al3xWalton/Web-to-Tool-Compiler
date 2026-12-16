//! `mcp install --client claude|codex|cursor`: prints the exact registration
//! of a tool's MCP server with an agent client.
//!
//! It only prints. It never writes a client's config file and never runs the
//! client, so the user (or the agent they ask) applies it deliberately.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde_json::json;

use crate::error::{Error, Result};

/// An agent client the registration can be printed for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    /// Claude Code, registered with `claude mcp add`.
    Claude,
    /// Codex, registered in `~/.codex/config.toml`.
    Codex,
    /// Cursor, registered in `~/.cursor/mcp.json`.
    Cursor,
}

impl FromStr for Client {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "cursor" => Ok(Self::Cursor),
            other => Err(Error::Input(format!(
                "Unknown client `{other}`; the clients are claude, codex and cursor"
            ))),
        }
    }
}

/// One tool of the MCP server, as far as registration cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTool {
    /// The tool's name as the server lists it.
    pub name: String,
    /// True if the tool only reads. Codex may run it without asking.
    pub read_only: bool,
}

impl McpTool {
    /// A tool called `name`.
    #[must_use]
    pub fn new(name: &str, read_only: bool) -> Self {
        Self {
            name: name.to_owned(),
            read_only,
        }
    }
}

/// The `<tool>-mcp` binary next to the running executable, where
/// `make install` puts it.
///
/// # Errors
/// [`Error::Input`] if the running executable's path is unknown.
pub fn sibling_mcp_path(tool: &str) -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .map_err(|e| Error::Input(format!("Could not find this program's own path: {e}")))?;
    let exe = exe.canonicalize().unwrap_or(exe);
    Ok(exe.with_file_name(format!("{tool}-mcp")))
}

/// The registration text for `client`: `tool` is the tool's name (also the
/// MCP server's name), `mcp_binary` the path of its `-mcp` binary and
/// `tools` the MCP tools it serves.
#[must_use]
pub fn registration(client: Client, tool: &str, mcp_binary: &Path, tools: &[McpTool]) -> String {
    let path = mcp_binary.to_string_lossy();
    match client {
        Client::Claude => format!(
            "claude mcp add --scope user {} -- {}",
            shell_quote(tool),
            shell_quote(&path)
        ),
        Client::Codex => codex(tool, &path, tools),
        Client::Cursor => {
            let config = json!({"mcpServers": {tool: {"command": path}}});
            let text = serde_json::to_string_pretty(&config).unwrap_or_default();
            format!("Add to ~/.cursor/mcp.json:\n\n{text}")
        }
    }
}

/// Codex's `config.toml` snippet. Per-tool `approval_mode` (Codex 0.177):
/// `approve` never asks and `prompt` always asks. Read-only tools are
/// approved; every other tool prompts, because it can change something in
/// the user's account.
fn codex(tool: &str, path: &str, tools: &[McpTool]) -> String {
    let server = toml_key(tool);
    let mut text = format!(
        "Add to ~/.codex/config.toml:\n\n[mcp_servers.{server}]\ncommand = {}",
        toml_string(path)
    );
    text.push_str("\n\n# Read-only tools run without asking; any other tool asks first.");
    for t in tools {
        let mode = if t.read_only { "approve" } else { "prompt" };
        text.push_str(&format!(
            "\n\n[mcp_servers.{server}.tools.{}]\napproval_mode = \"{mode}\"",
            toml_key(&t.name)
        ));
    }
    text
}

/// POSIX single-quotes `s`, so a path with spaces or quotes survives a shell.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A TOML basic string. JSON string escapes are valid TOML ones.
fn toml_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// A TOML table key: bare when it can be, quoted otherwise.
fn toml_key(s: &str) -> String {
    let bare = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if bare { s.to_owned() } else { toml_string(s) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<McpTool> {
        vec![
            McpTool::new("notes", true),
            McpTool::new("delete_note", false),
        ]
    }

    #[test]
    fn claude_quotes_the_path_and_names_the_scope() {
        let out = registration(Client::Claude, "demo", Path::new("/a b/demo-mcp"), &tools());
        assert_eq!(out, "claude mcp add --scope user 'demo' -- '/a b/demo-mcp'");
        let odd = registration(
            Client::Claude,
            "demo",
            Path::new("/it's/demo-mcp"),
            &tools(),
        );
        assert!(odd.ends_with(r"-- '/it'\''s/demo-mcp'"), "{odd}");
    }

    #[test]
    fn codex_approves_read_only_tools_and_prompts_for_the_rest() {
        let out = registration(Client::Codex, "demo", Path::new("/a b/demo-mcp"), &tools());
        assert!(out.starts_with("Add to ~/.codex/config.toml:\n\n"));
        assert!(out.contains("[mcp_servers.demo]\ncommand = \"/a b/demo-mcp\"\n"));
        assert!(out.contains("[mcp_servers.demo.tools.notes]\napproval_mode = \"approve\""));
        assert!(out.contains("[mcp_servers.demo.tools.delete_note]\napproval_mode = \"prompt\""));
        assert!(!out.contains("default_tools_approval_mode"));
        // The comment sits above the sub-tables.
        let comment = out.find("# Read-only tools").expect("comment");
        assert!(comment < out.find("[mcp_servers.demo.tools.").expect("tables"));
    }

    #[test]
    fn codex_quotes_keys_and_paths_that_need_it() {
        let t = [McpTool::new("odd name", true)];
        let out = registration(Client::Codex, "my.tool", Path::new("/q\"x/mcp"), &t);
        assert!(out.contains("[mcp_servers.\"my.tool\"]"));
        assert!(out.contains("command = \"/q\\\"x/mcp\""));
        assert!(out.contains("[mcp_servers.\"my.tool\".tools.\"odd name\"]"));
    }

    #[test]
    fn cursor_prints_valid_json_with_the_path_intact() {
        let out = registration(Client::Cursor, "demo", Path::new("/a b/demo-mcp"), &tools());
        let json = out
            .strip_prefix("Add to ~/.cursor/mcp.json:\n\n")
            .expect("heading");
        let value: serde_json::Value = serde_json::from_str(json).expect("valid json");
        assert_eq!(
            value["mcpServers"]["demo"]["command"],
            serde_json::json!("/a b/demo-mcp")
        );
    }

    #[test]
    fn clients_parse_and_an_unknown_one_is_an_input_error() {
        assert_eq!("claude".parse::<Client>().ok(), Some(Client::Claude));
        assert_eq!("codex".parse::<Client>().ok(), Some(Client::Codex));
        assert_eq!("cursor".parse::<Client>().ok(), Some(Client::Cursor));
        let err = "vim".parse::<Client>().expect_err("unknown client");
        assert_eq!(err.class(), "input");
        assert!(err.to_string().contains("`vim`"));
    }

    #[test]
    fn the_sibling_path_is_named_after_the_tool() {
        let p = sibling_mcp_path("demo").expect("exe path");
        assert_eq!(p.file_name().and_then(|n| n.to_str()), Some("demo-mcp"));
    }
}
