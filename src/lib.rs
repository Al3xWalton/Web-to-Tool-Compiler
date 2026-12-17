//! w2t-kit: the parts every tool w2t builds shares.
//!
//! A built tool (its `-api`, `-cli` and `-mcp` crates) depends on this crate
//! for sign-in, the session, MCP conventions and the family commands, and
//! writes only what is specific to its app.
//!
//! The crate is empty for now; its modules arrive in Phase 1.

pub mod build;
pub mod cli;
pub mod error;
pub mod install;
pub mod mcp;
pub mod session;
pub mod signin;
pub mod update;
