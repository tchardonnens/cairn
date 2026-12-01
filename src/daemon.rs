//! One shared server per machine. Hosts start `cairn serve` once per session over stdio;
//! that process only relays bytes to a long-lived `cairn daemon` on a Unix socket, which
//! holds the embedding model once and serves every session. The daemon exits after
//! `IDLE` with no clients. A rebuilt binary gets a fresh socket name and refuses to run
//! beside an older build, so incompatible index writers never share a graph.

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

fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        env!("CARGO_PKG_VERSION").hash(&mut h);
        if let Ok(m) = std::env::current_exe().and_then(std::fs::metadata) {
            m.modified().ok().hash(&mut h);
            m.len().hash(&mut h);
        }
        format!("{:016x}", h.finish())
    })
}

/// Socket for this binary and embedder. Different model settings may coexist, but
/// different builds may not: their index formats can write incompatible rows.
pub fn socket_path() -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    build_id().hash(&mut h);
    for k in [
        "CAIRN_EMBED",
        "CAIRN_EMBED_MODEL",
        "CAIRN_EMBED_URL",
        "CAIRN_MIN_SIM",
        "CAIRN_DECISION_URL",
        "CAIRN_DECISION_MIN_CONFIDENCE",
        "CAIRN_DECISION_TIMEOUT_MS",
    ] {
        std::env::var(k).ok().hash(&mut h);
    }
    crate::db::data_dir().join(format!("daemon-{:08x}.sock", h.finish() as u32))
}

fn incompatible_daemon(current: &Path) -> Option<PathBuf> {
    let dir = current.parent()?;
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path == current
            || path.extension().and_then(|e| e.to_str()) != Some("sock")
            || !path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("daemon-"))
            || UnixStream::connect(&path).is_err()
        {
            continue;
        }
        let other = std::fs::read_to_string(path.with_extension("json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v["build_id"].as_str().map(str::to_owned));
        if other.as_deref() != Some(build_id()) {
            return Some(path);
        }
    }
    None
}

fn incompatible_message(path: &Path) -> String {
    format!(
        "an older cairn daemon is still running at {}; close sessions using it or wait for it to exit, then retry",
        path.display()
    )
}

