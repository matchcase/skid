//! The pure function: converge agent directories to the spec (arch §5).
//! Stateless for the derived dirs: no lockfile, no locks, no prompts. Guarded by
//! spec checkpoints (`skid undo`/`skid generations`), which live outside sync.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::adapters;
use crate::errors::SkidError;
use crate::fetch;
use crate::spec::{ContentSource, Service, ServiceSource, Spec};

pub struct EnvPaths {
    pub home: PathBuf,
    pub spec: PathBuf,
}

impl EnvPaths {
    pub fn from_env() -> Result<Self> {
        let home = std::env::var_os("SKID_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::data_dir().map(|d| d.join("skid")))
            .context("cannot determine SKID_HOME (set SKID_HOME or XDG_DATA_HOME)")?;
        let spec = std::env::var_os("SKID_SPEC")
            .map(PathBuf::from)
            .or_else(|| dirs::config_dir().map(|d| d.join("skid").join("skid.toml")))
            .context("cannot determine spec path (set SKID_SPEC or XDG_CONFIG_HOME)")?;
        Ok(EnvPaths { home, spec })
    }
}

/// Exclusive lock over the spec's read-modify-write. The derived-dir concurrency
/// needs no lock (backup + verified-rename converges), but the SPEC FILE is state:
/// `add`/`rm`/`update`/`undo` read it, mutate it, and write it back, so two
/// concurrent mutators could silently drop each other's entry. This guard
/// serializes them via an exclusive flock on a `.skid.lock` next to the spec.
pub struct SpecLock {
    _file: std::fs::File,
}

impl SpecLock {
    pub fn acquire(spec_path: &Path) -> Result<Self> {
        let lock = spec_path.with_file_name(".skid.lock");
        // create the lock file if needed; exclusive flock blocks till the holder
        // releases (or, to avoid wedging, try_lock and fail fast)
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock)?;
        fs2::FileExt::lock_exclusive(&file)?;
        Ok(SpecLock { _file: file })
    }
}

#[derive(Default, Debug)]
pub struct SyncReport {
    pub actions: Vec<String>,
}

impl SyncReport {
    pub fn print(&self, verbose: bool, json: bool) {
        if json {
            let value = serde_json::json!({
                "actions": self.actions,
                "in_sync": self.actions.is_empty(),
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            );
            return;
        }
        if self.actions.is_empty() {
            println!("already in sync");
            return;
        }
        for a in &self.actions {
            if verbose || !a.starts_with("synced ") {
                println!("{a}");
            }
        }
    }
}

// ── sync: the pure function ───────────────────────────────────────────────────────

/// How `sync` and the mutating commands act. `Plan` is a faithful dry-run: it
/// reports every action a real run would take (including stale-staging sweeps)
/// and mutates nothing. `Execute` performs them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SyncMode {
    Plan,
    Execute,
}

impl SyncMode {
    pub fn is_plan(self) -> bool {
        self == SyncMode::Plan
    }
}

/// The adapter facts table (one place to obtain it).
fn ads_for_kinds() -> Vec<adapters::Adapter> {
    adapters::adapters()
}

