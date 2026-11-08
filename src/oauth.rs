//! OAuth for `cairn serve --http`: cairn as a resource server (MCP authorization spec).
//!
//! An existing OpenID provider (tinyauth on the cluster) is the authorization server:
//!
//! 1. A client calls `/mcp` without a token and gets 401 with
//!    `WWW-Authenticate: Bearer resource_metadata=".../.well-known/oauth-protected-resource/mcp"`.
//! 2. That document (RFC 9728) names the provider in `authorization_servers`; the client
//!    logs the person in there and comes back with an access token.
//! 3. Each token is checked by asking the provider's userinfo endpoint who it belongs to.
//!    The identity must be on the allowlist, which also names its tenant.
//!
//! Asking userinfo works whether the provider issues JWTs or opaque tokens and needs no
//! key handling. Answers are cached briefly per token, so a burst of tool calls costs one
//! provider round trip.
//!
//! Configuration (OAuth is on when `CAIRN_OAUTH_ISSUER` is set):
//!
//! ```text
//! CAIRN_OAUTH_ISSUER=https://auth.example.com      the provider
//! CAIRN_PUBLIC_URL=https://cairn.example.com       where /mcp is served
//! CAIRN_OAUTH_USERS=alice,bob=robert               identity[=tenant], comma separated
//! CAIRN_OAUTH_CLIENT_ID=...                        optional: refuse JWTs minted for other clients
//! CAIRN_OAUTH_USERINFO=...                         optional: skip discovery
//! ```
//!
//! An identity matches the userinfo `preferred_username`, `email` or `sub`
//! (case-insensitive). The tenant defaults to the identity itself.

use crate::hosted::valid_tenant;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const POSITIVE_TTL: Duration = Duration::from_secs(300);
const NEGATIVE_TTL: Duration = Duration::from_secs(30);
const CACHE_MAX: usize = 1024;
pub const METADATA_PATH: &str = "/.well-known/oauth-protected-resource";

pub struct Oauth {
    issuer: String,
    public_url: String,
    /// `(identity, tenant)`, identity lowercased.
    users: Vec<(String, String)>,
    client_id: Option<String>,
    userinfo: OnceLock<String>,
    cache: Mutex<HashMap<String, (Instant, Option<String>)>>,
    agent: ureq::Agent,
}

fn https_or_local(key: &str, v: &str) -> Result<(), String> {
    let local = v.starts_with("http://127.0.0.1") || v.starts_with("http://localhost");
    if v.starts_with("https://") || local {
        Ok(())
    } else {
        Err(format!("{key} must be an https:// URL"))
    }
}

/// Parse `CAIRN_OAUTH_USERS`: `identity[=tenant]`, comma separated.
pub fn parse_users(s: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for entry in s.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let (who, tenant) = match entry.split_once('=') {
            Some((w, t)) => (w.trim(), t.trim()),
            None => (entry, entry),
        };
        let tenant = tenant.to_ascii_lowercase();
        if who.is_empty() || !valid_tenant(&tenant) {
            return Err(format!(
                "CAIRN_OAUTH_USERS: {entry:?}: tenant must match [a-z0-9-]{{1,32}} (use identity=tenant)"
            ));
        }
        out.push((who.to_ascii_lowercase(), tenant));
    }
    if out.is_empty() {
        return Err("CAIRN_OAUTH_USERS lists nobody: nobody could log in".into());
    }
    Ok(out)
}

