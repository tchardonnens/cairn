//! Pull request tracking. Every PR an agent touches (through `gh pr …` or a GitHub MCP
//! tool) becomes a `pull_request` entity, tied to its project and to the entities its
//! changed files describe, with its state kept current:
//! draft, open, in review, merged or closed.
//!
//! State lives in one fact, `State: …`. A change supersedes it, so the earlier states
//! stay as history with their dates. The entity's summary mirrors the current state.
//!
//! The state comes from `gh pr view` when the GitHub CLI is available, and is otherwise
//! inferred from the action (`gh pr merge` means merged).

use crate::db::{Result, meta_get, meta_set};
use crate::store::{EntityIn, ObservationIn, RelationIn, RememberIn, Store};
use crate::util::now;
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::path::Path;
use std::process::Command;

pub const PR_TYPE: &str = "pull_request";
const STATE_PREFIX: &str = "State: ";
/// CI, mergeability and last activity live in one fact too, superseded on change.
pub const CHECKS_PREFIX: &str = "Checks: ";
/// Entity types that stand for a project.
pub const PROJECT_TYPES: &[&str] = &["project", "repo", "repository"];
/// At most this many `touches` links per PR, so a sweeping refactor doesn't wire the
/// PR to half the graph.
const MAX_TOUCHES: usize = 15;
/// Background syncs at session start run at most this often.
const SYNC_EVERY_SECS: i64 = 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrState {
    Draft,
    Open,
    InReview,
    Merged,
    Closed,
}

impl PrState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Open => "open",
            Self::InReview => "in review",
            Self::Merged => "merged",
            Self::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().to_lowercase();
        [
            Self::Draft,
            Self::Open,
            Self::InReview,
            Self::Merged,
            Self::Closed,
        ]
        .into_iter()
        .find(|st| s == st.label() || s.starts_with(&format!("{} (", st.label())))
    }

    /// Still moving: worth re-checking.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Draft | Self::Open | Self::InReview)
    }
}

