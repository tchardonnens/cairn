use cairn::brief::{DEFAULT_BUDGET_TOKENS, brief};
use cairn::embed::{self, EmbedHandle};
use cairn::search::{Filter, Mode, OneOrMany};
use cairn::store::RecallOpts;
use cairn::{db, git, hooks, mcp};
use std::process::ExitCode;

const USAGE: &str = "cairn: knowledge graph memory for AI agents

USAGE:
  cairn serve                   Run the MCP server on stdio
  cairn brief [--budget N]      Print the session brief (N tokens, default 2000)
  cairn recall [query] [--mode hybrid|exact|keyword|semantic] [--type T] [--namespace NS]
               [--source PATH] [--related-to ID] [--since 7d] [--case-sensitive] [--depth N] [--budget N]
  cairn reindex                 Embed everything not yet embedded (downloads the model if needed)
  cairn stats                   Counts of entities, facts, relations, stale items
  cairn refresh                 Flag facts stale from git changes since last run
  cairn path                    Print the database path in use
  cairn hook session-start      Claude Code SessionStart hook (reads JSON on stdin)
  cairn hook stop               Claude Code Stop hook (active with CAIRN_NUDGE=1)
  cairn version

ENV:
  CAIRN_DB            Database file (default: <project root>/.cairn/graph.db)
  CAIRN_PROJECT_DIR   Project directory (else $CLAUDE_PROJECT_DIR, else cwd)
  CAIRN_BRIEF         SessionStart injection: off (default), stale, full
  CAIRN_BRIEF_TOKENS  Brief budget when CAIRN_BRIEF=full
  CAIRN_EMBED         Embeddings: local (default), http, hash, off
  CAIRN_EMBED_MODEL   Model2Vec repo/folder (local) or model name (http)
  CAIRN_EMBED_URL     OpenAI-compatible embeddings endpoint (http)
  CAIRN_EMBED_API_KEY Bearer token for the endpoint (http)
  CAIRN_MIN_SIM       Minimum cosine similarity for semantic hits (default 0.3)
  CAIRN_NUDGE=1       Enable the Stop-hook reminder to save findings";

fn flag(args: &[String], name: &str) -> Option<usize> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

fn sflag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn positional(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
        } else if a.starts_with("--") {
            skip = a != "--case-sensitive";
        } else {
            out.push(a.as_str());
        }
    }
    out
}

fn run() -> db::Result<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let rest = &args[args.len().min(1)..];
    match cmd {
        "serve" => {
            // The model loads in the background right away; searches skip the semantic
            // channel until it's ready. The store opens on the first tool call, once the
            // client has had a chance to report its workspace (MCP roots).
            let handle = EmbedHandle::load_in_background();
            let open = move |hint: Option<&std::path::Path>| -> db::Result<cairn::store::Store> {
                let store = hooks::open_store(hint)?;
                let path = db::resolve_db_path(hint);
                eprintln!("cairn: serving {}", path.display());
                let notify = embed::spawn_worker(path, store.root.clone(), handle.clone());
                Ok(store.with_embedder(handle.clone()).with_notify(notify))
            };
            mcp::serve(mcp::Server::new(Box::new(open)))?;
        }
        "brief" => {
            let store = hooks::open_store(None)?;
            println!(
                "{}",
                brief(
                    &store,
                    flag(rest, "--budget").unwrap_or(DEFAULT_BUDGET_TOKENS)
                )?
            );
        }
        "recall" => {
            let q = positional(rest).join(" ");
            let filter = Filter {
                types: sflag(rest, "--type")
                    .map(OneOrMany::One)
                    .unwrap_or_default(),
                namespace: sflag(rest, "--namespace"),
                source: sflag(rest, "--source"),
                related_to: sflag(rest, "--related-to"),
                since: sflag(rest, "--since"),
                ..Default::default()
            };
            if q.is_empty() && filter.is_empty() {
                eprintln!(
                    "usage: cairn recall <query> [--mode M] [--type T] [--namespace NS] [--source P] [--since 7d]"
                );
                return Ok(ExitCode::from(2));
            }
            let mode: Mode = match sflag(rest, "--mode") {
                Some(m) => serde_json::from_value(serde_json::Value::String(m))
                    .map_err(|_| "--mode must be hybrid, exact, keyword or semantic")?,
                None => Mode::Hybrid,
            };
            let store = hooks::open_store(None)?.with_embedder(EmbedHandle::load_now());
            store.embed_pending()?;
            let d = RecallOpts::default();
            let opts = RecallOpts {
                depth: flag(rest, "--depth")
                    .map(|v| v.min(2) as u8)
                    .unwrap_or(d.depth),
                limit: flag(rest, "--limit").unwrap_or(d.limit),
                budget_tokens: flag(rest, "--budget").unwrap_or(d.budget_tokens),
                mode,
                filter,
                case_sensitive: rest.iter().any(|a| a == "--case-sensitive"),
            };
            println!("{}", store.recall(&q, opts)?);
        }
        "reindex" => {
            let store = hooks::open_store(None)?.with_embedder(EmbedHandle::load_now());
            match store.embed.state() {
                cairn::embed::EmbedState::Ready(id) => {
                    println!("embedded {} rows with {id}", store.embed_pending()?)
                }
                other => println!("embeddings not available: {other:?}"),
            }
        }
        "stats" => {
            let s = hooks::open_store(None)?.stats()?;
            println!(
                "entities {}  facts {}  relations {}  stale {}",
                s.nodes, s.observations, s.edges, s.stale
            );
        }
        "refresh" => {
            let store = hooks::open_store(None)?;
            println!(
                "flagged {} items stale",
                git::refresh_staleness(&store.conn, &store.root)?
            );
        }
        "path" => println!("{}", db::resolve_db_path(None).display()),
        "hook" => {
            let out = match rest.first().map(String::as_str) {
                Some("session-start") => hooks::session_start(),
                Some("stop") => hooks::stop(),
                _ => {
                    eprintln!("usage: cairn hook <session-start|stop>");
                    return Ok(ExitCode::SUCCESS);
                }
            };
            if let Some(o) = out {
                println!("{o}");
            }
        }
        "version" | "--version" | "-V" => println!("cairn {}", env!("CARGO_PKG_VERSION")),
        "help" | "--help" | "-h" => println!("{USAGE}"),
        other => {
            eprintln!("unknown command `{other}`\n\n{USAGE}");
            return Ok(ExitCode::from(2));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    cairn::config::load();
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("cairn: {e}");
            ExitCode::FAILURE
        }
    }
}
