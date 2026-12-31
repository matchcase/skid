//! Placement facts (spec.md §6) + service-declaration generation.
//! Adapters are data, not behavior: adding an agent or kind is a table row.

use anyhow::{Result, bail};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::errors::SkidError;
use crate::spec::{Service, ServiceSource, Spec};

/// How a content unit is placed: as a directory tree (`dir/<name>/`) or as a single
/// file (`dir/<name>.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Tree,
    File,
}

#[derive(Clone, Debug)]
pub struct Placement {
    pub mode: Mode,
    pub dir: PathBuf,
}

impl Placement {
    /// The on-disk entry name for a unit (tree → the unit name; file → `<name>.md`).
    pub fn entry_name(&self, unit_name: &str) -> String {
        match self.mode {
            Mode::Tree => unit_name.to_string(),
            Mode::File => format!("{unit_name}.md"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpShape {
    /// JSON object with a top-level `"mcpServers"` map (`{"mcpServers": {"name": {server}}}`),
    /// merged non-destructively so unrelated top-level keys and unmanaged servers survive.
    Claude,
}

#[derive(Clone, Debug)]
pub struct Adapter {
    pub id: String,
    /// Per-kind placement dirs (copy mode everywhere; agent dirs are derived).
    /// A unit whose kind has no entry for this agent is not placed (reported).
    pub placements: BTreeMap<String, Vec<Placement>>,
    /// Absolute target path of the service-declaration file + shape.
    pub service_file: Option<(PathBuf, McpShape)>,
}

fn tree(dirs: Vec<PathBuf>) -> Vec<Placement> {
    dirs.into_iter()
        .map(|dir| Placement {
            mode: Mode::Tree,
            dir,
        })
        .collect()
}

/// The facts table. `SKID_GENERIC_DIRS` adds a "generic" adapter (colon-separated
/// dirs) for agents that read plain SKILL.md dirs.
pub fn adapters() -> Vec<Adapter> {
    let mut ads = Vec::new();
    if let Some(home) = dirs::home_dir() {
        ads.push(Adapter {
            id: "claude-code".into(),
            placements: BTreeMap::from([
                (
                    "skill".into(),
                    tree(vec![home.join(".claude").join("skills")]),
                ),
                (
                    "subagent".into(),
                    vec![Placement {
                        mode: Mode::File,
                        dir: home.join(".claude").join("agents"),
                    }],
                ),
                (
                    // slash commands: name-keyed `.md` files, auto-discovered by the
                    // agent from this dir; the same shape as subagent, so no
                    // settings wiring is needed for it to take effect
                    "command".into(),
                    vec![Placement {
                        mode: Mode::File,
                        dir: home.join(".claude").join("commands"),
                    }],
                ),
            ]),
            // User-scoped Claude Code MCP servers live under `"mcpServers"` in
            // `~/.claude.json` (`.mcp.json` is project-scoped only). Merged
            // non-destructively so unrelated keys (`projects`, `oauthAccount`,
            // `numStartups`, …) and user-managed servers are preserved.
            service_file: Some((home.join(".claude.json"), McpShape::Claude)),
        });
        ads.push(Adapter {
            id: "opencode".into(),
            placements: BTreeMap::from([(
                "skill".into(),
                tree(vec![home.join(".config").join("opencode").join("skills")]),
            )]),
            // opencode.json holds user model/config, so it is not claimable whole-file in v1;
            // service declarations are deferred until a native separate file exists
            service_file: None,
        });
        ads.push(Adapter {
            id: "codex".into(),
            placements: BTreeMap::from([(
                "skill".into(),
                tree(vec![home.join(".codex").join("skills")]),
            )]),
            // codex declares MCP servers in config.toml / project files, so there is no claimable
            // user-level whole-file slot in v1; service declarations deferred
            service_file: None,
        });
        ads.push(Adapter {
            id: "reasonix".into(),
            placements: BTreeMap::from([(
                "skill".into(),
                tree(vec![home.join(".agents").join("skills")]),
            )]),
            // reasonix's own config.toml names ~/.agents/skills as a convention
            // root (the shipped `excluded_paths` line that would hide it is
            // commented out, so it is scanned by default); evidence is a config
            // comment, not an API guarantee. config.toml itself is user-owned
            // (providers, secrets) and is never claimed; services deferred.
            service_file: None,
        });
    }
    if let Some(v) = std::env::var("SKID_GENERIC_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
    {
        let dirs: Vec<PathBuf> = v
            .split(':')
            .filter(|p| !p.is_empty())
            .map(|p| expand_tilde(p).into())
            .collect();
        if !dirs.is_empty() {
            ads.push(Adapter {
                id: "generic".into(),
                placements: BTreeMap::from([("skill".into(), tree(dirs))]),
                service_file: None,
            });
        }
    }
    ads
}

/// Every kind any adapter can place (the union of the facts table). Derived from
/// the table, so it stays correct as kinds/agents are added.
pub fn known_kinds(ads: &[Adapter]) -> std::collections::BTreeSet<String> {
    ads.iter()
        .flat_map(|a| a.placements.keys().cloned())
        .collect()
}

pub fn find<'a>(ads: &'a [Adapter], id: &str) -> Option<&'a Adapter> {
    ads.iter().find(|a| a.id == id)
}

/// spec.md §6: duplicate target paths across agents are a parse error.
pub fn validate_placements(spec: &Spec, ads: &[Adapter]) -> Result<()> {
    let mut seen: BTreeMap<PathBuf, String> = BTreeMap::new();
    for unit in &spec.content {
        for agent in unit.agents_for(spec) {
            let Some(ad) = find(ads, agent) else { continue };
            let Some(placements) = ad.placements.get(&unit.kind) else {
                continue;
            };
            for pl in placements {
                let t = pl.dir.join(pl.entry_name(&unit.name));
                if let Some(first) = seen.insert(t.clone(), format!("{agent}:{}", unit.name)) {
                    return Err(SkidError::DuplicatePlacement {
                        target: t.display().to_string(),
                        first,
                        second: format!("{agent}:{}", unit.name),
                    }
                    .into());
                }
            }
        }
    }
    Ok(())
}

/// Expand `${VAR}` references from the process environment (spec.md §7). An unset
/// variable is an error, and sync fails naming it.
pub fn expand_var(v: &str, env: &BTreeMap<String, String>) -> Result<String> {
    let mut s = v.to_string();
    let mut guard = 0;
    while let Some(start) = s.find("${") {
        guard += 1;
        if guard > 64 {
            bail!("too many nested ${{}} in {v:?}");
        }
        let rest = &s[start + 2..];
        let Some(end) = rest.find('}') else {
            bail!("unterminated ${{ in {v:?}");
        };
        let name = &rest[..end];
        let val = env.get(name).ok_or_else(|| SkidError::UnsetVar {
            var: name.to_string(),
        })?;
        s.replace_range(start..start + 2 + end + 1, val);
    }
    Ok(s)
}

/// Generate the JSON server object for a single service entry.
pub fn gen_service_entry(s: &Service, env: &BTreeMap<String, String>) -> Result<serde_json::Value> {
    let src = ServiceSource::parse(&s.source)?;
    let entry = match &src {
        ServiceSource::Npx { pkg } => {
            let spec = match &s.version {
                Some(v) => format!("{pkg}@{v}"),
                None => pkg.clone(),
            };
            json!({
                "command": "npx",
                "args": ["-y", spec],
                "env": expand_env(&s.env, env)?,
            })
        }
        ServiceSource::Uvx { pkg } => {
            // `uvx` accepts `<package>@<version>` (see `uv help tool run`) and rejects `-y`.
            let spec = match &s.version {
                Some(v) => format!("{pkg}@{v}"),
                None => pkg.clone(),
            };
            json!({
                "command": "uvx",
                "args": [spec],
                "env": expand_env(&s.env, env)?,
            })
        }
        ServiceSource::Command { bin } => json!({
            "command": bin,
            "args": [],
            "env": expand_env(&s.env, env)?,
        }),
        ServiceSource::Url(u) => json!({ "type": "http", "url": u }),
    };
    Ok(entry)
}

/// Outcome of merging skid-managed services into an existing service config file.
#[derive(Debug, PartialEq, Eq)]
pub struct MergedServiceConfig {
    /// True iff at least one managed entry needs to be created, updated, or removed
    /// (or the file does not exist yet and at least one service is desired).
    pub changed: bool,
    /// Pretty-printed JSON to write when `changed` is true (empty when `changed` is false).
    pub content: String,
}

/// Merge desired `services` and `previously_managed` (skid-owned server names from the
/// service marker) into `existing` (raw bytes of the current file, or `None` if absent).
///
/// Non-destructive by contract:
/// - Unrelated top-level keys (e.g. `numStartups`, `projects`, `oauthAccount` in
///   `~/.claude.json`) are preserved verbatim.
/// - Entries inside `"mcpServers"` that are neither in `services` nor in
///   `previously_managed` (user-managed servers) are preserved verbatim.
/// - Only entries in `previously_managed` that are no longer in `services` are removed.
/// - Corrupt or non-object existing JSON is an error and is never silently overwritten.
pub fn merge_service_config(
    existing: Option<&[u8]>,
    services: &[&Service],
    previously_managed: &BTreeSet<String>,
    env: &BTreeMap<String, String>,
    shape: McpShape,
) -> Result<MergedServiceConfig> {
    let mut desired: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for s in services {
        desired.insert(s.name.clone(), gen_service_entry(s, env)?);
    }
    match shape {
        McpShape::Claude => merge_mcp_servers_json(existing, &desired, previously_managed),
    }
}

fn merge_mcp_servers_json(
    existing: Option<&[u8]>,
    desired: &BTreeMap<String, serde_json::Value>,
    previously_managed: &BTreeSet<String>,
) -> Result<MergedServiceConfig> {
    if desired.is_empty() && previously_managed.is_empty() {
        return Ok(MergedServiceConfig {
            changed: false,
            content: String::new(),
        });
    }

    let (mut root, file_missing) = match existing {
        None => {
            if desired.is_empty() {
                return Ok(MergedServiceConfig {
                    changed: false,
                    content: String::new(),
                });
            }
            (serde_json::Map::new(), true)
        }
        Some(bytes) => {
            let val: serde_json::Value = serde_json::from_slice(bytes)
                .map_err(|e| anyhow::anyhow!("existing service config is invalid JSON: {e}"))?;
            let serde_json::Value::Object(map) = val else {
                bail!("existing service config must be a JSON object");
            };
            (map, false)
        }
    };

    let (mut servers, mut changed) = match root.get("mcpServers") {
        None | Some(serde_json::Value::Null) => {
            if desired.is_empty() {
                return Ok(MergedServiceConfig {
                    changed: false,
                    content: String::new(),
                });
            }
            (serde_json::Map::new(), true)
        }
        Some(serde_json::Value::Object(m)) => (m.clone(), file_missing),
        Some(_) => bail!("expected \"mcpServers\" in service config to be a JSON object"),
    };

    for (name, entry) in desired {
        if servers.contains_key(name) && !previously_managed.contains(name) {
            bail!(
                "service {name:?} already exists in \"mcpServers\" and is not managed by skid; \
                 remove or rename it before letting skid manage it"
            );
        }
        if servers.get(name) != Some(entry) {
            servers.insert(name.clone(), entry.clone());
            changed = true;
        }
    }
    for old_name in previously_managed {
        if !desired.contains_key(old_name) && servers.remove(old_name).is_some() {
            changed = true;
        }
    }

    if !changed {
        return Ok(MergedServiceConfig {
            changed: false,
            content: String::new(),
        });
    }

    root.insert("mcpServers".to_string(), serde_json::Value::Object(servers));
    let content = serde_json::to_string_pretty(&serde_json::Value::Object(root))? + "\n";
    Ok(MergedServiceConfig {
        changed: true,
        content,
    })
}

/// Extract the `"mcpServers"` map from a parsed service config file, validating its shape.
pub fn extract_mcp_servers(
    bytes: &[u8],
    shape: McpShape,
) -> Result<Option<serde_json::Map<String, serde_json::Value>>> {
    let val: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| anyhow::anyhow!("invalid JSON: {e}"))?;
    let serde_json::Value::Object(root) = val else {
        bail!("top-level JSON value is not an object");
    };
    match shape {
        McpShape::Claude => match root.get("mcpServers") {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::Object(m)) => Ok(Some(m.clone())),
            Some(_) => bail!("\"mcpServers\" is not a JSON object"),
        },
    }
}

/// Generate a standalone per-agent service declaration file (used in golden tests).
#[cfg(test)]
pub fn gen_service_config(
    services: &[&Service],
    env: &BTreeMap<String, String>,
    shape: McpShape,
) -> Result<String> {
    let merged = merge_service_config(None, services, &BTreeSet::new(), env, shape)?;
    if merged.changed {
        Ok(merged.content)
    } else {
        match shape {
            McpShape::Claude => {
                Ok(serde_json::to_string_pretty(&json!({ "mcpServers": {} }))? + "\n")
            }
        }
    }
}

fn expand_env(
    vars: &BTreeMap<String, String>,
    env: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    let mut out = serde_json::Map::new();
    for (k, v) in vars {
        out.insert(k.clone(), json!(expand_var(v, env)?));
    }
    Ok(out.into())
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
    use crate::spec::Service;

    fn svc(name: &str, source: &str, version: Option<&str>) -> Service {
        Service {
            name: name.into(),
            kind: "mcp".into(),
            source: source.into(),
            version: version.map(str::to_string),
            env: BTreeMap::new(),
            agents: vec![],
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn entry_names_follow_mode() {
        let t = Placement {
            mode: Mode::Tree,
            dir: "/x".into(),
        };
        let f = Placement {
            mode: Mode::File,
            dir: "/x".into(),
        };
        assert_eq!(t.entry_name("alpha"), "alpha");
        assert_eq!(f.entry_name("alpha"), "alpha.md");
    }

    #[test]
    fn claude_mcp_generation_is_golden() {
        let mut s = svc("context7", "npx:@upstash/context7-mcp", Some("0.7.5"));
        s.env.insert("API_KEY_ENV".into(), "${TOKEN}".into());
        let env = BTreeMap::from([("TOKEN".to_string(), "sekrit".to_string())]);
        let out = gen_service_config(&[&s], &env, McpShape::Claude).unwrap();
        assert_eq!(
            out,
            "{\n  \"mcpServers\": {\n    \"context7\": {\n      \"args\": [\n        \"-y\",\n        \"@upstash/context7-mcp@0.7.5\"\n      ],\n      \"command\": \"npx\",\n      \"env\": {\n        \"API_KEY_ENV\": \"sekrit\"\n      }\n    }\n  }\n}\n"
        );
    }

    #[test]
    fn uvx_service_emits_no_dash_y_and_preserves_version_pin() {
        let unpinned = svc("fetch", "uvx:mcp-server-fetch", None);
        let pinned = svc("ruff-mcp", "uvx:ruff-mcp", Some("0.4.2"));
        let env = BTreeMap::new();

        let e1 = gen_service_entry(&unpinned, &env).unwrap();
        assert_eq!(e1["command"], "uvx");
        assert_eq!(e1["args"], json!(["mcp-server-fetch"]));

        let e2 = gen_service_entry(&pinned, &env).unwrap();
        assert_eq!(e2["command"], "uvx");
        assert_eq!(e2["args"], json!(["ruff-mcp@0.4.2"]));
    }

    #[test]
    fn url_service_is_wrapped_in_mcp_servers() {
        let s = svc("gh", "url:https://api.githubcopilot.com/mcp/", None);
        let out = gen_service_config(&[&s], &BTreeMap::new(), McpShape::Claude).unwrap();
        let val: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(val["mcpServers"]["gh"]["type"], "http");
        assert_eq!(
            val["mcpServers"]["gh"]["url"],
            "https://api.githubcopilot.com/mcp/"
        );
    }

    #[test]
    fn merge_preserves_unrelated_keys_and_unmanaged_servers() {
        let existing = br#"{
  "numStartups": 42,
  "oauthAccount": {"emailAddress": "dev@example.com"},
  "projects": {"/work/app": {"allowedTools": ["Bash"]}},
  "mcpServers": {
    "hand-written": {"command": "my-bin", "args": ["--flag"]}
  }
}"#;
        let s1 = svc("fetch", "uvx:mcp-server-fetch", None);
        let env = BTreeMap::new();

        // Add managed server: preserves unrelated top-level keys AND unmanaged server
        let merged = merge_service_config(
            Some(existing),
            &[&s1],
            &BTreeSet::new(),
            &env,
            McpShape::Claude,
        )
        .unwrap();
        assert!(merged.changed);
        let v: serde_json::Value = serde_json::from_str(&merged.content).unwrap();
        assert_eq!(v["numStartups"], 42);
        assert_eq!(v["oauthAccount"]["emailAddress"], "dev@example.com");
        assert_eq!(v["projects"]["/work/app"]["allowedTools"], json!(["Bash"]));
        assert_eq!(v["mcpServers"]["hand-written"]["command"], "my-bin");
        assert_eq!(v["mcpServers"]["fetch"]["command"], "uvx");
        assert_eq!(
            v["mcpServers"]["fetch"]["args"],
            json!(["mcp-server-fetch"])
        );

        // Idempotent: even if Claude Code updates numStartups, no rewrite is triggered
        let mut after_claude = v.clone();
        after_claude["numStartups"] = json!(43);
        let after_bytes = serde_json::to_vec(&after_claude).unwrap();
        let managed = BTreeSet::from(["fetch".to_string()]);
        let noop =
            merge_service_config(Some(&after_bytes), &[&s1], &managed, &env, McpShape::Claude)
                .unwrap();
        assert!(
            !noop.changed,
            "unrelated key edits must not trigger rewrite"
        );

        // Remove managed server: removes ONLY `fetch`, preserves everything else
        let removed =
            merge_service_config(Some(&after_bytes), &[], &managed, &env, McpShape::Claude)
                .unwrap();
        assert!(removed.changed);
        let v2: serde_json::Value = serde_json::from_str(&removed.content).unwrap();
        assert_eq!(v2["numStartups"], 43);
        assert_eq!(v2["oauthAccount"]["emailAddress"], "dev@example.com");
        assert_eq!(v2["mcpServers"]["hand-written"]["command"], "my-bin");
        assert!(v2["mcpServers"].get("fetch").is_none());

        // Corrupt existing JSON is refused rather than silently overwritten
        assert!(
            merge_service_config(
                Some(b"{broken"),
                &[&s1],
                &BTreeSet::new(),
                &env,
                McpShape::Claude
            )
            .is_err()
        );
        assert!(
            merge_service_config(
                Some(b"{\"mcpServers\": \"not-an-object\"}"),
                &[&s1],
                &BTreeSet::new(),
                &env,
                McpShape::Claude
            )
            .is_err()
        );

        // Same-name unmanaged server must NOT be silently overwritten or claimed
        let collision = svc("hand-written", "uvx:other-pkg", None);
        let err = merge_service_config(
            Some(existing),
            &[&collision],
            &BTreeSet::new(),
            &env,
            McpShape::Claude,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("not managed by skid"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unset_var_fails_the_sync() {
        let mut s = svc("x", "npx:some-pkg", None);
        s.env.insert("K".into(), "${MISSING}".into());
        let err = gen_service_config(&[&s], &BTreeMap::new(), McpShape::Claude).unwrap_err();
        assert!(err.to_string().contains("MISSING"), "{err}");
    }

    #[test]
    fn expand_var_handles_multiple_and_nested() {
        let env = BTreeMap::from([
            ("A".to_string(), "1".to_string()),
            ("B".to_string(), "2".to_string()),
        ]);
        assert_eq!(expand_var("${A}-${B}", &env).unwrap(), "1-2");
        assert_eq!(expand_var("plain", &env).unwrap(), "plain");
    }
}