pub fn sync(spec: &Spec, p: &EnvPaths, mode: SyncMode) -> Result<SyncReport> {
    let ads = adapters::adapters();
    adapters::validate_placements(spec, &ads)?;
    // A kind no adapter anywhere can place is a typo, not a configuration. Reject it
    // HERE, before any mutation: otherwise the unit contributes nothing to the
    // removal pass's "wanted" set, so its existing placement looks stale and gets
    // swept — i.e. a one-character typo would delete a working skill and still exit 0.
    // (A kind that IS known but unsupported by a *particular* agent stays a per-agent
    // report — that is a legitimate limitation, not a typo.)
    let known_kinds = adapters::known_kinds(&ads);
    if !known_kinds.is_empty() {
        for unit in &spec.content {
            if !known_kinds.contains(&unit.kind) {
                let valid = known_kinds.iter().cloned().collect::<Vec<_>>().join(", ");
                bail!(
                    "unit {} has unknown kind {:?} — valid kinds: {valid} (fix `kind` in the spec; nothing was changed)",
                    unit.name,
                    unit.kind
                );
            }
        }
    }
    let mut report = SyncReport::default();
    let proc_env: BTreeMap<String, String> = std::env::vars().collect();
    // marker bookkeeping: per placement dir, names we placed (spec.md §6)
    let mut markers: BTreeMap<PathBuf, DirMarker> = BTreeMap::new();

    // sweep stale half-written copies left by crashed/interrupted syncs — they are
    // skid's own derived garbage ("rerun converges" includes cleaning up after itself).
    // Report (and in Plan mode, only report) so a preview is faithful to a real run.
    {
        let mut sweep =
            |d: &Path, prefix: Option<&str>| sweep_stale_tmp(d, prefix, mode, &mut report);
        let cache_dir = p.home.join("cache");
        if cache_dir.exists() {
            sweep(&cache_dir, None)?;
        }
        let markers_dir = p.home.join("markers");
        if markers_dir.exists() {
            sweep(&markers_dir, None)?;
        }
        for ad in &ads {
            for placements in ad.placements.values() {
                for pl in placements {
                    if pl.dir.exists() {
                        sweep(&pl.dir, None)?;
                    }
                }
            }
            if let Some((path, _)) = &ad.service_file
                && let Some(parent) = path.parent()
                && parent.exists()
            {
                // Restrict to staging files for this service config (e.g.
                // `.claude.json.skid-new-…`) so sweeping `$HOME` never touches
                // unrelated entries.
                let prefix = path
                    .file_name()
                    .map(|n| format!("{}.skid-new-", n.to_string_lossy()));
                sweep(parent, prefix.as_deref())?;
            }
        }
    }

    // 1+2. trees and placements
    for unit in &spec.content {
        let Some(pin) = unit.pin() else {
            return Err(SkidError::UnrecordedPin {
                name: unit.name.clone(),
            }
            .into());
        };
        let resolved: Option<(PathBuf, bool)> = match ContentSource::parse(&unit.source)? {
            ContentSource::Path(path) => {
                if !path.exists() {
                    return Err(SkidError::FetchFailed {
                        src: unit.source.clone(),
                        detail: format!("path does not exist: {}", path.display()),
                    }
                    .into());
                }
                // the pin is a pin: the source must still be what the spec says
                if let Some(pin_hash) = &unit.hash {
                    match fetch::hash_path(&path) {
                        Ok(h) if h != *pin_hash => {
                            return Err(SkidError::FetchFailed {
                                src: unit.source.clone(),
                                detail: format!(
                                    "source changed since the pin was recorded — run `skid update {}`",
                                    unit.name
                                ),
                            }
                            .into());
                        }
                        Err(e) => {
                            return Err(SkidError::FetchFailed {
                                src: unit.source.clone(),
                                detail: format!("source unreadable: {e:#}"),
                            }
                            .into());
                        }
                        _ => {}
                    }
                }
                Some((path.clone(), path.is_file()))
            }
            src => {
                // for git sources the cache root may be a single file (a file-unit
                // subdir like `repo.git/agents/x.md` reparents to the cache root)
                ensure_cached(&src, &unit.name, pin, p, mode)?
                    .map(|cache| (cache.clone(), cache.is_file()))
            }
        };
        let Some((tree, is_file)) = resolved else {
            report
                .actions
                .push(format!("would fetch {} (pin changed)", unit.name));
            continue;
        };
        for agent in unit.agents_for(spec) {
            let Some(ad) = adapters::find(&ads, agent) else {
                report
                    .actions
                    .push(format!("{agent}: no adapter — {} not placed", unit.name));
                continue;
            };
            let Some(placements) = ad.placements.get(&unit.kind) else {
                report.actions.push(format!(
                    "{agent}: no placement for kind {} — {} not placed",
                    unit.kind, unit.name
                ));
                continue;
            };
            for pl in placements {
                let want_file = pl.mode == adapters::Mode::File;
                if want_file != is_file {
                    bail!(
                        "unit {} (kind {}) requires {} source, got {} — fix `kind` in the spec or use a {} source",
                        unit.name,
                        unit.kind,
                        if want_file { "a file" } else { "a directory" },
                        if is_file { "a file" } else { "a directory" },
                        if want_file { "file" } else { "directory" },
                    );
                }
                let entry = pl.entry_name(&unit.name);
                let target = pl.dir.join(&entry);
                let same = match (hash_unit(&target, is_file), hash_unit(&tree, is_file)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => false,
                };
                if same {
                    markers
                        .entry(pl.dir.clone())
                        .or_insert_with(|| load_marker(&pl.dir))
                        .managed
                        .insert(entry.clone(), pin.to_string());
                    continue;
                }
                if mode.is_plan() {
                    report
                        .actions
                        .push(format!("would sync {} → {}", unit.name, target.display()));
                    continue;
                }
                fs_err::create_dir_all(&pl.dir)?;
                if target.exists() {
                    // re-check: a concurrent sync may have converged the target
                    // since our `same` check — never back up already-converged content
                    let converged = match (hash_unit(&target, is_file), hash_unit(&tree, is_file)) {
                        (Ok(a), Ok(b)) => a == b,
                        _ => false,
                    };
                    if converged {
                        markers
                            .entry(pl.dir.clone())
                            .or_insert_with(|| load_marker(&pl.dir))
                            .managed
                            .insert(entry.clone(), pin.to_string());
                        continue;
                    }
                    backup(&target, &mut report)?;
                }
                // pid-qualified tmp: no other process can ever touch it; stale ones
                // from dead pids are swept by sweep_stale_tmp
                let tmp = target.with_file_name(format!(
                    "{entry}.skid-new-{}-{}",
                    std::process::id(),
                    ts()
                ));
                copy_unit(&tree, is_file, &tmp)?;
                // never rename a partial copy into place: verify it first
                let verified = match (hash_unit(&tmp, is_file), hash_unit(&tree, is_file)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => false,
                };
                if !verified {
                    remove_any(&tmp);
                    bail!(
                        "copy of {} failed verification (concurrent modification?) — re-run `skid sync`",
                        unit.name
                    );
                }
                match fs_err::rename(&tmp, &target) {
                    Ok(()) => {}
                    Err(e)
                        if e.kind() == std::io::ErrorKind::DirectoryNotEmpty
                            || e.kind() == std::io::ErrorKind::AlreadyExists =>
                    {
                        // a concurrent sync placed the target first — accept it if
                        // it is the same verified tree, else fail loudly
                        remove_any(&tmp);
                        let converged =
                            match (hash_unit(&target, is_file), hash_unit(&tree, is_file)) {
                                (Ok(a), Ok(b)) => a == b,
                                _ => false,
                            };
                        if !converged {
                            bail!(
                                "target {} changed during sync — re-run `skid sync`",
                                target.display()
                            );
                        }
                    }
                    Err(e) => return Err(e.into()),
                }
                markers
                    .entry(pl.dir.clone())
                    .or_insert_with(|| load_marker(&pl.dir))
                    .managed
                    .insert(entry.clone(), pin.to_string());
                report
                    .actions
                    .push(format!("synced {} → {}", unit.name, target.display()));
            }
        }
    }

    // 3. removals: only entries skid itself placed (`.skid` marker), no longer in the
    // spec, are backed up and removed. Never-managed entries are left alone.
    // The wanted set is per placement DIR — the union of entry names assigned to any
    // adapter claiming that dir — so adapters sharing a dir never thrash each other.
    let mut expected_by_dir: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    for unit in &spec.content {
        for agent in unit.agents_for(spec) {
            if let Some(ad) = adapters::find(&ads, agent)
                && let Some(placements) = ad.placements.get(&unit.kind)
            {
                for pl in placements {
                    expected_by_dir
                        .entry(pl.dir.clone())
                        .or_default()
                        .push(pl.entry_name(&unit.name));
                }
            }
        }
    }
    for ad in &ads {
        for placements in ad.placements.values() {
            for pl in placements {
                let dir = &pl.dir;
                if !dir.exists() {
                    continue;
                }
                let marker = markers
                    .entry(dir.clone())
                    .or_insert_with(|| load_marker(dir));
                let managed: Vec<String> = marker.managed.keys().cloned().collect();
                for name in managed {
                    let wanted = expected_by_dir
                        .get(dir)
                        .map(|v| v.iter().any(|n| n == &name))
                        .unwrap_or(false);
                    if wanted {
                        continue;
                    }
                    let target = dir.join(&name);
                    if !target.exists() {
                        marker.managed.remove(&name);
                        continue;
                    }
                    if mode.is_plan() {
                        report
                            .actions
                            .push(format!("would back up and remove {}", target.display()));
                        continue;
                    }
                    backup(&target, &mut report)?;
                    marker.managed.remove(&name);
                }
                if !mode.is_plan() {
                    save_marker(dir, marker)?;
                }
            }
        }
    }

    // 4. service declaration files — non-destructive merge of managed entries.
    // Iterates all adapters (not just agents still in the spec) so removing the
    // last service for an agent still cleans up its skid-managed entry while
    // leaving unrelated top-level keys and unmanaged servers untouched.
    for ad in &ads {
        let Some((path, shape)) = &ad.service_file else {
            continue;
        };
        let svcs: Vec<&Service> = spec
            .services
            .iter()
            .filter(|s| s.agents_for(spec).iter().any(|a| a == &ad.id))
            .collect();
        let prev_managed = load_service_managed(&p.home, &ad.id);
        if svcs.is_empty() && prev_managed.is_empty() {
            continue; // never touch a file the spec doesn't back
        }
        // Resolve symlinks to their canonical target so dotfile symlinks stay intact;
        // refuse dangling symlinks rather than silently replacing them with a regular file.
        let target = match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                fs_err::canonicalize(path).with_context(|| {
                    format!("resolving symlinked service config {}", path.display())
                })?
            }
            Ok(_) => path.to_path_buf(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => path.to_path_buf(),
            Err(e) => return Err(e).with_context(|| format!("inspecting {}", path.display())),
        };
        let (existing, orig_perms, orig_snap) = match fs_err::metadata(&target) {
            Ok(meta) => {
                let snap = file_snapshot(&meta);
                let perms = meta.permissions();
                let bytes = fs_err::read(&target)?;
                (Some(bytes), Some(perms), Some(snap))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None, None),
            Err(e) => return Err(e).with_context(|| format!("stat {}", target.display())),
        };
        let merged = adapters::merge_service_config(
            existing.as_deref(),
            &svcs,
            &prev_managed,
            &proc_env,
            *shape,
        )
        .with_context(|| format!("merging services into {}", path.display()))?;

        let desired_managed: BTreeSet<String> = svcs.iter().map(|s| s.name.clone()).collect();

        if !merged.changed {
            if !mode.is_plan() && prev_managed != desired_managed {
                save_service_marker(&p.home, &ad.id, &desired_managed)?;
            }
            continue;
        }
        if mode.is_plan() {
            report
                .actions
                .push(format!("would write {}", path.display()));
            continue;
        }
        if let Some(parent) = target.parent() {
            fs_err::create_dir_all(parent)?;
        }
        // Re-check target snapshot before backing up and replacing so a concurrent writer
        // (e.g. a running Claude Code process) is never silently clobbered.
        let current_snap = match std::fs::metadata(&target) {
            Ok(m) => Some(file_snapshot(&m)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("re-checking {}", target.display())),
        };
        if current_snap != orig_snap {
            bail!(
                "{} changed concurrently during sync; refusing to overwrite — re-run `skid sync`",
                target.display()
            );
        }
        if let Some(orig_bytes) = &existing {
            backup_copy(&target, orig_bytes, orig_perms.as_ref(), &mut report)?;
        }
        let file_name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "config".into());
        let tmp = target.with_file_name(format!(
            "{file_name}.skid-new-{}-{}",
            std::process::id(),
            unique_ts()
        ));
        write_with_perms(&tmp, merged.content.as_bytes(), orig_perms.as_ref())?;
        // Final snapshot check right before atomic replace.
        let pre_rename_snap = match std::fs::metadata(&target) {
            Ok(m) => Some(file_snapshot(&m)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e).with_context(|| format!("re-checking {}", target.display()));
            }
        };
        if pre_rename_snap != orig_snap {
            let _ = std::fs::remove_file(&tmp);
            bail!(
                "{} changed concurrently during sync; refusing to overwrite — re-run `skid sync`",
                target.display()
            );
        }
        // atomic replace: the live config file is never absent on disk
        if let Err(e) = fs_err::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        save_service_marker(&p.home, &ad.id, &desired_managed)?;
        report.actions.push(format!("wrote {}", path.display()));
    }

    Ok(report)
}

