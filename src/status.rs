//! The read-only counterpart to sync: presence + local compare + backups.
//! Offline by default; touches the network only when `--verify-services` is passed (arch §6).

use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::adapters::{self, McpShape, Mode};
use crate::engine::EnvPaths;
use crate::errors::SkidError;
use crate::fetch;
use crate::spec::{Content, ContentSource, Service, ServiceSource, all_agents};

#[derive(Clone, Debug, serde::Serialize)]
pub struct StatusRow {
    pub agent: String,
    pub class: String,
    pub name: String,
    pub state: String,
    pub note: String,
}

impl StatusRow {
    fn dirty(&self) -> bool {
        matches!(
            self.state.as_str(),
            "missing" | "drift" | "not installed" | "no adapter" | "no placement" | "unrecorded"
        )
    }
}

pub fn status(p: &EnvPaths, verify_services: bool) -> Result<(Vec<StatusRow>, bool)> {
    if !p.spec.exists() {
        return Err(SkidError::NoSpec(p.spec.clone()).into());
    }
    let spec = crate::spec::load(&p.spec)?;
    let ads = adapters::adapters();
    let proc_env: BTreeMap<String, String> = std::env::vars().collect();
    let mut rows: Vec<StatusRow> = Vec::new();

    for agent in all_agents(&spec) {
        let ad = adapters::find(&ads, &agent);
        // content
        for unit in &spec.content {
            if !unit.agents_for(&spec).iter().any(|a| a == &agent) {
                continue;
            }
            let state_note = match ad {
                None => (
                    "no adapter".to_string(),
                    format!("{agent} has no placement facts"),
                ),
                Some(ad) => {
                    // kind check first: a unit whose kind has no placement for this
                    // agent is reported as such, regardless of dir presence
                    let worst: Option<(String, String)> = match ad.placements.get(&unit.kind) {
                        None => Some((
                            "no placement".to_string(),
                            format!("{agent} has no placement for kind {}", unit.kind),
                        )),
                        Some(placements) => {
                            let installed =
                                ad.placements.values().flatten().any(|pl| pl.dir.exists());
                            if !installed {
                                Some((
                                    "not installed".to_string(),
                                    "agent dirs missing".to_string(),
                                ))
                            } else {
                                let mut w: Option<(String, String)> = None;
                                for pl in placements {
                                    let target = pl.dir.join(pl.entry_name(&unit.name));
                                    let sn = check_content(&target, pl.mode == Mode::File, unit, p);
                                    if w.is_none()
                                        || state_dirty_rank(&sn.0)
                                            > state_dirty_rank(&w.as_ref().unwrap().0)
                                    {
                                        w = Some(sn);
                                    }
                                }
                                w.or(Some(("ok".into(), String::new())))
                            }
                        }
                    };
                    worst.unwrap_or(("ok".into(), String::new()))
                }
            };
            rows.push(StatusRow {
                agent: agent.clone(),
                class: "content".into(),
                name: unit.name.clone(),
                state: state_note.0,
                note: state_note.1,
            });
        }
        // services + config
        for svc in &spec.services {
            if !svc.agents_for(&spec).iter().any(|a| a == &agent) {
                continue;
            }
            let state_note = match ad {
                None => (
                    "no adapter".to_string(),
                    format!("{agent} has no placement facts"),
                ),
                Some(ad) => match &ad.service_file {
                    None => (
                        "not managed".to_string(),
                        "no service-file slot for this agent (v1)".into(),
                    ),
                    Some((path, shape)) => {
                        let svc_installed = path.parent().map(|p| p.exists()).unwrap_or(false);
                        if !svc_installed {
                            (
                                "not installed".to_string(),
                                "agent dirs missing".to_string(),
                            )
                        } else {
                            check_service(path, svc, *shape, &proc_env, verify_services)
                        }
                    }
                },
            };
            rows.push(StatusRow {
                agent: agent.clone(),
                class: "service".into(),
                name: svc.name.clone(),
                state: state_note.0,
                note: state_note.1,
            });
        }
    }

    // unrecorded pins
    for unit in &spec.content {
        if unit.pin().is_none() {
            rows.push(StatusRow {
                agent: "-".into(),
                class: "spec".into(),
                name: unit.name.clone(),
                state: "unrecorded".into(),
                note: "run `skid update <name>` to record the pin".into(),
            });
        }
    }
    for svc in &spec.services {
        if svc.version.is_none()
            && matches!(
                ServiceSource::parse(&svc.source),
                Ok(ServiceSource::Npx { .. })
            )
        {
            rows.push(StatusRow {
                agent: "-".into(),
                class: "spec".into(),
                name: svc.name.clone(),
                state: "unrecorded".into(),
                note: "run `skid update <name>` to record the pin".into(),
            });
        }
    }
    // a corrupt `.skid` marker silently disables the removal pass (fail-closed, but
    // invisible): surface it so the user can delete the marker and re-sync
    for ad in &ads {
        for placements in ad.placements.values() {
            for pl in placements {
                if crate::engine::marker_health(&pl.dir) == Some(false) {
                    rows.push(StatusRow {
                        agent: ad.id.clone(),
                        class: "marker".into(),
                        name: pl.dir.display().to_string(),
                        state: "drift".into(),
                        note: "corrupt .skid marker — removals are disabled here; delete the marker and re-sync".into(),
                    });
                }
            }
        }
        if let Some((path, shape)) = &ad.service_file {
            if crate::engine::service_marker_health(&p.home, &ad.id) == Some(false) {
                rows.push(StatusRow {
                    agent: ad.id.clone(),
                    class: "marker".into(),
                    name: path.display().to_string(),
                    state: "drift".into(),
                    note: "corrupt service marker — service removals are disabled here; delete the marker and re-sync".into(),
                });
            } else if path.exists()
                && let Ok(bytes) = fs_err::read(path)
                && let Ok(Some(servers)) = adapters::extract_mcp_servers(&bytes, *shape)
            {
                let managed = crate::engine::load_service_managed(&p.home, &ad.id);
                for name in managed {
                    let wanted = spec
                        .services
                        .iter()
                        .any(|s| s.name == name && s.agents_for(&spec).iter().any(|a| a == &ad.id));
                    if !wanted && servers.contains_key(&name) {
                        rows.push(StatusRow {
                            agent: ad.id.clone(),
                            class: "service".into(),
                            name,
                            state: "drift".into(),
                            note: "stale managed service still declared — run `skid sync`".into(),
                        });
                    }
                }
            }
        }
    }

    // backups surfaced (never auto-deleted)
    for b in find_backups(&ads) {
        rows.push(StatusRow {
            agent: "-".into(),
            class: "backup".into(),
            name: b.0,
            state: "backup".into(),
            note: b.1,
        });
    }

    let dirty = rows.iter().any(StatusRow::dirty);
    Ok((rows, dirty))
}

