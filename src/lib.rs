//! w2t-kit: the parts every tool w2t builds shares.
//!
//! A built tool (its `-api`, `-cli` and `-mcp` crates) depends on this crate
//! for sign-in, the session, MCP conventions and the family commands, and
//! writes only what is specific to its app.
//!
//! `build` and `error` are always compiled. Every other module is behind the
//! default-on `runtime` feature, so a build script can depend on the kit with
//! `default-features = false` and compile only the version stamp.

pub mod build;
#[cfg(feature = "runtime")]
pub mod cli;
pub mod error;
#[cfg(feature = "runtime")]
pub mod index;
#[cfg(feature = "runtime")]
pub mod install;
#[cfg(feature = "runtime")]
pub mod mcp;
#[cfg(feature = "runtime")]
pub mod session;
#[cfg(feature = "runtime")]
pub mod signin;
#[cfg(feature = "runtime")]
pub mod update;
