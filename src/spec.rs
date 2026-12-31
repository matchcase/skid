//! skid.toml: types, parsing, validation, snapshots (spec.md §2–§3).

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub env: Env,
    #[serde(default, rename = "content")]
    pub content: Vec<Content>,
    #[serde(default, rename = "service")]
    pub services: Vec<Service>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Env {
    pub agents: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Content {
    pub name: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    pub source: String,
    /// git SHA, recorded by `add`/`update` (git sources).
    #[serde(default)]
    pub revision: Option<String>,
    /// tree hash, recorded by `add`/`update` (path: sources only).
    #[serde(default)]
    pub hash: Option<String>,
    /// empty = default to [env].agents
    #[serde(default)]
    pub agents: Vec<String>,
    /// free-form advisory metadata (spec.md §3)
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: String,
    #[serde(default = "default_service_kind")]
    pub kind: String,
    pub source: String,
    /// recorded pin; moves only via `skid update`
    #[serde(default)]
    pub version: Option<String>,
    /// "${VAR}" references only, expanded at materialize from the process env
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub agents: Vec<String>,
    /// free-form advisory metadata (spec.md §3)
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

fn default_kind() -> String {
    "skill".to_string()
}
fn default_service_kind() -> String {
    "mcp".to_string()
}

impl Content {
    /// The recorded pin: git revision, else path: tree hash.
    pub fn pin(&self) -> Option<&str> {
        self.revision.as_deref().or(self.hash.as_deref())
    }
    pub fn agents_for<'a>(&'a self, spec: &'a Spec) -> &'a [String] {
        if self.agents.is_empty() {
            &spec.env.agents
        } else {
            &self.agents
        }
    }
}

impl Service {
    pub fn agents_for<'a>(&'a self, spec: &'a Spec) -> &'a [String] {
        if self.agents.is_empty() {
            &spec.env.agents
        } else {
            &self.agents
        }
    }
}

/// Parsed content source (spec.md §4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentSource {
    Github {
        owner: String,
        repo: String,
        subdir: Option<String>,
    },
    Git {
        url: String,
        subdir: Option<String>,
    },
    Path(PathBuf),
}

impl ContentSource {
    pub fn parse(s: &str) -> Result<Self> {
        if let Some(rest) = s.strip_prefix("github:") {
            let (owner, repo_sub) = rest
                .split_once('/')
                .ok_or_else(|| anyhow::anyhow!("github: source must be owner/repo[/subdir]"))?;
            // repo is the next segment; subdir is the remainder (may contain slashes)
            let (repo, subdir) = match repo_sub.split_once('/') {
                Some((r, sub)) if !r.is_empty() => {
                    if !valid_subdir(sub) {
                        bail!("invalid subdir in github source: {sub}");
                    }
                    (r.to_string(), Some(sub.to_string()))
                }
                _ => (repo_sub.to_string(), None),
            };
            if owner.is_empty() || repo.is_empty() {
                bail!("github: source must be owner/repo[/subdir]");
            }
            Ok(ContentSource::Github {
                owner: owner.to_string(),
                repo,
                subdir,
            })
        } else if let Some(rest) = s.strip_prefix("git:") {
            // the repo path ends at the ".git" marker; anything after is the subdir
            let (url, subdir) = match rest.find(".git") {
                Some(idx) => {
                    let (a, b) = rest.split_at(idx + 4);
                    let b = b.trim_start_matches('/');
                    let sub = if b.is_empty() {
                        None
                    } else {
                        if !valid_subdir(b) {
                            bail!("invalid subdir in git source: {b}");
                        }
                        Some(b.to_string())
                    };
                    (a.to_string(), sub)
                }
                None => (rest.to_string(), None),
            };
            if url.is_empty() || url.starts_with('-') {
                bail!("git: source needs a valid URL");
            }
            Ok(ContentSource::Git { url, subdir })
        } else if let Some(dir) = s.strip_prefix("path:") {
            if dir.is_empty() {
                bail!("path: source needs a directory");
            }
            Ok(ContentSource::Path(expand_tilde(dir).into()))
        } else {
            bail!("unknown content source scheme (expected github:, git:, or path:): {s}")
        }
    }

    pub fn git_url(&self) -> Option<String> {
        match self {
            ContentSource::Github { owner, repo, .. } => {
                Some(format!("https://github.com/{owner}/{repo}.git"))
            }
            ContentSource::Git { url, .. } => Some(url.clone()),
            ContentSource::Path(_) => None,
        }
    }

    pub fn subdir(&self) -> Option<&str> {
        match self {
            ContentSource::Github { subdir, .. } | ContentSource::Git { subdir, .. } => {
                subdir.as_deref()
            }
            ContentSource::Path(_) => None,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            ContentSource::Github {
                owner,
                repo,
                subdir,
            } => {
                let mut s = format!("github:{owner}/{repo}");
                if let Some(sub) = subdir {
                    s.push('/');
                    s.push_str(sub);
                }
                s
            }
            ContentSource::Git { url, subdir } => {
                let mut s = format!("git:{url}");
                if let Some(sub) = subdir {
                    s.push('/');
                    s.push_str(sub);
                }
                s
            }
            ContentSource::Path(d) => format!("path:{}", d.display()),
        }
    }
}

/// Parsed service source (spec.md §4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceSource {
    Npx { pkg: String },
    Uvx { pkg: String },
    Command { bin: String },
    Url(String),
}