// ── cache (derived, deletable) ─────────────────────────────────────────────────────

fn ensure_cached(
    src: &ContentSource,
    name: &str,
    pin: &str,
    p: &EnvPaths,
    mode: SyncMode,
) -> Result<Option<PathBuf>> {
    let cache = p.home.join("cache").join(name);
    let pin_file = cache.with_extension("pin"); // sibling markers, never inside the tree
    let content_file = cache.with_extension("content");
    // Reuse the cache only if the pin matches AND the content is intact. The pin
    // alone is not enough: a corrupt-but-pin-matching cache would otherwise
    // silently poison the agent's skill dir (verified end-to-end). So we store a
    // content hash and verify it on every hit — same integrity model as `path:`.
    if pin_file.exists()
        && fs_err::read_to_string(&pin_file).ok().as_deref() == Some(pin)
        && let Some(expected) = fs_err::read_to_string(&content_file).ok()
        && let Ok(actual) = fetch::hash_path(&cache)
        && actual == expected
    {
        return Ok(Some(cache));
    }
    if mode.is_plan() {
        return Ok(None);
    }
    let tmp = cache.with_file_name(format!("{name}.skid-new-{}-{}", std::process::id(), ts()));
    fetch::checkout_content(src, pin, &tmp).map_err(|e| SkidError::FetchFailed {
        src: src.describe(),
        detail: format!("{e:#}"),
    })?;
    if cache.exists() {
        remove_any(&cache); // derived — safe to drop (may be a file for file-units)
    }
    fs_err::create_dir_all(p.home.join("cache"))?;
    fs_err::rename(&tmp, &cache)?;
    fs_err::write(&pin_file, pin)?;
    let content_hash = fetch::hash_path(&cache)?; // must match what sync will use
    fs_err::write(&content_file, &content_hash)?;
    Ok(Some(cache))
}

