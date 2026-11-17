//! One shared server per machine. Hosts start `cairn serve` once per session over stdio;
//! that process only relays bytes to a long-lived `cairn daemon` on a Unix socket, which
//! holds the embedding model once and serves every session. The daemon exits after
//! `IDLE` with no clients; a rebuilt binary gets a fresh socket name, so the old daemon
//! drains and stops on its own.

use crate::embed::EmbedHandle;
use crate::mcp::{Server, serve_io};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const IDLE: Duration = Duration::from_secs(15 * 60);

/// Socket for this binary and embedder: clients with a different build or model get
/// their own daemon instead of sharing one that would behave differently.
pub fn socket_path() -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    env!("CARGO_PKG_VERSION").hash(&mut h);
    if let Ok(m) = std::env::current_exe().and_then(std::fs::metadata) {
        m.modified().ok().hash(&mut h);
        m.len().hash(&mut h);
    }
    for k in [
        "CAIRN_EMBED",
        "CAIRN_EMBED_MODEL",
        "CAIRN_EMBED_URL",
        "CAIRN_MIN_SIM",
    ] {
        std::env::var(k).ok().hash(&mut h);
    }
    crate::db::data_dir().join(format!("daemon-{:08x}.sock", h.finish() as u32))
}

/// What the relay knows and the daemon can't: where this session's project is.
fn hello() -> Value {
    let pinned = |k: &str| {
        std::env::var(k)
            .ok()
            .filter(|v| !v.is_empty() && !v.contains("${"))
    };
    json!({
        "db": pinned("CAIRN_DB"),
        "project": crate::db::detect_project(None),
        "explicit": crate::db::explicit_location(),
    })
}