fn state_dirty_rank(state: &str) -> u8 {
    match state {
        "ok" => 0,
        "not managed" => 1,
        "no adapter" | "no placement" => 1,
        "drift" => 2,
        "missing" | "not installed" => 3,
        _ => 2,
    }
}

fn check_content(target: &Path, is_file: bool, unit: &Content, p: &EnvPaths) -> (String, String) {
    if !target.exists() {
        return (
            "missing".into(),
            format!("{} not placed at {}", unit.name, target.display()),
        );
    }
    let reference: Option<PathBuf> = match ContentSource::parse(&unit.source) {
        Ok(ContentSource::Path(path)) => {
            if !path.exists() {
                return (
                    "drift".into(),
                    "source missing — fix the source or remove the entry".into(),
                );
            }
            match &unit.hash {
                Some(pin) => match fetch::hash_path(&path) {
                    Ok(h) if h == *pin => Some(path),
                    Ok(_) => {
                        return (
                            "drift".into(),
                            "source changed since the pin — run `skid update <name>`".into(),
                        );
                    }
                    Err(_) => return ("drift".into(), "source unreadable".into()),
                },
                None => Some(path),
            }
        }
        _ => {
            // The cache is a drift reference only if it is INTACT: the pin marker
            // matches AND the content hash marker matches the current cache bytes.
            // A pin-matching but corrupt cache is not a source — using it would
            // false-flag a healthy placement (or hide a real one). Same integrity
            // model as the cache-fetch guard in the engine.
            let cache = p.home.join("cache").join(&unit.name);
            let pin_file = cache.with_extension("pin");
            let content_file = cache.with_extension("content");
            let pin_matches = unit
                .pin()
                .map(|pin| fs_err::read_to_string(&pin_file).ok().as_deref() == Some(pin))
                .unwrap_or(false);
            let content_matches = fs_err::read_to_string(&content_file)
                .ok()
                .and_then(|expected| {
                    fetch::hash_path(&cache)
                        .ok()
                        .map(|actual| actual == expected)
                })
                .unwrap_or(false);
            if pin_matches && content_matches {
                Some(cache)
            } else {
                None
            }
        }
    };
    match reference {
        None => (
            "ok".into(),
            "presence only — no local reference (run sync)".into(),
        ),
        Some(ref_path) => match (hash_unit(target, is_file), fetch::hash_path(&ref_path)) {
            (Ok(a), Ok(b)) if a == b => ("ok".into(), String::new()),
            (Ok(_), Ok(_)) => (
                "drift".into(),
                "content differs from the source — run `skid sync`".into(),
            ),
            (Err(_), _) => ("drift".into(), "target unreadable".into()),
            _ => ("drift".into(), "source unreadable".into()),
        },
    }
}

