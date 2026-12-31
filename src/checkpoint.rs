//! Spec checkpoints: the nix/guix "generations" model, scoped to the one file
//! that is actually the input (`skid.toml`). Every successful mutation that
//! changes the spec appends a snapshot; `skid undo` restores the previous one.
//!
//! This is NOT the heavy store/generation machinery we deliberately cut: it
//! snapshots the spec document itself (the mutable input), not the derived agent
//! dirs. `sync` stays a pure function; this is simply undo history for the input,
//! self-contained under `SKID_HOME/checkpoints/` (no host-git coupling, no daemon).

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::engine::SyncMode;
use crate::spec::Spec;

/// How many generations to retain. Beyond this the oldest are pruned (never the
/// head, never the future-truncation). Sized generously but bounded.
const KEEP: usize = 32;

fn dir_for(home: &Path) -> PathBuf {
    home.join("checkpoints")
}

fn read_head(dir: &Path) -> Result<Option<u64>> {
    let p = dir.join("head");
    if !p.exists() {
        return Ok(None);
    }
    let txt = fs_err::read_to_string(&p)?;
    Ok(Some(txt.trim().parse().context("corrupt checkpoint head")?))
}

/// Current head generation (0 if none recorded yet).
pub fn head(home: &Path) -> Result<Option<u64>> {
    read_head(&dir_for(home))
}

fn write_head(dir: &Path, seq: u64) -> Result<()> {
    // atomic: a crash mid-write must not truncate the head (seq bookkeeping is
    // the checkpoint history's spine)
    crate::spec::write_atomic(&dir.join("head"), &format!("{seq}\n"))
}

fn write_gen(dir: &Path, seq: u64, spec: &Spec) -> Result<()> {
    let path = dir.join(format!("{seq:04}.toml"));
    crate::spec::write_atomic(&path, &toml::to_string_pretty(spec)?)
}

fn list_gen_files(dir: &Path) -> Result<Vec<(u64, PathBuf)>> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(out);
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let file = p
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !file.ends_with(".toml") {
            continue;
        }
        let stem = file.trim_end_matches(".toml");
        if let Ok(seq) = stem.parse::<u64>() {
            out.push((seq, p));
        }
    }
    Ok(out)
}

/// Remove any generation numbered above `head` for a linear history: `undo` steps
/// the head back, and a subsequent mutation continues from there rather than
/// forking.
fn truncate_future(dir: &Path, head: u64) -> Result<()> {
    for (seq, p) in list_gen_files(dir)? {
        if seq > head {
            let _ = fs::remove_file(p);
        }
    }
    Ok(())
}

/// Keep the newest `KEEP` generations; drop older files (never the head's own
/// file, which is always the newest and thus safe here).
fn prune_old(dir: &Path, head: u64) -> Result<()> {
    let mut gens = list_gen_files(dir)?;
    gens.sort_by_key(|(s, _)| *s);
    let keep_from = head.saturating_sub(KEEP as u64);
    for (seq, p) in gens {
        if seq < keep_from {
            let _ = fs::remove_file(p);
        }
    }
    Ok(())
}

/// Append a generation for the post-mutation spec. On a virgin store, seeds
/// generation 1 with the pre-mutation spec so the very first change is undoable
/// (nix's implicit generation-0). Returns the new head seq.
pub fn record(home: &Path, before: &Spec, after: &Spec) -> Result<u64> {
    let dir = dir_for(home);
    fs_err::create_dir_all(&dir)?;
    let mut head = read_head(&dir)?.unwrap_or(0);
    if head == 0 {
        // seed the baseline so the first change can be undone
        write_gen(&dir, 1, before)?;
        write_head(&dir, 1)?;
        head = 1;
    }
    truncate_future(&dir, head)?;
    let new = head + 1;
    write_gen(&dir, new, after)?;
    write_head(&dir, new)?;
    prune_old(&dir, new)?;
    Ok(new)
}

/// The generation immediately before the current head (largest seq < head).
pub fn previous(home: &Path) -> Result<Option<(u64, Spec)>> {
    let dir = dir_for(home);
    let Some(head) = read_head(&dir)? else {
        return Ok(None);
    };
    let mut gens = list_gen_files(&dir)?;
    gens.retain(|(s, _)| *s < head);
    if gens.is_empty() {
        return Ok(None);
    }
    gens.sort_by_key(|(s, _)| *s);
    let (prev_seq, p) = gens.last().unwrap().clone();
    let txt = fs_err::read_to_string(&p)?;
    let spec: Spec = toml::from_str(&txt).context("parsing previous checkpoint")?;
    crate::spec::validate(&spec)?;
    Ok(Some((prev_seq, spec)))
}