/// owner/repo become filesystem path segments (jobs.rs joins them), so no `.`, `..` or `-x`.
fn safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.starts_with('-')
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// The canonical id (`pr:owner/repo#12`) for a PR written in any shape agents use: a URL,
/// `owner/repo#12`, `repo#12`, `pr:repo-12`, `pr:repo#12`, or `pr:12` when exactly one
/// known PR has that number. `None` when it isn't PR-shaped or the owner is unknown.
pub fn canonical_id(store: &Store, reference: &str) -> Result<Option<String>> {
    if let Some(r) = PrRef::parse_url(reference) {
        return Ok(Some(r.id()));
    }
    let r = reference.trim().to_lowercase();
    let (body, prefixed) = match r.strip_prefix("pr:") {
        Some(b) => (b, true),
        None => (r.as_str(), false),
    };
    if prefixed && !body.is_empty() && body.chars().all(|c| c.is_ascii_digit()) {
        let hits: Vec<String> = store
            .conn
            .prepare_cached(
                "SELECT id FROM nodes WHERE id LIKE 'pr:%/%#' || ?1 AND type IN ('pull_request', 'pr')",
            )?
            .query_map([body], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        return Ok((hits.len() == 1).then(|| hits[0].clone()));
    }
    // Unprefixed, only `#` marks a PR: `repo-12` could be anything.
    let split = if prefixed {
        body.rsplit_once(['#', '-'])
    } else {
        body.rsplit_once('#')
    };
    let Some((path, n)) = split else {
        return Ok(None);
    };
    let Ok(number) = n.parse::<u64>() else {
        return Ok(None);
    };
    let (owner, repo) = match path.split_once('/') {
        Some((o, r)) => (Some(o.to_string()), r),
        None => (None, path),
    };
    let owner = match owner {
        Some(o) => Some(o),
        None => owner_of(store, repo)?,
    };
    Ok(owner
        .filter(|o| safe_segment(o) && safe_segment(repo))
        .map(|o| format!("pr:{o}/{repo}#{number}")))
}

/// One pull request on a forge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrRef {
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PrRef {
    pub fn url(&self) -> String {
        format!(
            "https://{}/{}/{}/pull/{}",
            self.host, self.owner, self.repo, self.number
        )
    }

    /// Entity id: `pr:owner/repo#12`.
    pub fn id(&self) -> String {
        format!("pr:{}/{}#{}", self.owner, self.repo, self.number).to_lowercase()
    }

    /// `https://github.com/owner/repo/pull/12` (any host, trailing path allowed).
    pub fn parse_url(s: &str) -> Option<Self> {
        let rest = s
            .trim()
            .strip_prefix("https://")
            .or_else(|| s.trim().strip_prefix("http://"))?;
        let mut parts = rest.split('/');
        let host = parts.next()?;
        let owner = parts.next()?;
        let repo = parts.next()?;
        if parts.next()? != "pull" {
            return None;
        }
        let digits: String = parts
            .next()?
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let number = digits.parse().ok()?;
        (!host.is_empty() && safe_segment(owner) && safe_segment(repo)).then(|| Self {
            host: host.to_string(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        })
    }

    /// Every PR URL in a blob of tool output.
    pub fn find_urls(text: &str) -> Vec<Self> {
        let mut out: Vec<Self> = Vec::new();
        for (i, _) in text.match_indices("http") {
            let end = text[i..]
                .find(|c: char| c.is_whitespace() || "\"'<>()[]{},`".contains(c))
                .map_or(text.len(), |e| i + e);
            if let Some(r) = Self::parse_url(&text[i..end])
                && !out.contains(&r)
            {
                out.push(r);
            }
        }
        out
    }
}

/// What we know about a PR at this moment.
#[derive(Clone, Debug)]
pub struct PrInfo {
    pub pr: PrRef,
    pub title: Option<String>,
    pub state: Option<PrState>,
    /// "approved" or "changes requested", when reviewers have decided.
    pub review: Option<String>,
    pub author: Option<String>,
    pub head: Option<String>,
    pub base: Option<String>,
    pub files: Vec<String>,
    /// CI, mergeability and last activity, as `Checks: …` text. `None` when unknown.
    pub checks: Option<String>,
}

impl PrInfo {
    pub fn bare(pr: PrRef, state: Option<PrState>) -> Self {
        Self {
            pr,
            title: None,
            state,
            review: None,
            author: None,
            head: None,
            base: None,
            files: Vec::new(),
            checks: None,
        }
    }

    /// From `gh pr view --json …` output.
    pub fn from_gh_json(v: &Value) -> Option<Self> {
        let pr = PrRef::parse_url(v.get("url")?.as_str()?)?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let nonempty = |k: &str| {
            v.get(k)
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
        };
        let decision = s("reviewDecision").unwrap_or_default();
        let state = match s("state").unwrap_or_default().to_uppercase().as_str() {
            "MERGED" => Some(PrState::Merged),
            "CLOSED" => Some(PrState::Closed),
            "OPEN" if v.get("isDraft").and_then(Value::as_bool) == Some(true) => {
                Some(PrState::Draft)
            }
            "OPEN"
                if nonempty("reviewRequests")
                    || nonempty("latestReviews")
                    || matches!(decision.as_str(), "APPROVED" | "CHANGES_REQUESTED") =>
            {
                Some(PrState::InReview)
            }
            "OPEN" => Some(PrState::Open),
            _ => None,
        };
        let review = match (state, decision.as_str()) {
            (Some(PrState::InReview), "APPROVED") => Some("approved".to_string()),
            (Some(PrState::InReview), "CHANGES_REQUESTED") => Some("changes requested".to_string()),
            _ => None,
        };
        let files = v
            .get("files")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|f| f.get("path").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            pr,
            title: s("title").filter(|t| !t.is_empty()),
            state,
            review,
            author: v
                .get("author")
                .and_then(|a| a.get("login"))
                .and_then(Value::as_str)
                .map(str::to_string),
            head: s("headRefName"),
            base: s("baseRefName"),
            files,
            checks: checks_text(v),
        })
    }

    pub fn state_text(&self) -> Option<String> {
        let st = self.state?;
        Some(match &self.review {
            Some(r) => format!("{STATE_PREFIX}{} ({r})", st.label()),
            None => format!("{STATE_PREFIX}{}", st.label()),
        })
    }
}

/// `Checks: CI failing (lint, tests); conflicts with base; last activity 2026-10-29`,
/// from the `statusCheckRollup`, `mergeStateStatus`, `mergeable` and `updatedAt` fields.
fn checks_text(v: &Value) -> Option<String> {
    let s = |o: &Value, k: &str| {
        o.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_uppercase()
    };
    let mut parts = Vec::new();
    if let Some(checks) = v.get("statusCheckRollup").and_then(Value::as_array)
        && !checks.is_empty()
    {
        let mut failing: Vec<String> = Vec::new();
        let mut pending = 0;
        for c in checks {
            // CheckRun: status + conclusion; StatusContext: state.
            let outcome = match s(c, "conclusion").as_str() {
                "" => s(c, "state"),
                o => o.to_string(),
            };
            let name = c
                .get("name")
                .or_else(|| c.get("context"))
                .and_then(Value::as_str)
                .unwrap_or("check");
            match outcome.as_str() {
                "FAILURE" | "ERROR" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE" => {
                    if !failing.iter().any(|f| f == name) {
                        failing.push(name.to_string());
                    }
                }
                "PENDING" | "EXPECTED" => pending += 1,
                "" if s(c, "status") != "COMPLETED" => pending += 1,
                _ => {}
            }
        }
        parts.push(if !failing.is_empty() {
            let more = failing.len().saturating_sub(4);
            failing.truncate(4);
            let more = if more > 0 {
                format!(", +{more}")
            } else {
                String::new()
            };
            format!("CI failing ({}{more})", failing.join(", "))
        } else if pending > 0 {
            "CI pending".to_string()
        } else {
            "CI passing".to_string()
        });
    }
    if s(v, "mergeable") == "CONFLICTING" || s(v, "mergeStateStatus") == "DIRTY" {
        parts.push("conflicts with base".to_string());
    } else if s(v, "mergeStateStatus") == "BEHIND" {
        parts.push("behind base".to_string());
    }
    if let Some(day) = v
        .get("updatedAt")
        .and_then(Value::as_str)
        .and_then(|t| t.get(..10))
    {
        parts.push(format!("last activity {day}"));
    }
    (!parts.is_empty()).then(|| format!("{CHECKS_PREFIX}{}", parts.join("; ")))
}

