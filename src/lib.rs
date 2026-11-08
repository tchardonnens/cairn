//! cairn: a low-latency knowledge graph memory for AI agents, served over MCP.
//!
//! - [`store`]: graph writes and the one-call `recall`
//! - [`search`]: hybrid retrieval (exact, keyword, semantic) with metadata filters
//! - [`embed`] / [`vector`]: embeddings and the in-memory vector index
//! - [`index`]: keeps keyword, substring, vocabulary and embedding indexes in sync
//! - [`backup`]: hourly snapshots when memory changed, restore, JSONL export to git
//! - [`brief`]: token-budgeted summary injected at session start
//! - [`git`]: flags facts stale when their source files change
//! - [`mcp`]: synchronous stdio MCP server
//! - [`hooks`]: Claude Code hook entry points
//! - [`pr`]: pull request tracking (state, project, touched entities)
//! - [`attention`]: rules over the graph for what needs doing; [`jobs`]: agents run on them
//! - [`usage`]: how much cairn gets used (graph activity, session logs)
//! - [`ui`]: local web UI to see and edit the graph (`cairn ui`)
//! - [`hosted`]: MCP over HTTP, one SQLite file per tenant (`cairn serve --http`)

pub mod activity;
pub mod attention;
pub mod backup;
pub mod brief;
pub mod config;
pub mod db;
pub mod embed;
pub mod git;
pub mod hooks;
pub mod hosted;
pub mod index;
pub mod jobs;
pub mod latent;
pub mod mcp;
pub mod oauth;
pub mod pr;
pub mod search;
pub mod store;
pub mod ui;
pub mod usage;
pub mod util;
pub mod vector;

/// Log a line to stderr, ignoring write errors. Long-running paths (the MCP server,
/// the UI, background threads) must never panic because a host closed stderr.
pub fn log(msg: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr().lock(), "cairn: {msg}");
}
