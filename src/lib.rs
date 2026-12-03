//! cairn: a low-latency knowledge graph memory for AI agents, served over MCP.
//!
//! - [`store`]: graph writes and the one-call `recall`
//! - [`search`]: hybrid retrieval (exact, keyword, semantic) with metadata filters
//! - [`embed`] / [`vector`]: embeddings and the in-memory vector index; [`hub`]: model downloads; [`bert`]: the bge encoder
//! - [`index`]: keeps keyword, substring, vocabulary and embedding indexes in sync
//! - [`backup`]: hourly snapshots when memory changed, restore, JSONL export to git
//! - [`brief`]: token-budgeted summary injected at session start
//! - [`git`]: flags facts stale when their source files change
//! - [`mcp`]: synchronous stdio MCP server
//! - [`hooks`]: Claude Code hook entry points
//! - [`pr`]: pull request tracking (state, project, touched entities)
//! - [`history`]: keyword search over raw agent session transcripts

pub mod backup;
pub mod bert;
pub mod brief;
pub mod config;
#[cfg(unix)]
pub mod daemon;
pub mod db;
pub mod decision;
pub mod embed;
pub mod git;
pub mod history;
pub mod hooks;
pub mod hub;
pub mod index;
pub mod mcp;
pub mod migrate;
pub mod pr;
pub mod relation_search;
pub mod search;
pub mod store;
pub mod util;
pub mod vector;

/// Log a line to stderr, ignoring write errors. Long-running paths (the MCP server,
/// background threads) must never panic because a host closed stderr.
pub fn log(msg: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr().lock(), "cairn: {msg}");
}