/// Refuse any database access from this build while an older daemon can still write.
pub fn ensure_compatible() -> Result<(), String> {
    incompatible_daemon(&socket_path())
        .map(|path| Err(incompatible_message(&path)))
        .unwrap_or(Ok(()))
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

/// Connect to the daemon, starting it if needed. An incompatible build is a hard
/// error: falling back in-process would recreate the same mixed-version corruption.
pub fn connect() -> Result<Option<UnixStream>, String> {
    let sock = socket_path();
    ensure_compatible()?;
    if let Ok(s) = UnixStream::connect(&sock) {
        return Ok(Some(s));
    }
    let Some(exe) = std::env::current_exe().ok() else {
        return Ok(None);
    };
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
    if cmd.spawn().is_err() {
        return Ok(None);
    }
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if let Ok(s) = UnixStream::connect(&sock) {
            return Ok(Some(s));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(other) = incompatible_daemon(&sock) {
        return Err(incompatible_message(&other));
    }
    Ok(None)
}

/// Id the relay gives the `initialize` it replays to a new daemon; its response is dropped.
const REPLAY_ID: &str = "cairn-relay-replay";

/// What the relay keeps to survive a daemon restart.
#[derive(Default)]
struct Link {
    sock: Option<UnixStream>,
    /// Bumped on every connection, so a stale reader can tell it was replaced.
    generation: u64,
    stdin_open: bool,
    /// The client's `initialize` and `notifications/initialized`, replayed to a new daemon.
    handshake: Vec<Value>,
    /// Requests sent but not answered yet, by serialized id: resent after a reconnect.
    pending: HashMap<String, Vec<u8>>,
}

type LinkRef = Arc<(Mutex<Link>, std::sync::Condvar)>;

/// Relay stdio to the daemon. When the daemon goes away (rebuilt binary, socket moved,
/// killed) the relay starts or finds a new one, replays the handshake and resends unanswered
/// requests, so the host's session keeps working instead of failing with "Transport closed".
pub fn relay(sock: UnixStream) -> std::io::Result<()> {
    let shared: LinkRef = Arc::default();
    {
        let mut link = shared.0.lock().unwrap();
        link.stdin_open = true;
        attach(&shared, &mut link, sock)?;
    }
    let s = shared.clone();
    std::thread::spawn(move || {
        let _ = forward_stdin(&s);
        let mut link = s.0.lock().unwrap();
        link.stdin_open = false;
        if let Some(sock) = &link.sock {
            let _ = sock.shutdown(std::net::Shutdown::Write);
        }
        s.1.notify_all();
    });
    // Done once the client closed stdin and the daemon finished answering (or is gone).
    let (lock, cv) = &*shared;
    let mut link = lock.lock().unwrap();
    while link.stdin_open || link.sock.is_some() {
        link = cv.wait(link).unwrap();
    }
    Ok(())
}

fn forward_stdin(shared: &LinkRef) -> std::io::Result<()> {
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if !line.ends_with(b"\n") {
            line.push(b'\n');
        }
        let msg: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
        let method = msg.get("method").and_then(Value::as_str);
        let mut link = shared.0.lock().unwrap();
        if matches!(method, Some("initialize" | "notifications/initialized")) {
            link.handshake.push(msg.clone());
        }
        let is_request = method.is_some() && msg.get("id").is_some();
        if is_request {
            link.pending.insert(msg["id"].to_string(), line.clone());
        }
        let sent = match link.sock.as_mut() {
            Some(s) => s.write_all(&line).and_then(|_| s.flush()).is_ok(),
            None => false,
        };
        if !sent {
            // Reconnecting resends pending requests, this one included.
            reconnect(shared, &mut link);
            if !is_request && let Some(s) = link.sock.as_mut() {
                let _ = s.write_all(&line);
            }
        }
    }
}

/// Use `sock` as the daemon connection: say hello, replay the handshake and pending
/// requests, and start copying its output to stdout.
fn attach(shared: &LinkRef, link: &mut Link, sock: UnixStream) -> std::io::Result<()> {
    let mut up = sock.try_clone()?;
    writeln!(up, "{}", hello())?;
    for m in &link.handshake {
        let mut m = m.clone();
        if m.get("id").is_some() {
            m["id"] = json!(REPLAY_ID);
        }
        writeln!(up, "{m}")?;
    }
    for line in link.pending.values() {
        up.write_all(line)?;
    }
    up.flush()?;
    link.generation += 1;
    let generation = link.generation;
    let down = sock.try_clone()?;
    link.sock = Some(sock);
    let shared = shared.clone();
    std::thread::spawn(move || forward_daemon(&shared, down, generation));
    Ok(())
}

/// Copy daemon output to stdout until it closes, then reconnect if the session is still open.
fn forward_daemon(shared: &LinkRef, sock: UnixStream, generation: u64) {
    let mut input = BufReader::new(sock);
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let msg: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
        if msg.get("id") == Some(&json!(REPLAY_ID)) {
            continue;
        }
        if msg.get("method").is_none()
            && let Some(id) = msg.get("id")
        {
            shared.0.lock().unwrap().pending.remove(&id.to_string());
        }
        let mut out = std::io::stdout().lock();
        if out.write_all(&line).and_then(|_| out.flush()).is_err() {
            break; // host gone
        }
    }
    let mut link = shared.0.lock().unwrap();
    if link.generation != generation {
        return; // already replaced
    }
    link.sock = None;
    // Only an open session with requests waiting needs a daemon now; otherwise the
    // next request reconnects.
    if link.stdin_open && !link.pending.is_empty() {
        crate::log(format_args!("daemon connection lost; reconnecting"));
        reconnect(shared, &mut link);
    }
    shared.1.notify_all();
}

/// Connect to a (possibly new) daemon. If none can be reached, fail pending requests so
/// the host gets an error instead of waiting forever.
fn reconnect(shared: &LinkRef, link: &mut Link) {
    link.sock = None;
    let why = match connect() {
        Ok(Some(sock)) => {
            if attach(shared, link, sock).is_ok() {
                return;
            }
            "cairn daemon unreachable".into()
        }
        Err(why) => why,
        Ok(None) => "cairn daemon unreachable".into(),
    };
    link.sock = None;
    crate::log(format_args!("{why}"));
    let mut out = std::io::stdout().lock();
    for (id, _) in link.pending.drain() {
        let id: Value = serde_json::from_str(&id).unwrap_or(Value::Null);
        let err = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": why}});
        let _ = writeln!(out, "{err}");
    }
    let _ = out.flush();
}