impl ServiceSource {
    pub fn parse(s: &str) -> Result<Self> {
        if let Some(p) = s.strip_prefix("npx:") {
            if p.is_empty() || p.starts_with('-') {
                bail!("npx: source needs a valid package name");
            }
            Ok(ServiceSource::Npx { pkg: p.to_string() })
        } else if let Some(p) = s.strip_prefix("uvx:") {
            if p.is_empty() || p.starts_with('-') {
                bail!("uvx: source needs a valid package name");
            }
            Ok(ServiceSource::Uvx { pkg: p.to_string() })
        } else if let Some(b) = s.strip_prefix("command:") {
            if b.is_empty() {
                bail!("command: source needs a binary name");
            }
            Ok(ServiceSource::Command { bin: b.to_string() })
        } else if let Some(u) = s.strip_prefix("url:") {
            if u.is_empty() {
                bail!("url: source needs an endpoint");
            }
            Ok(ServiceSource::Url(u.to_string()))
        } else {
            bail!("unknown service source scheme (expected npx:, uvx:, command:, or url:): {s}")
        }
    }
}

/// spec.md §3 rules: name charset, uniqueness across classes, source schemes.
pub fn validate(spec: &Spec) -> Result<()> {
    let mut names: BTreeMap<&str, &str> = BTreeMap::new();
    for c in &spec.content {
        validate_name(&c.name)?;
        ContentSource::parse(&c.source).map_err(|e| anyhow::anyhow!("content {}: {e}", c.name))?;
        if let Some(prev) = names.insert(c.name.as_str(), "content") {
            bail!("duplicate name {:?} (already a {prev} entry)", c.name);
        }
    }
    for s in &spec.services {
        validate_name(&s.name)?;
        ServiceSource::parse(&s.source).map_err(|e| anyhow::anyhow!("service {}: {e}", s.name))?;
        validate_service_name(&s.name)?;
        if let Some(prev) = names.insert(s.name.as_str(), "service") {
            bail!("duplicate name {:?} (already a {prev} entry)", s.name);
        }
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        bail!("invalid name {name:?}: [a-z0-9-], <=64 chars");
    }
    Ok(())
}

/// Service names also allow `.` and `_`, since `npx:` packages and `command:` bins
/// commonly carry them (validate_name is too strict for the service class).
fn validate_service_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.' || c == '_'
        });
    if !ok {
        bail!("invalid service name {name:?}: [a-z0-9-._], <=64 chars");
    }
    Ok(())
}

/// All agents referenced anywhere in the spec (deduped, order-preserving).
pub fn all_agents(spec: &Spec) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for a in &spec.env.agents {
        if !out.contains(a) {
            out.push(a.clone());
        }
    }
    for c in &spec.content {
        for a in &c.agents {
            if !out.contains(a) {
                out.push(a.clone());
            }
        }
    }
    for s in &spec.services {
        for a in &s.agents {
            if !out.contains(a) {
                out.push(a.clone());
            }
        }
    }
    out
}

pub fn load(path: &Path) -> Result<Spec> {
    let txt =
        fs_err::read_to_string(path).with_context(|| format!("reading spec {}", path.display()))?;
    let spec: Spec =
        toml::from_str(&txt).with_context(|| format!("parsing spec {}", path.display()))?;
    validate(&spec).map_err(|e| crate::errors::SkidError::SpecInvalid(format!("{e:#}")))?;
    Ok(spec)
}

/// Atomically write `txt` to `path`: write to a sibling temp, then rename. A crash
/// mid-write leaves the prior file intact rather than a truncated one. Used for the
/// spec (the one hand-authored input) and the checkpoint files.
pub fn write_atomic(path: &Path, txt: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.skid-new-{}-{}",
        path.file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into()),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis()
    ));
    fs_err::write(&tmp, txt)?;
    fs_err::rename(&tmp, path)?;
    Ok(())
}

pub fn save(spec: &Spec, path: &Path) -> Result<()> {
    let txt = toml::to_string_pretty(spec)?;
    write_atomic(path, &txt)
}