// ── commands ───────────────────────────────────────────────────────────────────────

pub fn init(p: &EnvPaths) -> Result<()> {
    if p.spec.exists() {
        bail!("spec already exists at {}", p.spec.display());
    }
    let spec = Spec {
        env: crate::spec::Env {
            agents: vec!["claude-code".into()],
        },
        content: Vec::new(),
        services: Vec::new(),
    };
    crate::spec::save(&spec, &p.spec)?;
    crate::checkpoint::record(&p.home, &spec, &spec)?;
    eprintln!(
        "wrote {} — edit [env].agents, add content/service entries, then run `skid sync`",
        p.spec.display()
    );
    Ok(())
}

pub fn add(
    p: &EnvPaths,
    spec_str: &str,
    agents: Option<&str>,
    pin: Option<&str>,
    kind: Option<&str>,
    mode: SyncMode,
) -> Result<SyncReport> {
    let _lock = SpecLock::acquire(&p.spec)?;
    let mut spec = load_or_default(p)?;
    let before = spec.clone();
    let agents_list = parse_agents(agents);
    if looks_like_service(spec_str) {
        if kind.is_some() {
            bail!("--kind applies to content units only (a service is always kind \"mcp\")");
        }
        let src = ServiceSource::parse(spec_str)?;
        let name = derive_service_name(&src, spec_str)?;
        if spec.services.iter().any(|s| s.name == name) {
            bail!("service {name} already in the spec");
        }
        let mut svc = Service {
            name: name.clone(),
            kind: "mcp".into(),
            source: spec_str.to_string(),
            version: None,
            env: BTreeMap::new(),
            agents: agents_list,
            metadata: BTreeMap::new(),
        };
        if let ServiceSource::Npx { pkg } = &src {
            let v = fetch::npm_view_version(pkg).map_err(|e| SkidError::FetchFailed {
                src: spec_str.to_string(),
                detail: format!("{e:#}"),
            })?;
            eprintln!("{name}: pinning {pkg}@{v}");
            svc.version = Some(v);
        }
        if !mode.is_plan() {
            spec.services.push(svc);
            crate::spec::save(&spec, &p.spec)?;
            checkpoint_change(&before, &spec, p)?;
        }
        sync(&spec, p, mode)
    } else {
        let src = ContentSource::parse(spec_str)?;
        let name = derive_content_name(&src)?;
        if spec.content.iter().any(|c| c.name == name) {
            bail!("content {name} already in the spec");
        }
        let mut unit = crate::spec::Content {
            name: name.clone(),
            kind: "skill".into(),
            source: spec_str.to_string(),
            revision: None,
            hash: None,
            agents: agents_list,
            metadata: BTreeMap::new(),
        };
        // derive the kind from the source shape: a file source (or a git subdir
        // ending in .md) is a file-unit → subagent; everything else is a tree → skill
        let is_file_unit = match &src {
            ContentSource::Path(p) => p.is_file(),
            _ => src.subdir().map(|s| s.ends_with(".md")).unwrap_or(false),
        };
        if is_file_unit {
            unit.kind = "subagent".into();
        }
        // an explicit --kind wins over the derived one (e.g. a `.md` file that is a
        // slash command rather than a subagent); validated against the facts table
        // so a typo fails here with a clean message instead of silently not placing
        if let Some(k) = kind {
            let known = adapters::known_kinds(&ads_for_kinds());
            if !known.contains(k) {
                let valid = known.iter().cloned().collect::<Vec<_>>().join(", ");
                bail!("unknown kind {k:?} — valid kinds: {valid}");
            }
            unit.kind = k.to_string();
        }
        eprintln!("{name}: kind {} from {}", unit.kind, src.describe());
        match &src {
            ContentSource::Path(path) => {
                if !path.exists() {
                    bail!("path does not exist: {}", path.display());
                }
                let h = fetch::hash_path(path)?;
                unit.hash = Some(h);
            }
            _ => {
                let url = src.git_url().expect("git source");
                let sha = match pin {
                    Some(r) => {
                        fetch::git_resolve_ref(&url, r).map_err(|e| SkidError::FetchFailed {
                            src: spec_str.to_string(),
                            detail: format!("{e:#}"),
                        })?
                    }
                    None => fetch::git_head_sha(&url).map_err(|e| SkidError::FetchFailed {
                        src: spec_str.to_string(),
                        detail: format!("{e:#}"),
                    })?,
                };
                eprintln!("{name}: pinning {}@{sha:.12}", src.describe());
                unit.revision = Some(sha);
            }
        }
        if !mode.is_plan() {
            spec.content.push(unit);
            crate::spec::save(&spec, &p.spec)?;
            checkpoint_change(&before, &spec, p)?;
        }
        sync(&spec, p, mode)
    }
}

