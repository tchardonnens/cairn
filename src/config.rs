//! Optional settings file, for hosts that don't pass the user's environment to
//! plugin servers (Codex forwards only a fixed allowlist).
//!
//! `$XDG_CONFIG_HOME/cairn/env` (default `~/.config/cairn/env`), one `KEY=VALUE` per
//! line, `#` comments. Only `CAIRN_*`, `HF_*` and proxy variables are read, and real
//! environment variables always win.

use std::path::PathBuf;

pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("cairn").join("env"))
}

fn allowed(key: &str) -> bool {
    key.starts_with("CAIRN_")
        || key.starts_with("HF_")
        || matches!(
            key,
            "HTTPS_PROXY"
                | "HTTP_PROXY"
                | "NO_PROXY"
                | "https_proxy"
                | "http_proxy"
                | "no_proxy"
                | "XDG_DATA_HOME"
        )
}

/// Parse settings, skipping comments, blank lines and keys outside the allowlist.
pub fn parse(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() || l.starts_with('#') {
                return None;
            }
            let l = l.strip_prefix("export ").unwrap_or(l);
            let (k, v) = l.split_once('=')?;
            let k = k.trim();
            let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
            allowed(k).then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// Apply the settings file to this process's environment. Call once, at startup,
/// before any threads are spawned.
pub fn load() {
    let Some(p) = path() else { return };
    let Ok(text) = std::fs::read_to_string(p) else {
        return;
    };
    for (k, v) in parse(&text) {
        if std::env::var_os(&k).is_none() {
            // SAFETY: called at the very start of `main`, before any other thread exists.
            unsafe { std::env::set_var(k, v) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_allowed_keys() {
        let got = parse(
            "# comment\nCAIRN_EMBED=http\nexport CAIRN_EMBED_URL=\"https://api.mistral.ai/v1/embeddings\"\nPATH=/evil\n\nHF_HOME = /data/hf\nnot a line",
        );
        assert_eq!(
            got,
            vec![
                ("CAIRN_EMBED".into(), "http".into()),
                (
                    "CAIRN_EMBED_URL".into(),
                    "https://api.mistral.ai/v1/embeddings".into()
                ),
                ("HF_HOME".into(), "/data/hf".into()),
            ]
        );
    }
}