/// `skid undo`: restore the previous generation into the spec file and move the
/// head back. Returns (previous seq, restored spec); None if nothing to undo.
pub fn undo(home: &Path, spec_path: &Path, mode: SyncMode) -> Result<Option<(u64, Spec)>> {
    // the same read-modify-write exclusion as add/rm/update: undo restores the
    // spec and steps the head, so it must not race another mutation
    let _lock = crate::engine::SpecLock::acquire(spec_path)?;
    let Some((prev_seq, prev)) = previous(home)? else {
        if mode.is_plan() {
            eprintln!("plan: nothing to undo");
        }
        return Ok(None);
    };
    if mode.is_plan() {
        eprintln!("plan: would restore generation {prev_seq}");
        return Ok(Some((prev_seq, prev)));
    }
    crate::spec::save(&prev, spec_path)?;
    write_head(&dir_for(home), prev_seq)?;
    Ok(Some((prev_seq, prev)))
}

/// `skid generations`: list checkpoints newest-first as (seq, mtime seconds).
pub fn list(home: &Path) -> Result<Vec<(u64, u64)>> {
    let dir = dir_for(home);
    let head = read_head(&dir)?.unwrap_or(0);
    let mut gens = list_gen_files(&dir)?;
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (seq, p) in gens.drain(..) {
        // only the live lineage (<= head) is reported; a stale future left by an
        // undo is retained on disk for the linear rewrite but is not current
        if seq > head {
            continue;
        }
        let mtime = fs::metadata(&p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        out.push((seq, mtime));
    }
    out.sort_by_key(|&(seq, _)| std::cmp::Reverse(seq));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{Content, Env};

    fn simple(name: &str) -> Spec {
        Spec {
            env: Env {
                agents: vec!["claude-code".into()],
            },
            content: vec![Content {
                name: name.into(),
                kind: "skill".into(),
                source: format!("path:/tmp/{name}"),
                revision: None,
                hash: Some(format!("hash-of-{name}")),
                agents: vec![],
                metadata: Default::default(),
            }],
            services: vec![],
        }
    }

    fn empty() -> Spec {
        Spec {
            env: Env {
                agents: vec!["claude-code".into()],
            },
            content: vec![],
            services: vec![],
        }
    }

    #[test]
    fn record_then_undo_restores_prior_spec() {
        let home = tempfile::tempdir().unwrap();
        // seed baseline with empty, then op1 → a, then op2 → b
        record(home.path(), &empty(), &simple("a")).unwrap();
        record(home.path(), &simple("a"), &simple("b")).unwrap();

        // previous generation is op1's state (a)
        let (seq, spec) = previous(home.path()).unwrap().unwrap();
        assert_eq!(seq, 2);
        assert_eq!(spec.content[0].name, "a");

        // list is newest-first: 3 (b) then 2 (a) then 1 (baseline)
        let list = list(home.path()).unwrap();
        assert_eq!(list[0].0, 3);
        assert_eq!(list[1].0, 2);
        assert_eq!(list[2].0, 1);
    }

    #[test]
    fn list_hides_stale_future_after_undo() {
        let home = tempfile::tempdir().unwrap();
        let spec_path = home.path().join("skid.toml");
        record(home.path(), &empty(), &simple("a")).unwrap(); // head 2
        record(home.path(), &simple("a"), &simple("b")).unwrap(); // head 3
        undo(home.path(), &spec_path, SyncMode::Execute).unwrap(); // head back to 2

        // the stale future (3) stays on disk but must not be reported as current
        let list = list(home.path()).unwrap();
        let seqs: Vec<u64> = list.iter().map(|(s, _)| *s).collect();
        assert_eq!(
            seqs,
            vec![2, 1],
            "only the live lineage is listed: {seqs:?}"
        );
        assert_eq!(head(home.path()).unwrap(), Some(2));
    }

    #[test]
    fn first_change_is_undoable_via_seed() {
        let home = tempfile::tempdir().unwrap();
        record(home.path(), &empty(), &simple("a")).unwrap();
        let (_, spec) = previous(home.path()).unwrap().unwrap();
        assert_eq!(
            spec.content.len(),
            0,
            "baseline (empty) is the first undo target"
        );
    }

    #[test]
    fn future_is_truncated_on_new_mutation_after_undo() {
        let home = tempfile::tempdir().unwrap();
        let spec_path = home.path().join("skid.toml");
        record(home.path(), &empty(), &simple("a")).unwrap(); // head 2 (1=baseline)
        record(home.path(), &simple("a"), &simple("b")).unwrap(); // head 3

        // a real undo steps the head back to 2 (the "a" state) and restores the spec
        let (prev_seq, restored) = undo(home.path(), &spec_path, SyncMode::Execute)
            .unwrap()
            .unwrap();
        assert_eq!(prev_seq, 2);
        assert_eq!(restored.content[0].name, "a");
        assert_eq!(
            crate::spec::load(&spec_path).unwrap().content[0].name,
            "a",
            "undo rewrites the spec file"
        );

        // a new mutation after undo must truncate the stale future (3) and continue
        // linearly from the stepped-back head, reusing seq 3
        let head = record(home.path(), &restored, &simple("c")).unwrap();
        assert_eq!(head, 3, "reuses seq 3 after truncating stale future");
        let files = list_gen_files(&dir_for(home.path())).unwrap();
        let seqs: Vec<u64> = files.iter().map(|(s, _)| *s).collect();
        assert!(
            seqs.contains(&3) && !seqs.contains(&4),
            "linear, no +1 beyond: {seqs:?}"
        );
    }
}
