//! Model files from the Hugging Face Hub, downloaded once into cairn's data dir.
//!
//! No token is sent: the models cairn uses are public, and a stale token in the
//! Hugging Face cache makes the Hub refuse even public files with a 401.

use crate::db::{Result, data_dir};
use ring::digest::{Context, SHA256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The files every local embedder loads.
pub const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];

/// A model whose bytes we know: an immutable commit and the SHA-256 of each of [`FILES`].
struct Pinned {
    repo: &'static str,
    revision: &'static str,
    sha256: [&'static str; 3],
}

const PINNED: &[Pinned] = &[
    Pinned {
        repo: "minishlab/potion-retrieval-32M",
        revision: "6fc8051fab2a1e0ee76689cf08c853792ac285e7",
        sha256: [
            "63c00d90824c832c04ec1d02b6a983fb90489bf049f29fbff15ba481b8a432ee",
            "7d75cbc54318138807c401b0f0c9721117c628b39de8e8e0edb6cb17e0ee7d18",
            "07609e5bd33aad37900b3fd62f4ec96f6daec88ca4d46b9d8b928bfababf6ea0",
        ],
    },
    Pinned {
        repo: "BAAI/bge-small-en-v1.5",
        revision: "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a",
        sha256: [
            "094f8e891b932f2000c92cfc663bac4c62069f5d8af5b5278c4306aef3084750",
            "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66",
            "3c9f31665447c8911517620762200d2245a2518d6e7208acc78cd9db317e21ad",
        ],
    },
];

/// A folder holding [`FILES`]: `repo_or_path` itself when it is a directory, else
/// `<data dir>/models/<repo>/<revision>`, downloaded on first use.
pub fn model_dir(repo_or_path: &str) -> Result<PathBuf> {
    let local = Path::new(repo_or_path);
    if local.is_dir() {
        return Ok(local.to_path_buf());
    }
    let parts: Vec<&str> = repo_or_path.split('/').collect();
    let is_repo_id = parts.len() == 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && !p.starts_with('.')
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        });
    if !is_repo_id {
        return Err(format!(
            "`{repo_or_path}` is neither a folder nor a Hugging Face repo id (owner/name)"
        )
        .into());
    }
    let pinned = PINNED.iter().find(|p| p.repo == repo_or_path);
    let revision = pinned.map_or("main", |p| p.revision);
    let dir = data_dir().join("models").join(repo_or_path).join(revision);
    std::fs::create_dir_all(&dir)?;
    for (i, file) in FILES.iter().enumerate() {
        let dest = dir.join(file);
        if dest.exists() {
            continue;
        }
        let url = format!("https://huggingface.co/{repo_or_path}/resolve/{revision}/{file}");
        let sha256 = match pinned {
            Some(p) => Some(p.sha256[i].to_string()),
            None => linked_sha256(&url)?,
        };
        let body = agent(5)
            .get(&url)
            .call()
            .map_err(fetch_error)?
            .into_reader();
        save_verified(body, &dest, sha256.as_deref())?;
    }
    Ok(dir)
}

fn agent(redirects: u32) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .redirects(redirects)
        .try_proxy_from_env(true)
        .build()
}

fn fetch_error(e: ureq::Error) -> String {
    match e {
        // The Hub answers 401, not 404, for a repo that doesn't exist.
        ureq::Error::Status(401 | 403 | 404, r) => {
            format!("{}: no such public model file", r.get_url())
        }
        e => format!("download failed: {e}"),
    }
}

/// The Hub sends an LFS file's SHA-256 as `X-Linked-Etag` on the redirect it answers
/// with. Small git-stored files carry a git hash there instead, which we can't check.
fn linked_sha256(url: &str) -> Result<Option<String>> {
    let resp = agent(0).head(url).call().map_err(fetch_error)?;
    Ok(resp
        .header("X-Linked-Etag")
        .map(|e| e.trim_matches('"').to_ascii_lowercase())
        .filter(|e| e.len() == 64 && e.bytes().all(|b| b.is_ascii_hexdigit())))
}

/// Stream `body` to `dest` through a temp file, renaming only once the SHA-256 matches,
/// so an interrupted or corrupt download never sits at `dest`.
fn save_verified(mut body: impl Read, dest: &Path, sha256: Option<&str>) -> Result<()> {
    let name = dest.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dest.with_file_name(format!(".{name}.{}.part", std::process::id()));
    let res = (|| -> Result<()> {
        let mut out = Hashing(std::fs::File::create(&tmp)?, Context::new(&SHA256));
        std::io::copy(&mut body, &mut out)?;
        out.0.sync_all()?;
        let actual: String = out
            .1
            .finish()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if let Some(expected) = sha256
            && expected != actual
        {
            return Err(format!("{name}: SHA-256 is {actual}, expected {expected}").into());
        }
        Ok(std::fs::rename(&tmp, dest)?)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

struct Hashing(std::fs::File, Context);

impl Write for Hashing {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO_SHA256: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    #[test]
    fn saves_only_bytes_that_match_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("model.safetensors");

        let err = save_verified(&b"hello"[..], &dest, Some(&"0".repeat(64))).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("model.safetensors") && msg.contains(HELLO_SHA256),
            "{msg}"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "nothing left behind"
        );

        save_verified(&b"hello"[..], &dest, Some(HELLO_SHA256)).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
    }

    #[test]
    fn rejects_paths_that_are_not_repo_ids() {
        for bad in [
            "../../no-such-cairn-dir",
            "owner/../x",
            "just-a-name",
            "/no/such/folder",
        ] {
            assert!(model_dir(bad).is_err(), "{bad}");
        }
    }
}