pub fn rm(p: &EnvPaths, name: &str, mode: SyncMode) -> Result<SyncReport> {
    let _lock = SpecLock::acquire(&p.spec)?;
    if !p.spec.exists() {
        return Err(SkidError::NoSpec(p.spec.clone()).into());
    }
    let mut spec = crate::spec::load(&p.spec)?;
    let before = spec.clone();
    let before_count = spec.content.len() + spec.services.len();
    spec.content.retain(|c| c.name != name);
    spec.services.retain(|s| s.name != name);
    if spec.content.len() + spec.services.len() == before_count {
        return Err(SkidError::NoSuchEntry {
            name: name.to_string(),
        }
        .into());
    }
    if !mode.is_plan() {
        crate::spec::save(&spec, &p.spec)?;
        checkpoint_change(&before, &spec, p)?;
    }
    sync(&spec, p, mode)
}

pub fn update(p: &EnvPaths, names: &[String], mode: SyncMode) -> Result<SyncReport> {
    let _lock = SpecLock::acquire(&p.spec)?;
    if !p.spec.exists() {
        return Err(SkidError::NoSpec(p.spec.clone()).into());
    }
    let mut spec = crate::spec::load(&p.spec)?;
    let before = spec.clone();
    let mut changed: Vec<String> = Vec::new();
    let mut any = false;

    let content_idx: Vec<usize> = (0..spec.content.len())
        .filter(|i| names.is_empty() || names.iter().any(|n| n == &spec.content[*i].name))
        .collect();
    for i in content_idx {
        let unit = &spec.content[i];
        let src = ContentSource::parse(&unit.source)?;
        match &src {
            ContentSource::Path(path) => {
                if !path.exists() {
                    return Err(SkidError::FetchFailed {
                        src: unit.source.clone(),
                        detail: format!("path does not exist: {}", path.display()),
                    }
                    .into());
                }
                let new_hash = fetch::hash_path(path)?;
                if unit.hash.as_deref() != Some(new_hash.as_str()) {
                    changed.push(format!(
                        "{}: path: hash {} → {}",
                        unit.name,
                        unit.hash.as_deref().map(|h| &h[..12]).unwrap_or("none"),
                        &new_hash[..12]
                    ));
                    spec.content[i].hash = Some(new_hash);
                    any = true;
                }
            }
            _ => {
                let url = src.git_url().expect("git source");
                let new_sha = fetch::git_head_sha(&url).map_err(|e| SkidError::FetchFailed {
                    src: unit.source.clone(),
                    detail: format!("{e:#}"),
                })?;
                let old = unit.revision.clone();
                if old.as_deref() != Some(new_sha.as_str()) {
                    if let Some(old) = &old {
                        match fetch::git_log_summary(&url, old, &new_sha) {
                            Ok(lines) => {
                                for l in lines {
                                    changed.push(format!("  {l}"));
                                }
                            }
                            Err(e) => {
                                changed.push(format!("  (change summary unavailable: {e:#})"))
                            }
                        }
                    }
                    changed.push(format!(
                        "{}: {} → {}",
                        unit.name,
                        old.as_deref().map(|s| &s[..12]).unwrap_or("none"),
                        &new_sha[..12]
                    ));
                    spec.content[i].revision = Some(new_sha);
                    any = true;
                }
            }
        }
    }

    let svc_idx: Vec<usize> = (0..spec.services.len())
        .filter(|i| names.is_empty() || names.iter().any(|n| n == &spec.services[*i].name))
        .collect();
    for i in svc_idx {
        let svc = &spec.services[i];
        if let ServiceSource::Npx { pkg } = ServiceSource::parse(&svc.source)? {
            let new_ver = fetch::npm_view_version(&pkg).map_err(|e| SkidError::FetchFailed {
                src: svc.source.clone(),
                detail: format!("{e:#}"),
            })?;
            if svc.version.as_deref() != Some(new_ver.as_str()) {
                changed.push(format!(
                    "{}: {} → {}",
                    svc.name,
                    svc.version.as_deref().unwrap_or("none"),
                    new_ver
                ));
                spec.services[i].version = Some(new_ver);
                any = true;
            }
        }
    }

    if !any {
        eprintln!("already up to date");
        return Ok(SyncReport::default());
    }
    for line in &changed {
        eprintln!("{line}");
    }
    if !mode.is_plan() {
        crate::spec::save(&spec, &p.spec)?;
        checkpoint_change(&before, &spec, p)?;
    }
    sync(&spec, p, mode)
}

