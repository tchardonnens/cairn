//! cairn: a low-latency knowledge graph memory for AI agents, served over MCP.
//!
//! - [`store`]: graph writes and the one-call `recall`
//! - [`brief`]: token-budgeted summary injected at session start
//! - [`git`]: flags facts stale when their source files change
//! - [`mcp`]: synchronous stdio MCP server
//! - [`hooks`]: Claude Code hook entry points

pub mod brief;
pub mod db;
pub mod git;
pub mod hooks;
pub mod mcp;
pub mod store;
pub mod util;