// ---------------------------------------------------------------- detecting PR actions

/// Which PR an action was about, before asking the forge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Fully known.
    Ref(PrRef),
    /// A number, URL or branch as typed, optionally with `-R owner/repo`.
    Arg {
        arg: Option<String>,
        repo: Option<String>,
    },
}

/// A PR action seen in a tool call, with the state the action implies (if any).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub target: Target,
    pub implied: Option<PrState>,
}

/// `gh pr` subcommands that touch one PR. Listing commands (`list`, `status`) don't.
const GH_VERBS: &[&str] = &[
    "create",
    "new",
    "merge",
    "close",
    "reopen",
    "ready",
    "review",
    "edit",
    "comment",
    "view",
    "checkout",
    "co",
    "checks",
    "diff",
    "update-branch",
    "lock",
    "unlock",
];

/// Flags of `gh pr …` that take a value, so the value isn't mistaken for the PR.
const VALUE_FLAGS: &[&str] = &[
    "-R",
    "--repo",
    "-t",
    "--title",
    "-b",
    "--body",
    "-F",
    "--body-file",
    "-B",
    "--base",
    "-H",
    "--head",
    "-r",
    "--reviewer",
    "-a",
    "--assignee",
    "-l",
    "--label",
    "-m",
    "--milestone",
    "-p",
    "--project",
    "-T",
    "--template",
    "-c",
    "--comment",
    "--add-reviewer",
    "--remove-reviewer",
    "--add-assignee",
    "--remove-assignee",
    "--add-label",
    "--remove-label",
    "--add-project",
    "--remove-project",
    "--match-head-commit",
    "-A",
    "--author-email",
    "--subject",
    "-q",
    "--jq",
    "--json",
    "--branch",
    "--recover",
    "--reason",
    "-e",
    "--editor-cmd",
];

/// Minimal shell word splitting: quotes, escapes, and command separators as words.
fn shell_words(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut chars = cmd.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                has = true;
            }
            (None, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    has = true;
                }
            }
            (None, c) if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')') => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
                if !c.is_whitespace() {
                    out.push(";".to_string());
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// PR actions in a shell command (and its output, for URLs `gh pr create` prints).
pub fn actions_in_command(cmd: &str, output: &str) -> Vec<Action> {
    if !cmd.contains("gh") || !cmd.contains("pr") {
        return Vec::new();
    }
    let words = shell_words(cmd);
    let printed = PrRef::find_urls(output);
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let is_gh = words[i] == "gh" || words[i].ends_with("/gh");
        if !(is_gh && words.get(i + 1).map(String::as_str) == Some("pr")) {
            i += 1;
            continue;
        }
        let Some(verb) = words.get(i + 2).cloned() else {
            break;
        };
        let end = words[i + 3..]
            .iter()
            .position(|w| w == ";")
            .map_or(words.len(), |p| i + 3 + p);
        let args = &words[i + 3..end];
        i = end;
        if !GH_VERBS.contains(&verb.as_str()) {
            continue;
        }
        let has = |f: &[&str]| {
            args.iter()
                .any(|a| f.iter().any(|x| a == x || a.starts_with(&format!("{x}="))))
        };
        let mut repo = None;
        let mut positional = None;
        let mut k = 0;
        while k < args.len() {
            let a = &args[k];
            if let Some((flag, val)) = a.split_once('=')
                && flag.starts_with('-')
            {
                if flag == "-R" || flag == "--repo" {
                    repo = Some(val.to_string());
                }
            } else if VALUE_FLAGS.contains(&a.as_str()) {
                if (a == "-R" || a == "--repo") && k + 1 < args.len() {
                    repo = Some(args[k + 1].clone());
                }
                k += 1;
            } else if !a.starts_with('-') && positional.is_none() {
                positional = Some(a.clone());
            }
            k += 1;
        }
        let implied = match verb.as_str() {
            "create" | "new" if has(&["-d", "--draft"]) => Some(PrState::Draft),
            "create" | "new" => Some(PrState::Open),
            "merge" if has(&["--auto", "--disable-auto"]) => None,
            "merge" => Some(PrState::Merged),
            "close" => Some(PrState::Closed),
            "reopen" => Some(PrState::Open),
            "ready" if has(&["--undo"]) => Some(PrState::Draft),
            "ready" => Some(PrState::Open),
            "review" => Some(PrState::InReview),
            "edit" if has(&["--add-reviewer"]) => Some(PrState::InReview),
            _ => None,
        };
        let target = match positional.as_deref().and_then(PrRef::parse_url) {
            Some(r) => Target::Ref(r),
            None if positional.is_none() && printed.len() == 1 => Target::Ref(printed[0].clone()),
            None => Target::Arg {
                arg: positional,
                repo,
            },
        };
        out.push(Action { target, implied });
    }
    out
}