/// Background work (embedding, backups) runs once per graph, not once per client.
struct Shared {
    embed: EmbedHandle,
    workers: Mutex<HashMap<PathBuf, Sender<()>>>,
}

pub fn run() -> std::io::Result<()> {
    let sock = socket_path();
    ensure_compatible()
        .map_err(|why| std::io::Error::new(std::io::ErrorKind::AlreadyExists, why))?;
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
                let _ = std::fs::write(&status, status_json(n, &graphs, &shared.embed).to_string());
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

/// What the menu bar shows: sessions, the embedder, and per graph its size and growth today.
pub fn status_json(sessions: usize, graphs: &[PathBuf], embed: &EmbedHandle) -> Value {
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
        "build_id": build_id(),
        "exe": std::env::current_exe().ok(),
        "data_dir": crate::db::data_dir(),
        "sessions": sessions,
        "embedder": match embed.state() {
            crate::embed::EmbedState::Ready(id) => embedder_name(&id).to_string(),
            crate::embed::EmbedState::Loading => "loading…".into(),
            crate::embed::EmbedState::Off => "off".into(),
            crate::embed::EmbedState::Failed(why) => format!("failed: {why}"),
        },
        "graphs": graphs,
    })
}

/// The model name inside an embedder id: `http:<url>#mistral-embed` -> `mistral-embed`,
/// `bert:BAAI/bge-small-en-v1.5` -> `BAAI/bge-small-en-v1.5`.
fn embedder_name(id: &str) -> &str {
    id.rsplit_once('#')
        .map(|(_, m)| m)
        .or_else(|| id.split_once(':').map(|(_, m)| m))
        .unwrap_or(id)
}

#[test]
fn detects_an_active_daemon_from_another_build() {
    let dir = tempfile::tempdir().unwrap();
    let current = dir.path().join("daemon-current.sock");
    let old = dir.path().join("daemon-old.sock");
    let _listener = UnixListener::bind(&old).unwrap();
    std::fs::write(old.with_extension("json"), r#"{"build_id":"old"}"#).unwrap();
    assert_eq!(
        incompatible_daemon(&current).as_deref(),
        Some(old.as_path())
    );
}

#[test]
fn allows_an_active_daemon_from_the_same_build() {
    let dir = tempfile::tempdir().unwrap();
    let current = dir.path().join("daemon-current.sock");
    let other = dir.path().join("daemon-other-model.sock");
    let _listener = UnixListener::bind(&other).unwrap();
    std::fs::write(
        other.with_extension("json"),
        json!({"build_id": build_id()}).to_string(),
    )
    .unwrap();
    assert_eq!(incompatible_daemon(&current), None);
}

#[test]
fn embedder_names() {
    assert_eq!(
        embedder_name("http:https://api.mistral.ai/v1/embeddings#mistral-embed"),
        "mistral-embed"
    );
    assert_eq!(
        embedder_name("bert:BAAI/bge-small-en-v1.5"),
        "BAAI/bge-small-en-v1.5"
    );
    assert_eq!(embedder_name("plain"), "plain");
}

/// Show the menu bar icon, compiling it with the system `swiftc` whenever its source changes.
#[cfg(target_os = "macos")]
fn menubar(status: &Path) {
    use std::hash::{Hash, Hasher};
    const SWIFT: &str = include_str!("../macos/CairnBar.swift");
    // Named after the source, so any edit to the menu gets a fresh build.
    let mut h = std::collections::hash_map::DefaultHasher::new();
    SWIFT.hash(&mut h);
    let dir = crate::db::data_dir();
    let bin = dir.join(format!("cairn-bar-{:08x}", h.finish() as u32));
    if !bin.exists() {
        let src = dir.join("CairnBar.swift");
        let built = std::fs::write(&src, SWIFT).is_ok()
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
