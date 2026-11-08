use cairn::brief::{DEFAULT_BUDGET_TOKENS, brief};
use cairn::embed::{self, EmbedHandle};
use cairn::search::{Filter, Mode, OneOrMany};
use cairn::store::RecallOpts;
use cairn::{db, git, hooks, hosted, mcp};
use std::process::ExitCode;

const USAGE: &str = "cairn: knowledge graph memory for AI agents

USAGE:
  cairn serve                   Run the MCP server on stdio
  cairn serve --http ADDR       Hosted MCP over HTTP (e.g. 0.0.0.0:8080), one graph per tenant:
                                tokens from CAIRN_TOKENS_FILE (lines of tenant:token), data in
                                CAIRN_DATA/tenants/<tenant>/graph.db. Put TLS in front of it.
  cairn brief [--budget N]      Print the session brief (N tokens, default 2000)
  cairn recall [query] [--mode hybrid|exact|keyword|semantic] [--type T] [--namespace NS]
               [--source PATH] [--related-to ID] [--since 7d] [--case-sensitive] [--depth N] [--budget N]
  cairn reindex                 Embed everything not yet embedded (downloads the model if needed)
  cairn ui [--port N] [--open] [--no-jobs]
                                Browse and edit the graph in a local web page (default port 7878);
                                also runs queued agent jobs and keeps PR state fresh
  cairn next                    What needs attention: failing CI, conflicts, reviews, stalled work
  cairn run <KEY>               Queue an agent job on an item from `cairn next`
  cairn dismiss <KEY>           Hide an item from `cairn next` until its reason changes
  cairn jobs [list]             Agent jobs, newest first
  cairn jobs show <ID>          A job's prompt and log
  cairn jobs cancel <ID>        Cancel a queued or running job
  cairn jobs work               Run queued jobs in the foreground until none are left
  cairn stats                   Counts of entities, facts, relations, stale items
  cairn refresh                 Flag facts stale from git changes since last run
  cairn path                    Print the database path in use
  cairn hook session-start      Claude Code SessionStart hook (reads JSON on stdin)
  cairn hook stop               Claude Code Stop hook (active with CAIRN_NUDGE=1)
  cairn hook post-tool-use      Records pull requests the agent acts on (reads JSON on stdin)
  cairn backup                  Snapshot this project's graph now
  cairn backup list             Snapshots of this project's graph, newest first
  cairn backup restore <FILE|latest>  Restore a snapshot (the current graph is snapshotted first)
  cairn export [--out FILE]     The graph as JSON lines (entities, facts, relations; with history)
  cairn pr list [--all]         Pull requests tracked for this project, by state
  cairn pr record <PR> [-R o/r] Track a PR now: URL, number or branch (uses gh when present)
  cairn pr sync                 Re-check open PRs with gh (also runs in the background at session start)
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
  CAIRN_NUDGE=1       Enable the Stop-hook reminder to save findings
  CAIRN_BACKUP=off    Disable automatic hourly backups
  CAIRN_BACKUP_DIR    Backup folder (default ~/.local/share/cairn/backups)
  CAIRN_BACKUP_EVERY  Minimum time between automatic backups (default 1h; 30m, 6h, 1d...)
  CAIRN_BACKUP_GIT    Git repository for readable JSONL history, committed at each backup
  CAIRN_JOB_CMD       Agent command for jobs; {cwd} is the directory, the prompt comes on stdin
                      (default: codex exec --skip-git-repo-check --cd {cwd} -)
  CAIRN_JOBS_MAX      Concurrent agent jobs (default 1)
  CAIRN_REPOS         Folders holding repository clones, colon-separated (default ~/Dev:~/src:~/code)
  CAIRN_FOCUS_EVERY   How often `cairn ui` refreshes focuses with an agent job (default off; e.g. 4h)";

fn flag(args: &[String], name: &str) -> Option<usize> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
}