fn hash_unit(p: &Path, is_file: bool) -> Result<String> {
    if is_file {
        Ok(fetch::hash_bytes(&fs_err::read(p)?))
    } else {
        fetch::hash_tree(p)
    }
}

fn check_service(
    path: &Path,
    svc: &Service,
    shape: McpShape,
    proc_env: &BTreeMap<String, String>,
    verify: bool,
) -> (String, String) {
    if !path.exists() {
        return (
            "missing".into(),
            format!("declaration file not placed at {}", path.display()),
        );
    }
    let expected = match adapters::gen_service_entry(svc, proc_env) {
        Ok(v) => v,
        Err(e) => return ("drift".into(), format!("cannot generate: {e:#}")),
    };
    let file_state = match fs_err::read(path) {
        Ok(b) => match adapters::extract_mcp_servers(&b, shape) {
            Ok(Some(servers)) if servers.get(&svc.name) == Some(&expected) => {
                ("ok".into(), String::new())
            }
            Ok(Some(servers)) if !servers.contains_key(&svc.name) => (
                "missing".into(),
                format!(
                    "service {} not declared in {} — run `skid sync`",
                    svc.name,
                    path.display()
                ),
            ),
            Ok(None) => (
                "missing".into(),
                format!(
                    "service {} not declared in {} — run `skid sync`",
                    svc.name,
                    path.display()
                ),
            ),
            Ok(Some(_)) => (
                "drift".into(),
                "declaration differs from the spec — run `skid sync`".into(),
            ),
            Err(e) => ("drift".into(), format!("invalid declaration file: {e:#}")),
        },
        Err(_) => ("drift".into(), "unreadable".into()),
    };
    // runtime prerequisite for command: services — the executable must be on PATH.
    // This is a pure PATH search: nothing is ever executed (spec.md §4).
    if let Ok(ServiceSource::Command { bin }) = ServiceSource::parse(&svc.source)
        && !find_on_path(&bin)
    {
        return (
            "missing".into(),
            format!(
                "executable {bin} not on PATH in this environment — install it or remove the service"
            ),
        );
    }
    // npx:/uvx: services launch from a package registry. By default status uses no
    // network, so it CANNOT confirm that the pinned package is still resolvable —
    // say so rather than implying the service is healthy.
    if file_state.0 == "ok" {
        match ServiceSource::parse(&svc.source) {
            Ok(ServiceSource::Npx { pkg }) => {
                let pin = svc.version.as_deref().unwrap_or("unpinned");
                if !verify {
                    return (
                        "ok".into(),
                        format!(
                            "{pkg}@{pin} declared — availability unverified (status uses no network by default; pass --verify-services to check); agent launches it"
                        ),
                    );
                }
                let Some(v) = svc.version.as_deref() else {
                    return (
                        "ok".into(),
                        format!("{pkg} is unpinned — run `skid update` to record a pin"),
                    );
                };
                return match fetch::npm_view_spec(&format!("{pkg}@{v}")) {
                    Ok(got) if got == v => (
                        "ok".into(),
                        format!("{pkg}@{v} verified resolvable in the registry"),
                    ),
                    Ok(got) => (
                        "drift".into(),
                        format!("{pkg}@{v} resolved to {got} — re-check the pin"),
                    ),
                    Err(e) => (
                        "missing".into(),
                        format!(
                            "{pkg}@{v} is NOT resolvable ({e:#}) — the version may be yanked, or the registry is unreachable"
                        ),
                    ),
                };
            }
            Ok(ServiceSource::Uvx { pkg }) => {
                let label = match svc.version.as_deref() {
                    Some(v) => format!("{pkg}@{v}"),
                    None => format!("{pkg} (unpinned)"),
                };
                if !verify {
                    return (
                        "ok".into(),
                        format!(
                            "{label} declared — availability unverified (status uses no network by default); agent launches it"
                        ),
                    );
                }
                return (
                    "ok".into(),
                    format!(
                        "{label} declared — uvx registry verification not implemented in v1; agent launches it"
                    ),
                );
            }
            _ => {}
        }
    }
    file_state
}