// ── helpers ────────────────────────────────────────────────────────────────────────

/// Append a spec checkpoint for a mutation that changed the spec (nix/guix
/// generation model, scoped to the input file). No-op if the spec didn't change;
/// `record` seeds generation 1 with the pre-change spec so the very first mutation
/// is undoable.
fn checkpoint_change(before: &Spec, after: &Spec, p: &EnvPaths) -> Result<()> {
    // Spec doesn't derive PartialEq; compare by canonical serialization (same
    // semantics the saved checkpoints use).
    let b = toml::to_string_pretty(before)?;
    let a = toml::to_string_pretty(after)?;
    if b == a {
        return Ok(());
    }
    crate::checkpoint::record(&p.home, before, after)?;
    Ok(())
}
/// `.skid` marker in a placement dir: the units skid placed there (name → pin).
/// Makes the removal pass touch only skid's own entries (spec.md §6).
#[derive(Serialize, Deserialize, Default)]
struct DirMarker {
    #[serde(default)]
    managed: BTreeMap<String, String>,
}

/// Marker health for a placement dir. `None` = no marker (never managed by skid),
/// `Some(true)` = present and parsable, `Some(false)` = present but CORRUPT.
/// A corrupt marker silently disables the removal pass (fail-closed: nothing is
/// deleted, but skid stops cleaning up after itself), so `status` surfaces it.
pub fn marker_health(dir: &Path) -> Option<bool> {
    let txt = fs_err::read_to_string(dir.join(".skid")).ok()?;
    Some(serde_json::from_str::<DirMarker>(&txt).is_ok())
}

fn load_marker(dir: &Path) -> DirMarker {
    let path = dir.join(".skid");
    match fs_err::read_to_string(&path) {
        Ok(txt) => serde_json::from_str(&txt).unwrap_or_default(),
        Err(_) => DirMarker::default(),
    }
}

fn save_marker(dir: &Path, m: &DirMarker) -> Result<()> {
    let path = dir.join(".skid");
    let tmp = path.with_file_name(format!(".skid.skid-new-{}-{}", std::process::id(), ts()));
    fs_err::write(&tmp, serde_json::to_string_pretty(m)?)?;
    fs_err::rename(&tmp, &path)?; // file-over-file rename: concurrent saves both succeed
    Ok(())
}

/// Service ownership marker stored under `SKID_HOME/markers/<agent>-services.json`:
/// tracks which server names skid placed into a shared agent config file (such as
/// `~/.claude.json`'s `"mcpServers"`), so removals (`rm`/`undo`) delete only
/// skid-managed entries and never touch unrelated top-level keys or user servers.
#[derive(Serialize, Deserialize, Default)]
struct ServiceMarker {
    #[serde(default)]
    managed: BTreeSet<String>,
}

fn service_marker_path(home: &Path, agent: &str) -> PathBuf {
    home.join("markers").join(format!("{agent}-services.json"))
}

/// Health of an agent's service marker: `None` = no marker, `Some(true)` = valid,
/// `Some(false)` = present but corrupt (fail-closed: removals disabled until fixed).
pub fn service_marker_health(home: &Path, agent: &str) -> Option<bool> {
    let txt = fs_err::read_to_string(service_marker_path(home, agent)).ok()?;
    Some(serde_json::from_str::<ServiceMarker>(&txt).is_ok())
}

pub fn load_service_managed(home: &Path, agent: &str) -> BTreeSet<String> {
    let path = service_marker_path(home, agent);
    match fs_err::read_to_string(&path) {
        Ok(txt) => serde_json::from_str::<ServiceMarker>(&txt)
            .map(|m| m.managed)
            .unwrap_or_default(),
        Err(_) => BTreeSet::new(),
    }
}

fn save_service_marker(home: &Path, agent: &str, managed: &BTreeSet<String>) -> Result<()> {
    let path = service_marker_path(home, agent);
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        "{agent}-services.json.skid-new-{}-{}",
        std::process::id(),
        ts()
    ));
    let marker = ServiceMarker {
        managed: managed.clone(),
    };
    fs_err::write(&tmp, serde_json::to_string_pretty(&marker)?)?;
    fs_err::rename(&tmp, &path)?;
    Ok(())
}

pub fn load_or_default(p: &EnvPaths) -> Result<Spec> {
    if p.spec.exists() {
        crate::spec::load(&p.spec)
    } else {
        Ok(Spec::default())
    }
}

fn looks_like_service(s: &str) -> bool {
    s.starts_with("npx:")
        || s.starts_with("uvx:")
        || s.starts_with("command:")
        || s.starts_with("url:")
}