fn open_browser(url: &str) {
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(cmd)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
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
            skip = !matches!(a.as_str(), "--case-sensitive" | "--open");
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
        "serve" if sflag(rest, "--http").is_some() => {
            let addr = sflag(rest, "--http").expect("checked");
            let oauth = cairn::oauth::Oauth::from_env()?;
            // The tokens file is optional once OAuth is on: either lock is enough.
            let tokens_file = std::env::var_os("CAIRN_TOKENS_FILE")
                .filter(|f| oauth.is_none() || std::path::Path::new(f).exists());
            let tokens = match &tokens_file {
                Some(f) => std::fs::read_to_string(f)
                    .map_err(|e| e.to_string())
                    .and_then(|t| hosted::parse_tokens(&t))
                    .map_err(|e| format!("{}: {e}", std::path::Path::new(f).display()))?,
                None if oauth.is_some() => Vec::new(),
                None => {
                    eprintln!("cairn serve --http needs CAIRN_TOKENS_FILE or CAIRN_OAUTH_ISSUER");
                    return Ok(ExitCode::from(2));
                }
            };
            if oauth.is_some() {
                cairn::log(format_args!("oauth on, {} static tokens", tokens.len()));
            }
            let data = std::env::var_os("CAIRN_DATA")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(db::data_dir);
            let listener = std::net::TcpListener::bind(&addr)?;
            hosted::serve(
                listener,
                data,
                hosted::Auth { tokens, oauth },
                EmbedHandle::load_in_background(),
                |url| cairn::log(format_args!("hosted MCP on {url}")),
            )?;
        }
        "serve" => {
            // The model loads in the background right away; searches skip the semantic
            // channel until it's ready. The store opens on the first tool call, once the
            // client has had a chance to report its workspace (MCP roots).
            let handle = EmbedHandle::load_in_background();
            let open = move |hint: Option<&std::path::Path>| -> db::Result<cairn::store::Store> {
                let store = hooks::open_store(hint)?;
                let path = db::resolve_db_path(hint);
                cairn::log(format_args!("serving {}", path.display()));
                cairn::backup::spawn_automatic(path.clone(), store.root.clone());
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
        "ui" => {
            let store = hooks::open_store(None)?;
            let db_path = db::resolve_db_path(None);
            let handle = EmbedHandle::load_in_background();
            cairn::backup::spawn_automatic(db_path.clone(), store.root.clone());
            if !rest.iter().any(|a| a == "--no-jobs") {
                cairn::jobs::spawn_runner(db_path.clone(), store.root.clone());
            }
            let notify = embed::spawn_worker(db_path.clone(), store.root.clone(), handle.clone());
            let store = store.with_embedder(handle).with_notify(notify);
            let listener = cairn::ui::bind(flag(rest, "--port").map(|p| p as u16).unwrap_or(7878))?;
            let open = rest.iter().any(|a| a == "--open");
            let project = store.root.display().to_string();
            cairn::ui::run(store, listener, db_path.clone(), |url| {
                // Status output must never take the server down: if stdout is a closed
                // pipe (`cairn ui | head -1`, a terminal gone away), ignore the error
                // rather than panicking like println! would.
                use std::io::Write as _;
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "cairn ui: {url}");
                let _ = writeln!(out, "  project {project}");
                let _ = writeln!(out, "  graph   {}", db_path.display());
                let _ = writeln!(out, "Press Ctrl+C to stop.");
                let _ = out.flush();
                if open {
                    open_browser(url);
                }
            })?;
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
                Some("post-tool-use") => hooks::post_tool_use(),
                _ => {
                    eprintln!("usage: cairn hook <session-start|stop|post-tool-use>");
                    return Ok(ExitCode::SUCCESS);
                }
            };
            if let Some(o) = out {
                println!("{o}");
            }
        }
        "pr" => return pr_command(rest),
        "next" => {
            let store = hooks::open_store(None)?;
            let items = cairn::attention::items(&store)?;
            if items.is_empty() {
                println!("Nothing needs attention.");
            }
            for i in items {
                println!(
                    "{} {} · {}: {}{}\n    {}",
                    ["!!", "! ", "  "][i.severity.min(2) as usize],
                    i.label,
                    i.name,
                    i.reason,
                    i.url.map(|u| format!(" ({u})")).unwrap_or_default(),
                    if i.runnable {
                        format!("cairn run {}", i.key)
                    } else {
                        format!("cairn dismiss {}", i.key)
                    }
                );
            }
        }
        "run" | "dismiss" => {
            let store = hooks::open_store(None)?;
            let Some(key) = rest.first() else {
                eprintln!("usage: cairn {cmd} <KEY>   (keys come from `cairn next`)");
                return Ok(ExitCode::from(2));
            };
            if cmd == "dismiss" {
                if !cairn::attention::dismiss(&store, key)? {
                    eprintln!("no item `{key}` (see `cairn next`)");
                    return Ok(ExitCode::FAILURE);
                }
                println!("Dismissed until it changes.");
            } else {
                let Some(item) = cairn::attention::items(&store)?
                    .into_iter()
                    .find(|i| i.key == *key)
                else {
                    eprintln!("no item `{key}` (see `cairn next`)");
                    return Ok(ExitCode::FAILURE);
                };
                let id = cairn::jobs::enqueue(&store, &item)?;
                println!(
                    "Job #{id} queued. `cairn ui` runs it, or run it now with `cairn jobs work`."
                );
            }
        }
        "jobs" => return jobs_command(rest),
        "backup" => return backup_command(rest),
        "export" => {
            let store = hooks::open_store(None)?;
            let n = match flag_str(rest, "--out") {
                Some(path) => {
                    let mut f = std::io::BufWriter::new(std::fs::File::create(&path)?);
                    let n = cairn::backup::export(&store.conn, &mut f)?;
                    std::io::Write::flush(&mut f)?;
                    n
                }
                None => cairn::backup::export(&store.conn, &mut std::io::stdout().lock())?,
            };
            eprintln!("exported {n} rows");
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

fn jobs_command(rest: &[String]) -> db::Result<ExitCode> {
    use cairn::jobs;
    let store = hooks::open_store(None)?;
    let id = || {
        rest.get(1)
            .and_then(|v| v.trim_start_matches('#').parse::<i64>().ok())
    };
    match rest.first().map(String::as_str) {
        Some("list") | None => {
            for j in jobs::list(&store, 30)? {
                println!(
                    "#{} {:<8} {} {}  {}",
                    j.id,
                    j.state,
                    j.kind,
                    j.entity,
                    j.log_path.unwrap_or_default()
                );
            }
        }
        Some("show") => {
            let Some(j) = id().map(|i| jobs::get(&store, i)).transpose()?.flatten() else {
                eprintln!("usage: cairn jobs show <ID>");
                return Ok(ExitCode::from(2));
            };
            let prompt: String =
                store
                    .conn
                    .query_row("SELECT prompt FROM jobs WHERE id = ?1", [j.id], |r| {
                        r.get(0)
                    })?;
            println!(
                "#{} {} {} in {}\n\n{prompt}\n",
                j.id, j.state, j.entity, j.cwd
            );
            if let Some(p) = &j.log_path {
                println!(
                    "--- {p}\n{}",
                    std::fs::read_to_string(p).unwrap_or_default()
                );
            }
        }
        Some("cancel") => match id() {
            Some(i) if jobs::cancel(&store, i)? => println!("Job #{i} canceled."),
            _ => {
                eprintln!("no queued or running job with that id");
                return Ok(ExitCode::FAILURE);
            }
        },
        Some("work") => jobs::Runner::new(store)?.drain()?,
        Some(other) => {
            eprintln!("unknown `cairn jobs {other}`\n\n{USAGE}");
            return Ok(ExitCode::from(2));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn flag_str(rest: &[String], name: &str) -> Option<String> {
    rest.iter()
        .position(|a| a == name)
        .and_then(|i| rest.get(i + 1))
        .cloned()
}

fn backup_command(rest: &[String]) -> db::Result<ExitCode> {
    use cairn::backup::{self, Outcome, Settings};
    let mut store = hooks::open_store(None)?;
    let db_path = db::resolve_db_path(None);
    let settings = Settings::from_env();
    let dir = backup::folder(&settings, &db_path, &store.root);
    match rest.first().map(String::as_str) {
        None | Some("now") => {
            match backup::run(&store.conn, &db_path, &store.root, &settings, true)? {
                Outcome::Saved(p) => println!("saved {}", p.display()),
                other => println!("{other:?}"),
            }
        }
        Some("list") => {
            let all = backup::list(&dir);
            if all.is_empty() {
                println!("no backups yet in {}", dir.display());
            }
            let now = cairn::util::now();
            for (p, t, size) in all {
                let age = (now - t).max(0);
                let ago = match age {
                    a if a < 3600 => format!("{} min ago", a / 60),
                    a if a < 86400 => format!("{} h ago", a / 3600),
                    a => format!("{} days ago", a / 86400),
                };
                println!("{}  {:>8} KB  {ago}", p.display(), size.div_ceil(1024));
            }
        }
        Some("restore") => {
            let Some(which) = rest.get(1) else {
                eprintln!("usage: cairn backup restore <FILE|latest>");
                return Ok(ExitCode::from(2));
            };
            let from = if which == "latest" {
                match backup::list(&dir).into_iter().next() {
                    Some((p, _, _)) => p,
                    None => {
                        eprintln!("cairn: no backups in {}", dir.display());
                        return Ok(ExitCode::FAILURE);
                    }
                }
            } else {
                std::path::PathBuf::from(which)
            };
            let before = backup::restore(&mut store.conn, &db_path, &store.root, &settings, &from)?;
            println!("restored {}", from.display());
            println!(
                "the graph as it was before is saved as {}",
                before.display()
            );
            println!("restart running agent sessions (and cairn ui) so they reload it");
        }
        Some(other) => {
            eprintln!("unknown `cairn backup {other}`: use list or restore");
            return Ok(ExitCode::from(2));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn pr_command(rest: &[String]) -> db::Result<ExitCode> {
    use cairn::pr;
    let mut store = hooks::open_store(None)?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| store.root.clone());
    match rest.first().map(String::as_str) {
        Some("sync") => {
            let changed = pr::sync(&mut store, &cwd)?;
            if changed.is_empty() {
                println!("no changes");
            }
            for c in changed {
                println!("{c}");
            }
        }
        Some("record") => {
            let Some(arg) = rest.get(1) else {
                eprintln!("usage: cairn pr record <url|number|branch> [-R owner/repo]");
                return Ok(ExitCode::from(2));
            };
            let repo = rest
                .iter()
                .position(|a| a == "-R" || a == "--repo")
                .and_then(|i| rest.get(i + 1))
                .cloned();
            let target = match pr::PrRef::parse_url(arg) {
                Some(r) => pr::Target::Ref(r),
                None => pr::Target::Arg {
                    arg: Some(arg.clone()),
                    repo,
                },
            };
            let action = pr::Action {
                target,
                implied: None,
            };
            match pr::resolve(&action, &cwd) {
                Some(info) => println!("{}", pr::record(&mut store, &info)?),
                None => {
                    eprintln!("cairn: couldn't identify that PR (is gh installed and signed in?)");
                    return Ok(ExitCode::FAILURE);
                }
            }
        }
        Some("list") | None => {
            let all = rest.iter().any(|a| a == "--all");
            let mut stmt = store
                .conn
                .prepare("SELECT id, name FROM nodes WHERE type = ?1 ORDER BY updated_at DESC")?;
            let rows: Vec<(String, String)> = stmt
                .query_map([pr::PR_TYPE], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            let mut shown = 0;
            for (id, name) in rows {
                let st = pr::current_state(&store, &id)?;
                if !all && st.is_some_and(|s| !s.is_active()) {
                    continue;
                }
                let label = st.map_or("unknown", |s| s.label());
                println!("{label:<10} {name}  ({id})");
                shown += 1;
            }
            if shown == 0 {
                println!(
                    "{}",
                    if all {
                        "no pull requests tracked"
                    } else {
                        "no open pull requests (--all for merged and closed)"
                    }
                );
            }
        }
        Some(other) => {
            eprintln!("unknown `cairn pr {other}`: use list, record or sync");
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