/// subdir components must be relative, non-empty, and never `.` or `..` (path
/// traversal guard, since the subdir is joined onto a dest path we own).
fn valid_subdir(sub: &str) -> bool {
    !sub.is_empty()
        && !sub.starts_with('/')
        && sub
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

fn expand_tilde(p: &str) -> String {
    if let (Some(rest), Some(h)) = (p.strip_prefix("~/"), dirs::home_dir()) {
        return h.join(rest).to_string_lossy().into_owned();
    }
    p.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_github_source() {
        assert_eq!(
            ContentSource::parse("github:acme/frontend-design").unwrap(),
            ContentSource::Github {
                owner: "acme".into(),
                repo: "frontend-design".into(),
                subdir: None,
            }
        );
        assert_eq!(
            ContentSource::parse("github:acme/repo/skills/foo").unwrap(),
            ContentSource::Github {
                owner: "acme".into(),
                repo: "repo".into(),
                subdir: Some("skills/foo".into()),
            }
        );
    }

    #[test]
    fn parse_git_url_with_subdir() {
        assert_eq!(
            ContentSource::parse("git:https://x/y.git/sub").unwrap(),
            ContentSource::Git {
                url: "https://x/y.git".into(),
                subdir: Some("sub".into())
            }
        );
    }

    #[test]
    fn validation_rejects_bad_names_and_duplicates() {
        let spec = Spec {
            env: Env {
                agents: vec!["claude-code".into()],
            },
            content: vec![Content {
                name: "Bad_Name!".into(),
                kind: "skill".into(),
                source: "path:/tmp/x".into(),
                revision: None,
                hash: None,
                agents: vec![],
                metadata: BTreeMap::new(),
            }],
            services: vec![],
        };
        assert!(validate(&spec).is_err());

        let mut spec2 = spec.clone();
        spec2.content[0].name = "ok-name".into();
        assert!(validate(&spec2).is_ok());

        spec2.content.push(spec2.content[0].clone());
        assert!(validate(&spec2).is_err());
    }

    #[test]
    fn unknown_keys_are_rejected_and_metadata_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skid.toml");
        // typo: `agent` instead of `agents` must be an error, not silently dropped
        fs_err::write(&path, "[env]\nagent = [\"claude-code\"]\n").unwrap();
        assert!(load(&path).is_err(), "unknown keys must be rejected");
        // metadata.* free-form maps are allowed
        fs_err::write(
            &path,
            "[env]\nagents = [\"claude-code\"]\n\n[[content]]\nname = \"x\"\nsource = \"path:/tmp/x\"\nmetadata = { owner = \"team-a\" }\n",
        )
        .unwrap();
        let spec = load(&path).unwrap();
        assert_eq!(spec.content[0].metadata["owner"], "team-a");
    }

    #[test]
    fn traversal_subdirs_are_rejected() {
        assert!(ContentSource::parse("git:https://x/y.git/../z").is_err());
        assert!(ContentSource::parse("git:https://x/y.git/..").is_err());
        assert!(ContentSource::parse("github:a/b/../../c").is_err());
        assert!(ContentSource::parse("git:-fancy-url").is_err());
        assert!(ServiceSource::parse("npx:-o").is_err());
        assert!(ContentSource::parse("git:https://x/y.git/sub/deep").is_ok());
    }

    #[test]
    fn cross_class_duplicate_name_is_rejected() {
        // a content and a service may not share a name (spec.rs validate)
        let spec = Spec {
            env: Env {
                agents: vec!["claude-code".into()],
            },
            content: vec![Content {
                name: "shared".into(),
                kind: "skill".into(),
                source: "path:/tmp/x".into(),
                revision: None,
                hash: None,
                agents: vec![],
                metadata: BTreeMap::new(),
            }],
            services: vec![Service {
                name: "shared".into(),
                kind: "mcp".into(),
                source: "npx:some-pkg".into(),
                version: None,
                env: BTreeMap::new(),
                agents: vec![],
                metadata: BTreeMap::new(),
            }],
        };
        let err = validate(&spec).unwrap_err();
        assert!(err.to_string().contains("already a"), "{err}");
    }

    #[test]
    fn load_roundtrip() {
        let spec = Spec {
            env: Env {
                agents: vec!["claude-code".into()],
            },
            content: vec![Content {
                name: "frontend-design".into(),
                kind: "skill".into(),
                source: "github:acme/frontend-design".into(),
                revision: Some("9f1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c".into()),
                hash: None,
                agents: vec![],
                metadata: BTreeMap::new(),
            }],
            services: vec![Service {
                name: "context7".into(),
                kind: "mcp".into(),
                source: "npx:@upstash/context7-mcp".into(),
                version: Some("0.7.5".into()),
                env: BTreeMap::from([("API_KEY_ENV".into(), "${GITHUB_PAT_TOKEN}".into())]),
                agents: vec![],
                metadata: BTreeMap::new(),
            }],
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skid.toml");
        save(&spec, &path).unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(
            loaded.content[0].revision.as_deref(),
            Some("9f1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c")
        );
        assert_eq!(loaded.services[0].version.as_deref(), Some("0.7.5"));
        assert_eq!(loaded.services[0].env["API_KEY_ENV"], "${GITHUB_PAT_TOKEN}");
        // serialization is stable across load/save
        assert_eq!(
            toml::to_string_pretty(&spec).unwrap(),
            toml::to_string_pretty(&loaded).unwrap()
        );
    }
}