/// A PR action through an MCP tool (GitHub's server and look-alikes): any tool whose
/// name mentions pull requests, except listing and searching.
pub fn action_in_mcp(tool: &str, input: &Value, output: &str) -> Option<Action> {
    let t = tool.to_lowercase();
    let short = t.rsplit("__").next().unwrap_or(&t);
    if !(short.contains("pull_request")
        || short.contains("pullrequest")
        || short.contains("pull-request"))
        || short.starts_with("list")
        || short.starts_with("search")
    {
        return None;
    }
    let s = |k: &str| input.get(k).and_then(Value::as_str);
    let number = [
        "pullNumber",
        "pull_number",
        "number",
        "pr_number",
        "prNumber",
    ]
    .iter()
    .find_map(|k| {
        input
            .get(*k)
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
    });
    let implied = if short.contains("merge") {
        Some(PrState::Merged)
    } else if short.starts_with("create") {
        Some(
            if input.get("draft").and_then(Value::as_bool) == Some(true) {
                PrState::Draft
            } else {
                PrState::Open
            },
        )
    } else if short.contains("review") {
        Some(PrState::InReview)
    } else if short.starts_with("update") {
        match s("state") {
            Some("closed") => Some(PrState::Closed),
            Some("open") => Some(PrState::Open),
            _ => match input.get("draft").and_then(Value::as_bool) {
                Some(true) => Some(PrState::Draft),
                Some(false) => Some(PrState::Open),
                None => None,
            },
        }
    } else {
        None
    };
    let target = match (s("owner"), s("repo"), number) {
        (Some(o), Some(r), Some(n)) => Target::Ref(PrRef {
            host: "github.com".into(),
            owner: o.into(),
            repo: r.into(),
            number: n,
        }),
        _ => Target::Ref(PrRef::find_urls(output).into_iter().next()?),
    };
    Some(Action { target, implied })
}

/// PR actions in a `PostToolUse` hook payload (Claude Code and Codex share the shape).
pub fn actions_in_hook(input: &Value) -> Vec<Action> {
    let tool = input.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let tin = input.get("tool_input").cloned().unwrap_or(Value::Null);
    let output = ["tool_response", "tool_output", "output"]
        .iter()
        .filter_map(|k| input.get(*k))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    if tool.starts_with("mcp__") || tool.contains("pull_request") {
        return action_in_mcp(tool, &tin, &output).into_iter().collect();
    }
    let cmd = match tin.get("command") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => return Vec::new(),
    };
    actions_in_command(&cmd, &output)
}

// ---------------------------------------------------------------- asking the forge

const GH_FIELDS: &str = "number,title,state,isDraft,url,author,headRefName,baseRefName,reviewDecision,reviewRequests,latestReviews,files,statusCheckRollup,mergeStateStatus,mergeable,updatedAt";

/// `gh pr view` for a target, run in `cwd` (so a bare number or branch means this repo).
/// `None` when gh is missing, not signed in, or the PR can't be found.
pub fn fetch(target: &Target, cwd: &Path) -> Option<PrInfo> {
    let mut cmd = Command::new(std::env::var_os("CAIRN_GH").unwrap_or_else(|| "gh".into()));
    cmd.args(["pr", "view"]);
    match target {
        Target::Ref(r) => {
            cmd.arg(r.url());
        }
        Target::Arg { arg, repo } => {
            if let Some(a) = arg {
                // A leading `-` would be read by gh as a flag, not a PR.
                if a.starts_with('-') {
                    return None;
                }
                cmd.arg(a);
            }
            if let Some(r) = repo {
                cmd.args(["-R", r]);
            }
        }
    }
    cmd.args(["--json", GH_FIELDS]);
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    let out = cmd
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    PrInfo::from_gh_json(&serde_json::from_slice(&out.stdout).ok()?)
}

/// `owner/repo` of the `origin` remote, for a bare PR number when gh can't answer.
fn origin_repo(cwd: &Path) -> Option<(String, String, String)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    // git@host:owner/repo.git | https://host/owner/repo(.git) | ssh://git@host/owner/repo
    let rest = url
        .strip_prefix("git@")
        .map(|r| r.replacen(':', "/", 1))
        .or_else(|| url.split_once("://").map(|(_, r)| r.to_string()))?;
    let rest = rest.rsplit_once('@').map_or(rest.as_str(), |(_, r)| r);
    let mut p = rest
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .split('/');
    Some((p.next()?.into(), p.next()?.into(), p.next()?.into()))
}