fn derive_content_name(src: &ContentSource) -> Result<String> {
    let raw = match src {
        // with a subdir, the unit is that subtree (or file) — name it after its
        // last component
        ContentSource::Github { repo, subdir, .. } => match subdir {
            Some(sub) => sub.rsplit('/').next().unwrap_or(sub).to_string(),
            None => repo.clone(),
        },
        ContentSource::Git { url, subdir } => match subdir {
            Some(sub) => sub.rsplit('/').next().unwrap_or(sub).to_string(),
            None => url
                .trim_end_matches(".git")
                .rsplit('/')
                .next()
                .unwrap_or(url)
                .to_string(),
        },
        ContentSource::Path(path) => {
            if path.is_file() {
                // file-unit: name it after the stem (reasoning.subagent.md →
                // reasoning-subagent); the placement target is <name>.md regardless
                path.file_stem()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            }
        }
    };
    // a trailing .md on a git subdir names a file-unit — strip it before sanitizing
    let raw = raw.strip_suffix(".md").unwrap_or(&raw).to_lowercase();
    let name: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches('-').to_string();
    if name.is_empty() || name.len() > 64 {
        bail!("cannot derive a valid name from {src:?}");
    }
    Ok(name)
}

fn derive_service_name(src: &ServiceSource, raw: &str) -> Result<String> {
    let name = match src {
        ServiceSource::Npx { pkg } | ServiceSource::Uvx { pkg } => {
            pkg.rsplit('/').next().unwrap_or(pkg).to_string()
        }
        ServiceSource::Command { bin } => bin.clone(),
        ServiceSource::Url(_) => {
            bail!(
                "url: services need an explicit name — edit the spec directly (add a `name` field)"
            )
        }
    };
    let _ = raw;
    let name = name.trim_matches('-').to_string();
    if name.is_empty() || name.len() > 64 {
        bail!("cannot derive a valid service name from {name:?}");
    }
    Ok(name)
}

fn parse_agents(s: Option<&str>) -> Vec<String> {
    s.map(|v| {
        v.split(',')
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

/// Remove stale `*.skid-new-*` leftovers (half-written copies from interrupted
/// syncs). The tmp name embeds the owning pid, so an in-flight tmp (live pid) is
/// never touched; dead pids are swept immediately. The sweep is dot-anchored and
/// shape-checked (`<pid>-<ts>`), and optionally prefix-scoped (used when sweeping
/// `$HOME` for `~/.claude.json` staging files), so no user file is ever touched.
fn sweep_stale_tmp(
    dir: &Path,
    prefix: Option<&str>,
    mode: SyncMode,
    report: &mut SyncReport,
) -> Result<()> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(p) = prefix
            && !name.starts_with(p)
        {
            continue;
        }
        // dot-anchored: only OUR staging namespace is ever swept — a placement
        // named `skid-new` or a user file like `skid-newsletter.md` is untouched
        if !name.contains(".skid-new") {
            continue;
        }
        let target = entry.path();
        if tmp_stale(&name, &target) {
            let bak =
                target.with_file_name(format!("{name}.skid-bak-{}-{}", std::process::id(), ts()));
            if mode.is_plan() {
                report.actions.push(format!(
                    "would sweep stale {}.skid-new→{}.skid-bak",
                    name, name
                ));
                continue;
            }
            // NEVER delete — "nothing is destroyed without a backup" holds even for
            // a user file that happens to match the staging shape. Rename the stale
            // entry aside into the `*.skid-bak-*` namespace; per-entry errors must
            // not fail the sync (the entry may already be gone under a race).
            let _ = std::fs::rename(&target, &bak);
            report
                .actions
                .push(format!("swept stale {name} → {}.skid-bak", name));
        }
    }
    Ok(())
}

/// Is a `*.skid-new-*` entry ours-and-stale? The name must carry our exact
/// `<pid>-<ts>` shape (a user file like `notes.skid-new-2024.md` does not and is
/// never touched), and the owning pid must be dead — on Unix via `kill(pid, 0)`;
/// elsewhere liveness is unobservable, so abandoned-by-age is the fallback.
fn tmp_stale(name: &str, #[allow(unused_variables)] path: &Path) -> bool {
    let Some(pid) = tmp_pid(name) else {
        return false;
    };
    #[cfg(unix)]
    {
        !pid_alive(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        abandoned_by_age(path)
    }
}

/// Portable Unix PID liveness check using `kill(pid, 0)` (works on Linux, macOS,
/// and BSDs without depending on `/proc`).
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 sends no signal; it only checks whether `pid` exists.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    // ESRCH = no such process (dead); EPERM = process exists (other user);
    // treat any unexpected error conservatively as alive.
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// "<entry>.skid-new-<pid>-<ts>" → the embedded pid. `rfind`: entry names never
/// contain ".skid-new" (unit names are [a-z0-9-], file-units add only ".md"), so
/// the LAST ".skid-new-" is always the separator. The `<ts>` suffix must be all
/// digits — anything else is a user file, not ours.
fn tmp_pid(name: &str) -> Option<u32> {
    let start = name.rfind(".skid-new-")? + ".skid-new-".len();
    let rest = &name[start..];
    let (pid, ts) = rest.split_once('-')?;
    if pid.is_empty()
        || ts.is_empty()
        || !pid.chars().all(|c| c.is_ascii_digit())
        || !ts.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    pid.parse().ok()
}

#[cfg(not(unix))]
fn abandoned_by_age(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|a| a.as_secs() > 10)
        .unwrap_or(false)
}

/// Hash a unit payload: file by content, directory by tree (spec.md §4).
fn hash_unit(p: &Path, is_file: bool) -> Result<String> {
    if is_file {
        Ok(fetch::hash_bytes(&fs_err::read(p)?))
    } else {
        fetch::hash_tree(p)
    }
}

/// Copy a unit payload: file by content, directory by tree.
fn copy_unit(src: &Path, is_file: bool, dst: &Path) -> Result<()> {
    if is_file {
        fs_err::copy(src, dst)?;
        Ok(())
    } else {
        fetch::copy_dir(src, dst)
    }
}

/// Remove a staging path that may be a file or a directory; never fails.
fn remove_any(p: &Path) {
    let _ = std::fs::remove_dir_all(p).or_else(|_| std::fs::remove_file(p));
}

fn backup(target: &Path, report: &mut SyncReport) -> Result<()> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // pid-qualified: concurrent syncs never collide on the same backup name
    let bak = target.with_file_name(format!("{name}.skid-bak-{}-{}", std::process::id(), ts()));
    fs_err::rename(target, &bak)?;
    report.actions.push(format!(
        "backed up {} → {}",
        target.display(),
        bak.display()
    ));
    Ok(())
}

