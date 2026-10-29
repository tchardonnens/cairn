//! cairn: a low-latency knowledge graph memory for AI agents, served over MCP.
//!
//! - [`store`]: graph writes and the one-call `recall`
//! - [`search`]: hybrid retrieval (exact, keyword, semantic) with metadata filters
//! - [`embed`] / [`vector`]: embeddings and the in-memory vector index
//! - [`index`]: keeps keyword, substring, vocabulary and embedding indexes in sync
//! - [`brief`]: token-budgeted summary injected at session start
//! - [`git`]: flags facts stale when their source files change
//! - [`mcp`]: synchronous stdio MCP server
//! - [`hooks`]: Claude Code hook entry points

pub mod brief;
pub mod config;
pub mod db;
pub mod embed;
pub mod git;
pub mod hooks;
pub mod index;
pub mod mcp;
pub mod search;
pub mod store;
pub mod util;
pub mod vector;