/// Turn an action into what we know: the forge's answer, else the action's own hints.
pub fn resolve(action: &Action, cwd: &Path) -> Option<PrInfo> {
    if let Some(info) = fetch(&action.target, cwd) {
        return Some(info);
    }
    let pr = match &action.target {
        Target::Ref(r) => r.clone(),
        Target::Arg { arg, repo } => {
            let number: u64 = arg.as_deref()?.trim_start_matches('#').parse().ok()?;
            let (host, owner, name) = match repo
                .as_deref()
                .map(|r| r.split('/').collect::<Vec<_>>())
            {
                Some(p) if p.len() == 2 => {
                    ("github.com".to_string(), p[0].to_string(), p[1].to_string())
                }
                Some(p) if p.len() == 3 => (p[0].to_string(), p[1].to_string(), p[2].to_string()),
                _ => origin_repo(cwd)?,
            };
            PrRef {
                host,
                owner,
                repo: name,
                number,
            }
        }
    };
    Some(PrInfo::bare(pr, action.implied))
}

// ---------------------------------------------------------------- recording

/// The project entity a repository belongs to: an existing project/repo entity named
/// after it, else a new `project:<repo>`.
fn project_for(store: &Store, pr: &PrRef) -> Result<(String, bool)> {
    let full = format!("{}/{}", pr.owner, pr.repo);
    for cand in [
        full.clone(),
        pr.repo.clone(),
        format!("project:{}", pr.repo),
        format!("repo:{}", pr.repo),
        format!("repo:{full}"),
    ] {
        if let Some(id) = store.resolve(&cand)?
            && is_project(store, &id)?
        {
            return Ok((id, false));
        }
    }
    let marks = PROJECT_TYPES
        .iter()
        .map(|_| "?")
        .collect::<Vec<_>>()
        .join(",");
    let by_name: Option<String> = store
        .conn
        .query_row(
            &format!(
                "SELECT id FROM nodes WHERE lower(type) IN ({marks}) AND lower(name) = lower(?{}) LIMIT 1",
                PROJECT_TYPES.len() + 1
            ),
            rusqlite::params_from_iter(PROJECT_TYPES.iter().map(|s| s.to_string()).chain([pr.repo.clone()])),
            |r| r.get(0),
        )
        .optional()?;
    Ok(match by_name {
        Some(id) => (id, false),
        None => (format!("project:{}", pr.repo.to_lowercase()), true),
    })
}

fn is_project(store: &Store, id: &str) -> Result<bool> {
    let t: Option<String> = store
        .conn
        .query_row("SELECT type FROM nodes WHERE id = ?1", [id], |r| r.get(0))
        .optional()?;
    Ok(t.is_some_and(|t| PROJECT_TYPES.contains(&t.to_lowercase().as_str())))
}