/// Snapshot used to detect concurrent external writes between reading and replacing
/// a shared config file such as `~/.claude.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileSnapshot {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mode: u32,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

fn file_snapshot(meta: &std::fs::Metadata) -> FileSnapshot {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileSnapshot {
            len: meta.len(),
            modified: meta.modified().ok(),
            dev: meta.dev(),
            ino: meta.ino(),
            mode: meta.mode(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }
    #[cfg(not(unix))]
    {
        FileSnapshot {
            len: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

/// Back up an in-place shared config file (like `~/.claude.json`) by atomically
/// writing its pre-change bytes to a sibling `*.skid-bak-*` file without ever removing
/// the live target from disk or leaving a truncated backup behind on error.
fn backup_copy(
    target: &Path,
    bytes: &[u8],
    perms: Option<&std::fs::Permissions>,
    report: &mut SyncReport,
) -> Result<()> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stamp = unique_ts();
    let pid = std::process::id();
    let tmp = target.with_file_name(format!("{name}.skid-bak-tmp-{pid}-{stamp}"));
    let bak = target.with_file_name(format!("{name}.skid-bak-{pid}-{stamp}"));
    write_with_perms(&tmp, bytes, perms)?;
    if let Err(e) = fs_err::rename(&tmp, &bak) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    report.actions.push(format!(
        "backed up {} → {}",
        target.display(),
        bak.display()
    ));
    Ok(())
}

/// Write `bytes` to a brand-new path using exclusive creation (`O_EXCL`), applying `perms`
/// (or mode `0600` for newly created files on Unix) at creation time so staging paths can
/// never clobber an existing file/symlink or leak expanded credentials under a permissive umask.
fn write_with_perms(path: &Path, bytes: &[u8], perms: Option<&std::fs::Permissions>) -> Result<()> {
    use std::io::Write;
    let mut opts = fs_err::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use fs_err::os::unix::fs::OpenOptionsExt;
        use std::os::unix::fs::PermissionsExt;
        let mode = perms.map(|p| p.mode()).unwrap_or(0o600);
        opts.mode(mode);
    }
    let mut file = opts.open(path)?;
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(e.into());
    }
    #[cfg(not(unix))]
    if let Some(p) = perms {
        let _ = std::fs::set_permissions(path, p.clone());
    }
    Ok(())
}

fn ts() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis()
}

/// Strictly monotonic millisecond stamp (pure digits) so rapid same-ms `O_EXCL` staging
/// files never collide within one process and keep the canonical `<pid>-<digits>` shape.
fn unique_ts() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = ts() as u64;
    let mut prev = LAST.load(Ordering::Relaxed);
    loop {
        let next = if now > prev {
            now
        } else {
            prev.saturating_add(1)
        };
        match LAST.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(cur) => prev = cur,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmp_pid_requires_exact_shape() {
        // ours: <entry>.skid-new-<pid>-<ts>
        assert_eq!(tmp_pid("rho.skid-new-99999999-123"), Some(99999999));
        assert_eq!(tmp_pid(".skid.skid-new-999-123"), Some(999)); // marker tmp
        // not ours — user files merely containing skid-new must never be touched
        assert_eq!(tmp_pid("notes.skid-new-2024.md"), None); // no <pid>-<ts> shape
        assert_eq!(tmp_pid("x.skid-new-123"), None); // missing ts
        assert_eq!(tmp_pid("x.skid-new-123-abc"), None); // ts not digits
        assert_eq!(tmp_pid("x.skid-new--123"), None); // empty pid
    }

    #[cfg(unix)]
    #[test]
    fn pid_alive_probes_unix_processes_safely() {
        assert!(pid_alive(std::process::id()), "current process is alive");
        assert!(pid_alive(1), "pid 1 is alive");
        assert!(!pid_alive(99_999_999), "bogus high pid is dead");
        assert!(!pid_alive(0), "pid 0 is rejected (never signals pgrp)");
        assert!(!pid_alive(u32::MAX), "overflow pid is rejected");
    }

    #[test]
    fn parse_agents_list() {
        assert_eq!(
            parse_agents(Some("claude-code, opencode")),
            vec!["claude-code", "opencode"]
        );
        assert_eq!(parse_agents(None), Vec::<String>::new());
    }

    #[test]
    fn derive_names() {
        assert_eq!(
            derive_content_name(&ContentSource::parse("github:acme/frontend-design").unwrap())
                .unwrap(),
            "frontend-design"
        );
        assert_eq!(
            derive_content_name(&ContentSource::parse("git:https://x/y.git").unwrap()).unwrap(),
            "y"
        );
        assert_eq!(
            derive_service_name(
                &ServiceSource::parse("npx:@upstash/context7-mcp").unwrap(),
                "npx:@upstash/context7-mcp"
            )
            .unwrap(),
            "context7-mcp"
        );
    }
}