impl Oauth {
    /// `None` when OAuth isn't configured (`CAIRN_OAUTH_ISSUER` unset).
    pub fn from_env() -> Result<Option<Self>, String> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let Some(issuer) = var("CAIRN_OAUTH_ISSUER") else {
            return Ok(None);
        };
        let public_url =
            var("CAIRN_PUBLIC_URL").ok_or("CAIRN_OAUTH_ISSUER needs CAIRN_PUBLIC_URL")?;
        let users = parse_users(
            &var("CAIRN_OAUTH_USERS").ok_or("CAIRN_OAUTH_ISSUER needs CAIRN_OAUTH_USERS")?,
        )?;
        https_or_local("CAIRN_OAUTH_ISSUER", &issuer)?;
        https_or_local("CAIRN_PUBLIC_URL", &public_url)?;
        let o = Self::new(
            issuer.trim_end_matches('/').to_string(),
            public_url.trim_end_matches('/').to_string(),
            users,
            var("CAIRN_OAUTH_CLIENT_ID"),
        );
        if let Some(u) = var("CAIRN_OAUTH_USERINFO") {
            https_or_local("CAIRN_OAUTH_USERINFO", &u)?;
            let _ = o.userinfo.set(u);
        }
        Ok(Some(o))
    }

    pub fn new(
        issuer: String,
        public_url: String,
        users: Vec<(String, String)>,
        client_id: Option<String>,
    ) -> Self {
        Self {
            issuer,
            public_url,
            users,
            client_id,
            userinfo: OnceLock::new(),
            cache: Mutex::new(HashMap::new()),
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(5))
                .try_proxy_from_env(true)
                .build(),
        }
    }

    pub fn resource(&self) -> String {
        format!("{}/mcp", self.public_url)
    }

    /// The RFC 9728 protected-resource document.
    pub fn metadata(&self) -> Value {
        json!({
            "resource": self.resource(),
            "authorization_servers": [self.issuer],
            "scopes_supported": ["openid", "profile", "email"],
            "bearer_methods_supported": ["header"],
        })
    }

    /// The `WWW-Authenticate` value on a 401 from `/mcp`.
    pub fn challenge(&self) -> String {
        format!(
            "Bearer resource_metadata=\"{}{METADATA_PATH}/mcp\"",
            self.public_url
        )
    }

    /// The tenant this access token belongs to, or `None` (fails closed).
    pub fn tenant_for(&self, token: &str) -> Option<String> {
        let now = Instant::now();
        if let Some((until, hit)) = self.cache.lock().ok()?.get(token) {
            if *until > now {
                return hit.clone();
            }
        }
        let result = self.check(token);
        let ttl = if result.is_some() {
            POSITIVE_TTL
        } else {
            NEGATIVE_TTL
        };
        if let Ok(mut cache) = self.cache.lock() {
            if cache.len() >= CACHE_MAX {
                cache.retain(|_, (until, _)| *until > now);
                if cache.len() >= CACHE_MAX {
                    cache.clear();
                }
            }
            cache.insert(token.to_string(), (now + ttl, result.clone()));
        }
        result
    }

    fn userinfo_url(&self) -> Option<String> {
        if let Some(u) = self.userinfo.get() {
            return Some(u.clone());
        }
        let doc: Value = self
            .agent
            .get(&format!("{}/.well-known/openid-configuration", self.issuer))
            .call()
            .map_err(|e| crate::log(format_args!("oauth: discovery failed: {e}")))
            .ok()?
            .into_json()
            .ok()?;
        let url = doc.get("userinfo_endpoint")?.as_str()?.to_string();
        if https_or_local("userinfo_endpoint", &url).is_err() {
            crate::log(format_args!("oauth: refusing non-https userinfo endpoint"));
            return None;
        }
        Some(self.userinfo.get_or_init(|| url).clone())
    }

    fn check(&self, token: &str) -> Option<String> {
        let claims = jwt_claims(token).unwrap_or_default();
        if let Some(exp) = claims.get("exp").and_then(Value::as_f64) {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs_f64();
            if exp < now {
                return None;
            }
        }
        if let (Some(want), false) = (&self.client_id, claims.is_empty()) {
            let mut minted_for: Vec<&str> = ["azp", "client_id"]
                .iter()
                .filter_map(|k| claims.get(*k).and_then(Value::as_str))
                .collect();
            match claims.get("aud") {
                Some(Value::String(a)) => minted_for.push(a),
                Some(Value::Array(a)) => minted_for.extend(a.iter().filter_map(Value::as_str)),
                _ => {}
            }
            if !minted_for.is_empty() && !minted_for.contains(&want.as_str()) {
                crate::log(format_args!(
                    "oauth: token minted for {minted_for:?}, not {want}"
                ));
                return None;
            }
        }
        let url = self.userinfo_url()?;
        let info: Value = match self
            .agent
            .get(&url)
            .set("Authorization", &format!("Bearer {token}"))
            .call()
        {
            Ok(r) => r.into_json().ok()?,
            Err(ureq::Error::Status(..)) => return None,
            Err(e) => {
                crate::log(format_args!("oauth: userinfo failed: {e}"));
                return None;
            }
        };
        let names: Vec<String> = ["preferred_username", "email", "sub"]
            .iter()
            .filter_map(|k| info.get(*k).and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        // Allowlist order decides when several identities match.
        let tenant = self
            .users
            .iter()
            .find(|(who, _)| names.contains(who))
            .map(|(_, t)| t.clone());
        if tenant.is_none() {
            crate::log(format_args!(
                "oauth: login refused for {names:?}: not in CAIRN_OAUTH_USERS"
            ));
        }
        tenant
    }
}

/// The payload of a JWT-shaped token, unverified. Only used to narrow a token further
/// (expiry, intended client); the provider's userinfo is what vouches for it.
fn jwt_claims(token: &str) -> Option<serde_json::Map<String, Value>> {
    let mut parts = token.split('.');
    let (_, payload, _, None) = (parts.next()?, parts.next()?, parts.next()?, parts.next()) else {
        return None;
    };
    match serde_json::from_slice(&b64url_decode(payload)?).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users() {
        let u = parse_users(" Bella , thomas=me ,").unwrap();
        assert_eq!(
            u,
            vec![
                ("bella".into(), "bella".into()),
                ("thomas".into(), "me".into())
            ]
        );
        // An email needs an explicit tenant: '@' and '.' aren't valid in tenant names.
        assert!(parse_users("bella@example.com").is_err());
        assert_eq!(
            parse_users("bella@example.com=bella").unwrap(),
            vec![("bella@example.com".into(), "bella".into())]
        );
        assert!(parse_users("x=../etc").is_err());
        assert!(parse_users(" , ").is_err());
    }

    #[test]
    fn b64() {
        assert_eq!(b64url_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(b64url_decode("aGk_Pw").unwrap(), b"hi??");
        assert!(b64url_decode("a b").is_none());
        let claims = jwt_claims("x.eyJleHAiOjF9.y").unwrap();
        assert_eq!(claims["exp"], 1);
        assert!(jwt_claims("opaque-token").is_none());
    }

    #[test]
    fn expired_jwt_refused_without_network() {
        // userinfo would fail anyway (nothing listens there); expiry is checked first.
        let o = Oauth::new(
            "http://127.0.0.1:9".into(),
            "https://c".into(),
            vec![("a".into(), "a".into())],
            None,
        );
        assert_eq!(o.tenant_for("x.eyJleHAiOjF9.y"), None);
        assert!(
            o.challenge()
                .contains("https://c/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(o.metadata()["resource"], "https://c/mcp");
    }
}