/// Entities a change to these files concerns: `file:<path>` entities and entities with
/// facts citing the files. Services first, then modules, then the rest.
fn touched(store: &Store, files: &[String], skip: &[&str]) -> Result<Vec<String>> {
    let mut found: Vec<(String, String)> = Vec::new();
    let mut by_source = store.conn.prepare_cached(
        "SELECT DISTINCT o.node_id, n.type FROM observations o JOIN nodes n ON n.id = o.node_id
         WHERE o.source_path = ?1 AND o.valid_to IS NULL",
    )?;
    let mut by_id = store
        .conn
        .prepare_cached("SELECT id, type FROM nodes WHERE id = ?1")?;
    for f in files.iter().take(300) {
        let file_id = crate::util::slug_id(&format!("file:{f}"));
        let rows = by_source
            .query_map([f], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .chain(by_id.query_map([&file_id], |r| Ok((r.get(0)?, r.get(1)?)))?);
        for row in rows {
            let (id, ty) = row?;
            if !skip.contains(&id.as_str())
                && !PROJECT_TYPES.contains(&ty.to_lowercase().as_str())
                && !ty.eq_ignore_ascii_case(PR_TYPE)
                && !found.iter().any(|(f, _)| *f == id)
            {
                found.push((id, ty));
            }
        }
    }
    let rank = |t: &str| match t.to_lowercase().as_str() {
        t if t.contains("service") || t == "svc" => 0,
        t if t.contains("module") => 1,
        "file" => 3,
        _ => 2,
    };
    found.sort_by_key(|(_, t)| rank(t));
    Ok(found
        .into_iter()
        .take(MAX_TOUCHES)
        .map(|(id, _)| id)
        .collect())
}

/// The PR's current `State: …` fact, if any: `(id, text)`.
fn state_fact(store: &Store, pr_id: &str) -> Result<Option<(i64, String)>> {
    prefixed_fact(store, pr_id, STATE_PREFIX)
}

/// The entity's current fact starting with `prefix`, if any: `(id, text)`.
pub fn prefixed_fact(store: &Store, id: &str, prefix: &str) -> Result<Option<(i64, String)>> {
    Ok(store
        .conn
        .query_row(
            "SELECT id, text FROM observations WHERE node_id = ?1 AND valid_to IS NULL
             AND substr(text, 1, length(?2)) = ?2 ORDER BY id DESC LIMIT 1",
            [id, prefix],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// Current state of a tracked PR entity.
pub fn current_state(store: &Store, pr_id: &str) -> Result<Option<PrState>> {
    Ok(state_fact(store, pr_id)?.and_then(|(_, t)| PrState::parse(&t[STATE_PREFIX.len()..])))
}

/// Record what we know about a PR. Returns a one-line description of what changed.
pub fn record(store: &mut Store, info: &PrInfo) -> Result<String> {
    let pr = &info.pr;
    let url = pr.url();
    // An entity already standing for this PR (any id) is updated, not duplicated.
    let id = store.resolve(&url)?.unwrap_or_else(|| pr.id());
    let exists = store.resolve(&id)?.is_some();
    let (project, new_project) = project_for(store, pr)?;

    let mut entities = Vec::new();
    if new_project {
        entities.push(EntityIn {
            id: project.clone(),
            name: Some(pr.repo.clone()),
            kind: Some("project".into()),
            summary: None,
            aliases: vec![format!("{}/{}", pr.owner, pr.repo)],
            pinned: None,
        });
    }
    let title = info.title.clone();
    let summary = match (info.state, &title) {
        (Some(st), Some(t)) => Some(format!("{} · {t}", st.label())),
        (Some(st), None) if !exists => Some(st.label().to_string()),
        (Some(st), None) => {
            // Keep the title part of the existing summary.
            let old: Option<String> = store
                .conn
                .query_row("SELECT summary FROM nodes WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?
                .flatten();
            let rest = old
                .as_deref()
                .and_then(|s| s.split_once(" · "))
                .map(|(_, t)| t.to_string());
            Some(match rest {
                Some(t) => format!("{} · {t}", st.label()),
                None => st.label().to_string(),
            })
        }
        (None, _) => None,
    };
    entities.push(EntityIn {
        id: id.clone(),
        name: title
            .as_ref()
            .map(|t| format!("#{} {t}", pr.number))
            .or_else(|| (!exists).then(|| format!("{}#{}", pr.repo, pr.number))),
        kind: Some(PR_TYPE.into()),
        summary,
        aliases: vec![
            url.clone(),
            format!("{}/{}#{}", pr.owner, pr.repo, pr.number),
        ],
        pinned: None,
    });

    let mut observations = Vec::new();
    let fact = |text: String| ObservationIn {
        entity: id.clone(),
        text,
        source: Some(url.clone()),
    };
    if let (Some(h), Some(b)) = (&info.head, &info.base) {
        observations.push(fact(format!("Branch {h} into {b}")));
    }
    if let Some(a) = &info.author {
        observations.push(fact(format!("Opened by @{a}")));
    }

    let mut relations = vec![RelationIn {
        from: id.clone(),
        rel: "part_of".into(),
        to: project.clone(),
        source: None,
    }];
    if let Some(a) = &info.author
        && let Some(person) = store.resolve(a)?.or(store.resolve(&format!("person:{a}"))?)
    {
        relations.push(RelationIn {
            from: id.clone(),
            rel: "authored_by".into(),
            to: person,
            source: None,
        });
    }
    let touches = touched(store, &info.files, &[&id, &project])?;
    for t in &touches {
        relations.push(RelationIn {
            from: id.clone(),
            rel: "touches".into(),
            to: t.clone(),
            source: None,
        });
    }
    store.remember(&RememberIn {
        entities,
        observations,
        relations,
    })?;

    // State: supersede the old state fact so transitions stay as dated history.
    let mut changed = String::new();
    if let Some(new) = info.state_text() {
        match state_fact(store, &id)? {
            Some((_, old)) if old == new => {}
            Some((fid, old)) => {
                store.supersede_observation(fid, Some(&new), Some(&url))?;
                changed = format!(
                    ": {} → {}",
                    &old[STATE_PREFIX.len()..],
                    &new[STATE_PREFIX.len()..]
                );
            }
            None => {
                store.remember(&RememberIn {
                    observations: vec![fact(new.clone())],
                    ..Default::default()
                })?;
                changed = format!(": {}", &new[STATE_PREFIX.len()..]);
            }
        }
    }
    if let Some(new) = &info.checks {
        match prefixed_fact(store, &id, CHECKS_PREFIX)? {
            Some((_, old)) if old == *new => {}
            Some((fid, _)) => {
                store.supersede_observation(fid, Some(new), Some(&url))?;
            }
            None => {
                store.remember(&RememberIn {
                    observations: vec![fact(new.clone())],
                    ..Default::default()
                })?;
            }
        }
    }
    Ok(format!(
        "{} `{id}` in `{project}`{changed}{}",
        if exists { "Updated" } else { "Tracking" },
        if touches.is_empty() {
            String::new()
        } else {
            format!(", touches {}", touches.join(", "))
        }
    ))
}

/// PRs worth asking GitHub about: still moving (draft, open, in review) or never checked.
/// Covers every PR entity, also ones saved by hand as `pr:repo-12` with no URL.
pub fn active(store: &Store) -> Result<Vec<(String, PrRef)>> {
    let ids: Vec<String> = store
        .conn
        .prepare_cached("SELECT id FROM nodes WHERE lower(type) IN ('pr', ?1)")?
        .query_map([PR_TYPE], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        if current_state(store, &id)?.is_none_or(PrState::is_active)
            && let Some(r) = pr_ref(store, &id)?
        {
            out.push((id, r));
        }
    }
    Ok(out)
}

/// Where a PR entity lives on GitHub: its URL alias, else `owner/repo#12`, `repo#12` or
/// `repo-12` in its id or aliases, with the owner taken from another PR of that repo.
pub fn pr_ref(store: &Store, id: &str) -> Result<Option<PrRef>> {
    let aliases: Vec<String> = store
        .conn
        .prepare_cached("SELECT alias FROM aliases WHERE node_id = ?1")?
        .query_map([id], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    if let Some(r) = aliases.iter().find_map(|a| PrRef::parse_url(a)) {
        return Ok(Some(r));
    }
    let names = std::iter::once(id.strip_prefix("pr:").unwrap_or(id))
        .chain(aliases.iter().map(String::as_str));
    for name in names {
        let head = name.split_whitespace().next().unwrap_or("");
        let Some((path, n)) = head.rsplit_once(['#', '-']) else {
            continue;
        };
        let Ok(number) = n.parse::<u64>() else {
            continue;
        };
        let (owner, repo) = match path.split_once('/') {
            Some((o, r)) => (Some(o.to_string()), r),
            None => (None, path),
        };
        if repo.is_empty() || repo.contains('/') {
            continue;
        }
        let owner = match owner {
            Some(o) => Some(o),
            None => owner_of(store, repo)?,
        };
        if let Some(owner) = owner {
            return Ok(Some(PrRef {
                host: "github.com".into(),
                owner,
                repo: repo.to_string(),
                number,
            }));
        }
    }
    Ok(None)
}

/// The GitHub owner of `repo`, from any PR URL or `pr:owner/repo#n` id of that repo in memory.
fn owner_of(store: &Store, repo: &str) -> Result<Option<String>> {
    let urls: Vec<String> = store
        .conn
        .prepare_cached("SELECT alias FROM aliases WHERE alias LIKE 'https://github.com/%/pull/%'")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    if let Some(r) = urls
        .iter()
        .filter_map(|u| PrRef::parse_url(u))
        .find(|r| r.repo.eq_ignore_ascii_case(repo))
    {
        return Ok(Some(r.owner));
    }
    Ok(store
        .conn
        .prepare_cached("SELECT id FROM nodes WHERE id LIKE 'pr:%/' || ?1 || '#%' LIMIT 1")?
        .query_row([repo.to_lowercase()], |r| r.get::<_, String>(0))
        .optional()?
        .and_then(|id| Some(id[3..].split_once('/')?.0.to_string())))
}

/// Re-check every active PR with gh. Returns how many changed.
pub fn sync(store: &mut Store, cwd: &Path) -> Result<Vec<String>> {
    meta_set(&store.conn, "pr_sync_at", &now().to_string())?;
    let mut changed = Vec::new();
    for (id, r) in active(store)? {
        let before = (
            current_state(store, &id)?,
            prefixed_fact(store, &id, CHECKS_PREFIX)?.map(|(_, t)| t),
        );
        if let Some(info) = fetch(&Target::Ref(r.clone()), cwd)
            && (info.state, info.checks.clone()) != before
        {
            if store.resolve(&r.url())?.is_none() {
                store.remember(&RememberIn {
                    entities: vec![EntityIn {
                        id: id.clone(),
                        name: None,
                        kind: None,
                        summary: None,
                        aliases: vec![r.url()],
                        pinned: None,
                    }],
                    ..Default::default()
                })?;
            }
            changed.push(record(store, &info)?);
        }
    }
    Ok(changed)
}

/// True when a background sync is due: there are active PRs and none ran recently.
pub fn sync_due(store: &Store) -> bool {
    let last: i64 = meta_get(&store.conn, "pr_sync_at")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    now() - last >= SYNC_EVERY_SECS && active(store).is_ok_and(|a| !a.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(n: u64) -> PrRef {
        PrRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "shop".into(),
            number: n,
        }
    }

    #[test]
    fn parses_pr_urls() {
        assert_eq!(
            PrRef::parse_url("https://github.com/acme/shop/pull/12"),
            Some(r(12))
        );
        assert_eq!(
            PrRef::parse_url("https://github.com/acme/shop/pull/12/files"),
            Some(r(12))
        );
        assert_eq!(
            PrRef::parse_url("https://github.com/acme/shop/issues/12"),
            None
        );
        for bad in [
            "https://github.com/acme/../pull/1",
            "https://github.com/../shop/pull/1",
            "https://github.com/acme/./pull/1",
            "https://github.com/acme/-x/pull/1",
            "https://github.com/acme/a\\b/pull/1",
        ] {
            assert_eq!(PrRef::parse_url(bad), None, "{bad}");
        }
        assert_eq!(
            PrRef::find_urls("Creating pull request\nhttps://github.com/acme/shop/pull/7\n"),
            vec![r(7)]
        );
        assert_eq!(r(7).id(), "pr:acme/shop#7");
    }

    #[test]
    fn reads_gh_commands() {
        let a = actions_in_command(
            "git push -u origin feat && gh pr create --draft --title 'Add x' --body \"a b\"",
            "https://github.com/acme/shop/pull/7",
        );
        assert_eq!(
            a,
            vec![Action {
                target: Target::Ref(r(7)),
                implied: Some(PrState::Draft)
            }]
        );

        let a = actions_in_command("gh pr merge 12 --squash -R acme/shop", "");
        assert_eq!(
            a,
            vec![Action {
                target: Target::Arg {
                    arg: Some("12".into()),
                    repo: Some("acme/shop".into())
                },
                implied: Some(PrState::Merged)
            }]
        );
        let a = actions_in_command("gh pr edit --add-reviewer ina 12", "");
        assert_eq!(a[0].implied, Some(PrState::InReview));
        assert_eq!(
            a[0].target,
            Target::Arg {
                arg: Some("12".into()),
                repo: None
            }
        );
        let a = actions_in_command("gh pr view", "");
        assert_eq!(
            a[0].target,
            Target::Arg {
                arg: None,
                repo: None
            }
        );
        assert_eq!(a[0].implied, None);
        assert!(actions_in_command("gh pr list --state open", "").is_empty());
        assert!(actions_in_command("echo 'gh pr merge 3'", "").is_empty());
        assert!(actions_in_command("cargo build --profile pr", "").is_empty());
        assert_eq!(
            actions_in_command("gh pr close 3; gh pr reopen 4", "").len(),
            2
        );
    }

    #[test]
    fn reads_mcp_calls() {
        let a = action_in_mcp(
            "mcp__github__merge_pull_request",
            &json!({"owner": "acme", "repo": "shop", "pullNumber": 9}),
            "",
        )
        .unwrap();
        assert_eq!(
            a,
            Action {
                target: Target::Ref(r(9)),
                implied: Some(PrState::Merged)
            }
        );
        let a = action_in_mcp(
            "mcp__github__create_pull_request",
            &json!({"owner": "acme", "repo": "shop", "draft": true}),
            r#"{"html_url": "https://github.com/acme/shop/pull/10"}"#,
        )
        .unwrap();
        assert_eq!(
            a,
            Action {
                target: Target::Ref(r(10)),
                implied: Some(PrState::Draft)
            }
        );
        assert!(action_in_mcp("mcp__github__list_pull_requests", &json!({}), "").is_none());
        assert!(action_in_mcp("mcp__github__get_issue", &json!({}), "").is_none());
    }

    #[test]
    fn maps_gh_states() {
        let base = |extra: Value| {
            let mut v = json!({"url": "https://github.com/acme/shop/pull/1", "title": "T", "state": "OPEN", "isDraft": false,
                               "reviewRequests": [], "latestReviews": [], "reviewDecision": ""});
            for (k, x) in extra.as_object().unwrap() {
                v[k] = x.clone();
            }
            PrInfo::from_gh_json(&v).unwrap()
        };
        assert_eq!(base(json!({})).state, Some(PrState::Open));
        assert_eq!(base(json!({"isDraft": true})).state, Some(PrState::Draft));
        assert_eq!(
            base(json!({"reviewRequests": [{"login": "ina"}]})).state,
            Some(PrState::InReview)
        );
        let approved = base(json!({"reviewDecision": "APPROVED"}));
        assert_eq!(approved.state, Some(PrState::InReview));
        assert_eq!(
            approved.state_text().unwrap(),
            "State: in review (approved)"
        );
        assert_eq!(
            base(json!({"state": "MERGED"})).state,
            Some(PrState::Merged)
        );
        assert_eq!(
            base(json!({"state": "CLOSED"})).state,
            Some(PrState::Closed)
        );
        assert_eq!(
            PrState::parse("in review (approved)"),
            Some(PrState::InReview)
        );
    }

    #[test]
    fn summarizes_checks() {
        let v = |x: Value| checks_text(&x);
        assert_eq!(v(json!({})), None);
        assert_eq!(
            v(json!({"statusCheckRollup": [
                {"name": "lint", "status": "COMPLETED", "conclusion": "FAILURE"},
                {"name": "labeler", "status": "COMPLETED", "conclusion": "CANCELLED"},
                {"context": "buildkite/prs", "state": "PENDING"}],
              "mergeStateStatus": "DIRTY", "updatedAt": "2026-10-29T10:00:00Z"})),
            Some("Checks: CI failing (lint); conflicts with base; last activity 2026-10-29".into())
        );
        assert_eq!(
            v(
                json!({"statusCheckRollup": [{"name": "t", "status": "IN_PROGRESS", "conclusion": ""}],
                     "mergeStateStatus": "BEHIND"})
            ),
            Some("Checks: CI pending; behind base".into())
        );
        assert_eq!(
            v(
                json!({"statusCheckRollup": [{"name": "t", "status": "COMPLETED", "conclusion": "SUCCESS"}]})
            ),
            Some("Checks: CI passing".into())
        );
    }

    #[test]
    fn fetch_rejects_flag_like_arg() {
        let t = Target::Arg {
            arg: Some("--web".into()),
            repo: None,
        };
        assert!(fetch(&t, Path::new(".")).is_none());
    }
}
