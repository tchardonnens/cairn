use cairn::brief::{DEFAULT_BUDGET_TOKENS, brief};
use cairn::store::RecallOpts;
use cairn::{db, git, hooks, mcp};
use std::process::ExitCode;

const USAGE: &str = "cairn: knowledge graph memory for AI agents

USAGE:
  cairn serve                   Run the MCP server on stdio
  cairn brief [--budget N]      Print the session brief (N tokens, default 2000)
  cairn recall <query> [--depth N] [--budget N]
  cairn stats                   Counts of entities, facts, relations, stale items
  cairn refresh                 Flag facts stale from git changes since last run
  cairn path                    Print the database path in use
  cairn hook session-start      Claude Code SessionStart hook (reads JSON on stdin)
  cairn hook stop               Claude Code Stop hook (active with CAIRN_NUDGE=1)
  cairn version

ENV:
  CAIRN_DB            Database file (default: <project root>/.cairn/graph.db)
  CAIRN_PROJECT_DIR   Project directory (else $CLAUDE_PROJECT_DIR, else cwd)
  CAIRN_BRIEF_TOKENS  Brief budget for the SessionStart hook
  CAIRN_NUDGE=1       Enable the Stop-hook reminder to save findings";

fn flag(args: &[String], name: &str) -> Option<usize> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

fn positional(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
        } else if a.starts_with("--") {
            skip = true;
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
            let store = hooks::open_store(None)?;
            eprintln!(
                "cairn: serving {}",
                db::resolve_db_path(Some(&store.root)).display()
            );
            mcp::serve(store)?;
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
            if q.is_empty() {
                eprintln!("usage: cairn recall <query>");
                return Ok(ExitCode::from(2));
            }
            let store = hooks::open_store(None)?;
            let d = RecallOpts::default();
            let opts = RecallOpts {
                depth: flag(rest, "--depth")
                    .map(|v| v.min(2) as u8)
                    .unwrap_or(d.depth),
                limit: flag(rest, "--limit").unwrap_or(d.limit),
                budget_tokens: flag(rest, "--budget").unwrap_or(d.budget_tokens),
            };
            println!("{}", store.recall(&q, opts)?);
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
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("cairn: {e}");
            ExitCode::FAILURE
        }
    }
}