/// PATH search for an executable — read-only, never runs anything.
fn find_on_path(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    // POSIX: an empty PATH matches nothing (unlike an unset one)
    if path.is_empty() {
        return false;
    }
    std::env::split_paths(&path).any(|d| {
        let dir = if d.as_os_str().is_empty() {
            Path::new(".")
        } else {
            d.as_ref()
        };
        let cand = dir.join(bin);
        cand.is_file() && is_executable(&cand)
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn find_backups(ads: &[crate::adapters::Adapter]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for ad in ads {
        for placements in ad.placements.values() {
            for pl in placements {
                scan_for_backups(&pl.dir, None, &mut out);
            }
        }
        if let Some((path, _)) = &ad.service_file
            && let Some(parent) = path.parent()
        {
            let prefix = path
                .file_name()
                .map(|n| format!("{}.skid-bak-", n.to_string_lossy()));
            scan_for_backups(parent, prefix.as_deref(), &mut out);
        }
    }
    out
}

fn scan_for_backups(dir: &Path, prefix: Option<&str>, out: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(p) = prefix
            && !name.starts_with(p)
        {
            continue;
        }
        if name.contains(".skid-bak-") {
            out.push((
                name,
                "pre-sync backup — never auto-deleted; delete by hand".into(),
            ));
        }
    }
}

pub fn print_rows(rows: &[StatusRow], json: bool) {
    if json {
        println!("{}", serde_json::to_string_pretty(rows).unwrap());
        return;
    }
    let header = format!(
        "{:<12} {:<9} {:<20} {:<13} {}",
        "AGENT", "CLASS", "NAME", "STATE", "NOTE"
    );
    println!("{header}");
    for r in rows {
        println!(
            "{:<12} {:<9} {:<20} {:<13} {}",
            r.agent, r.class, r.name, r.state, r.note
        );
    }
}
