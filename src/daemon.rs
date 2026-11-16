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
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut up);
        let _ = up.shutdown(std::net::Shutdown::Write);
    });
    let mut down = sock;
    std::io::copy(&mut down, &mut std::io::stdout().lock())?;
    Ok(())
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
    {
        let (clients, last_seen, sock) = (clients.clone(), last_seen.clone(), sock.clone());
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(30));
                let idle = last_seen.lock().unwrap().elapsed();
                // A removed socket (data dir wiped, test tempdir dropped) also ends us.
                if !sock.exists() || (clients.load(Ordering::SeqCst) == 0 && idle > IDLE) {
                    let _ = std::fs::remove_file(&sock);
                    std::process::exit(0);
                }
            }
        });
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