/// Connect to the daemon, starting it if needed. `None` when it can't be reached.
pub fn connect() -> Option<UnixStream> {
    let sock = socket_path();
    if let Ok(s) = UnixStream::connect(&sock) {
        return Some(s);
    }
    let exe = std::env::current_exe().ok()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .current_dir(crate::db::data_dir().parent().unwrap_or(Path::new("/")))
        // Per-session settings travel in the hello, not in the shared daemon's env.
        .env_remove("CAIRN_DB")
        .env_remove("CAIRN_PROJECT_DIR")
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    use std::os::unix::process::CommandExt as _;
    cmd.process_group(0); // outlive this session's process group
    cmd.spawn().ok()?;
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if let Ok(s) = UnixStream::connect(&sock) {
            return Some(s);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// Relay stdio to the daemon until either side closes.
pub fn relay(sock: UnixStream) -> std::io::Result<()> {
    let mut up = sock.try_clone()?;
    writeln!(up, "{}", hello())?;
    std::thread::spawn(move || {
        let _ = pump(&mut std::io::stdin().lock(), &mut up);
        let _ = up.shutdown(std::net::Shutdown::Write);
    });
    let mut down = sock;
    pump(&mut down, &mut std::io::stdout().lock())
}

/// Copy until EOF with plain reads and writes. On Linux, `io::copy` between a pipe and a
/// Unix socket uses splice, and the relay then stalled with a request never reaching the
/// daemon (tests/mcp.rs `sessions_share_one_daemon` hung in most runs on Linux).
fn pump(r: &mut impl std::io::Read, w: &mut impl Write) -> std::io::Result<()> {
    let mut buf = [0u8; 8192];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        w.write_all(&buf[..n])?;
        w.flush()?;
    }
}

/// Background work (embedding, backups) runs once per graph, not once per client.
struct Shared {
    embed: EmbedHandle,
    workers: Mutex<HashMap<PathBuf, Sender<()>>>,
}

pub fn run() -> std::io::Result<()> {
    let sock = socket_path();
    if UnixStream::connect(&sock).is_ok() {
        return Ok(()); // another daemon already serves this socket
    }
    if let Some(dir) = sock.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // shortcut: two daemons starting in the same instant can race here; the loser's
    // clients reconnect next session. Add a lock file if that ever shows up.
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    crate::log(format_args!("daemon listening on {}", sock.display()));
    let shared = Arc::new(Shared {
        embed: EmbedHandle::load_in_background(),
        workers: Mutex::default(),
    });
    let clients = Arc::new(AtomicUsize::new(0));
    let last_seen = Arc::new(Mutex::new(Instant::now()));
    let status = sock.with_extension("json");
    {
        let (clients, last_seen, sock, shared) = (
            clients.clone(),
            last_seen.clone(),
            sock.clone(),
            shared.clone(),
        );
        let status = status.clone();
        std::thread::spawn(move || {
            loop {
                let n = clients.load(Ordering::SeqCst);
                let idle = last_seen.lock().unwrap().elapsed();
                // A removed socket (data dir wiped, test tempdir dropped) also ends us.
                if !sock.exists() || (n == 0 && idle > IDLE) {
                    let _ = std::fs::remove_file(&sock);
                    let _ = std::fs::remove_file(&status);
                    std::process::exit(0);
                }
                let graphs: Vec<PathBuf> = shared.workers.lock().unwrap().keys().cloned().collect();
                let _ = std::fs::write(&status, status_json(n, &graphs).to_string());
                std::thread::sleep(Duration::from_secs(5));
            }
        });
    }
    #[cfg(target_os = "macos")]
    if std::env::var("CAIRN_MENUBAR").as_deref() != Ok("0") {
        std::thread::spawn(move || menubar(&status));
    }
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let (shared, clients, last_seen) = (shared.clone(), clients.clone(), last_seen.clone());
        clients.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            if let Err(e) = client(conn, &shared) {
                crate::log(format_args!("client ended: {e}"));
            }
            *last_seen.lock().unwrap() = Instant::now();
            clients.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

fn client(conn: UnixStream, shared: &Arc<Shared>) -> std::io::Result<()> {
    let mut input = BufReader::new(conn.try_clone()?);
    let mut first = String::new();
    input.read_line(&mut first)?;
    let hello: Value = serde_json::from_str(&first).unwrap_or(Value::Null);
    let db = hello["db"].as_str().map(PathBuf::from);
    let project = hello["project"].as_str().map(PathBuf::from);
    let shared = shared.clone();
    let open = move |roots: Option<&Path>| -> crate::db::Result<crate::store::Store> {
        let hint = roots.or(project.as_deref());
        let path = db
            .clone()
            .unwrap_or_else(|| crate::db::resolve_db_path(hint));
        let root = crate::db::project_root(hint);
        let store = crate::store::Store::new(crate::db::open(&path)?, root.clone());
        crate::db::ensure_gitignore(&path);
        let notify = {
            let mut w = shared.workers.lock().unwrap();
            w.entry(path.clone())
                .or_insert_with(|| {
                    crate::log(format_args!("serving {}", path.display()));
                    crate::backup::spawn_automatic(path.clone(), root.clone());
                    crate::embed::spawn_worker(path, root, shared.embed.clone())
                })
                .clone()
        };
        Ok(store
            .with_embedder(shared.embed.clone())
            .with_notify(notify))
    };
    let server = Server::new(Box::new(open)).explicit(hello["explicit"].as_bool().unwrap_or(false));
    serve_io(server, input, conn)
}

/// What the menu bar shows: sessions, and per graph its size and growth today.
pub fn status_json(sessions: usize, graphs: &[PathBuf]) -> Value {
    let graphs: Vec<Value> = graphs
        .iter()
        .map(|p| {
            let bytes: u64 = ["", "-wal"]
                .iter()
                .filter_map(|ext| std::fs::metadata(format!("{}{ext}", p.display())).ok())
                .map(|m| m.len())
                .sum();
            // Counts since local midnight; a read-only connection never blocks writers.
            let counts = rusqlite::Connection::open_with_flags(
                p,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .and_then(|c| {
                c.query_row(
                    "SELECT count(*), coalesce(sum(created_at >= CAST(strftime('%s','now','localtime','start of day','utc') AS INTEGER)), 0),
                            (SELECT count(*) FROM nodes), (SELECT max(updated_at) FROM nodes)
                     FROM observations WHERE valid_to IS NULL",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, Option<i64>>(3)?)),
                )
            })
            .unwrap_or((0, 0, 0, None));
            // `<project>/.cairn/graph.db` is named after the project.
            let name = match p.parent() {
                Some(d) if d.file_name().is_some_and(|n| n == ".cairn") => d.parent().and_then(|d| d.file_name()),
                _ => p.file_stem(),
            };
            json!({
                "name": name.map(|n| n.to_string_lossy()),
                "path": p,
                "bytes": bytes,
                "facts": counts.0,
                "facts_today": counts.1,
                "entities": counts.2,
                "updated_at": counts.3,
            })
        })
        .collect();
    json!({
        "pid": std::process::id(),
        "version": env!("CARGO_PKG_VERSION"),
        "exe": std::env::current_exe().ok(),
        "data_dir": crate::db::data_dir(),
        "sessions": sessions,
        "graphs": graphs,
    })
}

/// Show the menu bar icon, compiling it with the system `swiftc` on first use.
#[cfg(target_os = "macos")]
fn menubar(status: &Path) {
    let dir = crate::db::data_dir();
    let bin = dir.join(format!("cairn-bar-{}", env!("CARGO_PKG_VERSION")));
    if !bin.exists() {
        let src = dir.join("CairnBar.swift");
        let built = std::fs::write(&src, include_str!("../macos/CairnBar.swift")).is_ok()
            && std::process::Command::new("swiftc")
                .args(["-O", "-o"])
                .arg(&bin)
                .arg(&src)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
        if !built {
            crate::log(format_args!("menu bar icon unavailable: swiftc failed"));
            return;
        }
    }
    let _ = std::process::Command::new(bin).arg(status).spawn();
}
