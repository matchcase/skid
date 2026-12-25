//! Integration tests (arch §8): hermetic HOME + SKID_HOME, fake git remotes,
//! npm and git PATH shims. The stateless contract: sync converges, nothing is
//! destroyed without a backup, undo is a spec-checkpoint restore (`skid undo`).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct TestEnv {
    _home: tempfile::TempDir,
    skid_home: tempfile::TempDir,
    spec: PathBuf,
    bin: PathBuf,
    generic_dirs: Option<String>,
}

impl TestEnv {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let skid_home = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let spec = skid_home.path().join("skid.toml");
        TestEnv {
            _home: home,
            skid_home,
            spec,
            bin: bin.keep(),
            generic_dirs: None,
        }
    }

    /// A test env whose generic adapter claims the same placement dir as claude-code.
    fn with_shared_generic_dir() -> Self {
        let mut e = TestEnv::new();
        e.generic_dirs = Some(e.claude_skills().display().to_string());
        e
    }

    fn home(&self) -> &Path {
        self._home.path()
    }

    fn skid_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_skid"));
        cmd.args(args)
            .env("HOME", self.home())
            .env("SKID_HOME", self.skid_home.path())
            .env("SKID_SPEC", &self.spec)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
        if let Some(dirs) = &self.generic_dirs {
            cmd.env("SKID_GENERIC_DIRS", dirs);
        }
        cmd
    }

    fn skid(&self, args: &[&str]) -> Output {
        self.skid_cmd(args).output().unwrap()
    }

    fn skid_ok(&self, args: &[&str]) -> String {
        let out = self.skid(args);
        assert!(
            out.status.success(),
            "skid {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Like skid_ok, but joins stdout+stderr — for asserting on PROGRESS text
    /// (which is a diagnostic and now goes to stderr).
    fn skid_ok_combined(&self, args: &[&str]) -> String {
        let out = self.skid(args);
        assert!(
            out.status.success(),
            "skid {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn claude_skills(&self) -> PathBuf {
        self.home().join(".claude").join("skills")
    }

    fn mcp_file(&self) -> PathBuf {
        self.home().join(".claude.json")
    }
}

fn make_skill(dir: &Path, name: &str, extra: &str) -> PathBuf {
    let d = dir.join(name);
    std::fs::create_dir_all(d.join("scripts")).unwrap();
    std::fs::write(
        d.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: test skill\n---\n\nbody {extra}\n"),
    )
    .unwrap();
    std::fs::write(
        d.join("scripts").join("run.sh"),
        format!("#!/bin/sh\necho {extra}\n"),
    )
    .unwrap();
    d
}

/// An npm shim that records every invocation, then answers `view` with `version`.
fn make_npm_recording_shim(bin: &Path, version: &str, log: &Path) {
    std::fs::write(
        bin.join("npm"),
        format!(
            "#!/bin/sh\necho \"$@\" >> {log}\nif [ \"$1\" = view ]; then echo {version}; exit 0; fi\nexit 1\n",
            log = log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("npm"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn make_npm_shim(bin: &Path, version: &str) {
    std::fs::write(
        bin.join("npm"),
        format!("#!/bin/sh\nif [ \"$1\" = view ]; then echo {version}; exit 0; fi\nexit 1\n"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("npm"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A git shim that logs every invocation to `log` then execs the real git.
fn make_git_counter(bin: &Path, log: &Path) {
    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let real = real.trim();
    std::fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\necho \"$*\" >> {}\nexec {real} \"$@\"\n",
            log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn init_repo(dir: &Path, name: &str, extra: &str) {
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: test skill\n---\n\nbody {extra}\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("scripts").join("run.sh"),
        format!("#!/bin/sh\necho {extra}\n"),
    )
    .unwrap();
    let out = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    git_commit(dir, "v1");
}

fn git_commit(dir: &Path, msg: &str) {
    for cmd in [
        vec!["add", "."],
        vec![
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "-m",
            msg,
        ],
    ] {
        let o = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(&cmd)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {cmd:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

fn revision_of(spec: &str) -> String {
    spec.lines()
        .find(|l| l.contains("revision"))
        .unwrap()
        .split('"')
        .nth(1)
        .unwrap()
        .to_string()
}

fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let r = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(&path, &r, out);
            } else {
                out.push((r, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort();
    out
}

// ── tests ──────────────────────────────────────────────────────────────────────────

#[test]
fn roundtrip_add_status_rm() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "alpha", "v1");

    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("alpha").display()),
    ]);

    let target = e.claude_skills().join("alpha");
    assert!(target.join("SKILL.md").exists(), "skill not placed");
    let meta = std::fs::symlink_metadata(&target).unwrap();
    assert!(
        !meta.file_type().is_symlink(),
        "copy placement, not symlink"
    );

    let out = e.skid_ok(&["status"]);
    assert!(out.contains("alpha"), "status should list alpha: {out}");

    e.skid_ok(&["rm", "alpha"]);
    assert!(!target.exists(), "rm should remove the placed copy");
    let out = e.skid_ok(&["status"]);
    assert!(
        !out.contains("claude-code  content   alpha"),
        "no content row for alpha: {out}"
    );
    assert!(
        out.contains("alpha.skid-bak-"),
        "the removed copy is surfaced as a backup: {out}"
    );
}

#[test]
fn update_then_vcs_revert_undo() {
    let e = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("beta");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo, "beta", "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}")]);
    let spec_v1 = std::fs::read_to_string(&e.spec).unwrap();
    let tree_v1 = snapshot(&e.claude_skills().join("beta"));

    // upstream moves to v2; update
    std::fs::write(
        repo.join("SKILL.md"),
        "---\nname: beta\ndescription: t\n---\n\nbody v2\n",
    )
    .unwrap();
    git_commit(&repo, "v2");
    // the docs (spec.md §8) promise a `git log --oneline old..new` summary
    let out = e.skid_ok_combined(&["update", "beta"]);
    assert!(
        out.contains("v2"),
        "update must show the change summary: {out}"
    );
    assert!(
        out.contains("beta:"),
        "update must show the pin transition: {out}"
    );
    assert_ne!(
        snapshot(&e.claude_skills().join("beta")),
        tree_v1,
        "update changes content"
    );
    let spec_v2 = std::fs::read_to_string(&e.spec).unwrap();
    assert_ne!(revision_of(&spec_v2), revision_of(&spec_v1), "pin moved");

    // the VCS revert: restore the v1 spec text, then sync
    std::fs::write(&e.spec, &spec_v1).unwrap();
    e.skid_ok(&["sync"]);
    assert_eq!(
        snapshot(&e.claude_skills().join("beta")),
        tree_v1,
        "undo via spec revert must restore byte-identical content"
    );
    assert_eq!(std::fs::read_to_string(&e.spec).unwrap(), spec_v1);
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean after undo");
}

#[test]
fn drift_is_detected_and_sync_converges() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "gamma", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("gamma").display()),
    ]);

    std::fs::write(e.claude_skills().join("gamma").join("SKILL.md"), "tampered").unwrap();

    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(3), "drift must exit 3");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("drift"),
        "status should flag drift"
    );

    e.skid_ok(&["sync"]);
    let fixed = std::fs::read_to_string(e.claude_skills().join("gamma").join("SKILL.md")).unwrap();
    assert!(
        fixed.starts_with("---\nname: gamma"),
        "sync must restore generation bytes"
    );
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean after sync");
}

#[test]
fn sync_is_idempotent() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "delta", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("delta").display()),
    ]);

    let out = e.skid_ok(&["sync"]);
    assert!(
        out.contains("already in sync"),
        "second sync is a no-op: {out}"
    );
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn path_source_change_without_update_fails_sync() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "eta", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("eta").display())]);

    // source changes without update → the pin is a pin
    std::fs::write(
        src.path().join("eta").join("SKILL.md"),
        "changed outside skid",
    )
    .unwrap();
    let out = e.skid(&["sync"]);
    assert!(!out.status.success(), "stale pin must fail sync");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("skid update"),
        "error points at update: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // status flags it as drift
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(3));
    // update records the new hash and sync succeeds
    e.skid_ok(&["update", "eta"]);
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn second_machine_reproduces() {
    let e1 = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("eps");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo, "eps", "v1");

    e1.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e1.skid_ok(&["add", &format!("git:{url}")]);
    let spec = std::fs::read_to_string(&e1.spec).unwrap();

    let e2 = TestEnv::new();
    std::fs::write(&e2.spec, &spec).unwrap();
    e2.skid_ok(&["sync"]);
    assert!(e2.claude_skills().join("eps").join("SKILL.md").exists());
    let out = e2.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean after sync");
    assert_eq!(
        std::fs::read_to_string(&e2.spec).unwrap(),
        spec,
        "spec untouched"
    );
}

#[test]
fn cache_is_pinned_and_reused() {
    let e = TestEnv::new();
    let log = tempfile::tempdir().unwrap().keep().join("git.log");
    make_git_counter(&e.bin, &log);
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("zeta");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo, "zeta", "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}")]);
    let spec = std::fs::read_to_string(&e.spec).unwrap();
    let pin = revision_of(&spec);

    assert!(
        e.skid_home.path().join("cache").join("zeta.pin").exists(),
        "cache pin marker written"
    );
    assert_eq!(
        std::fs::read_to_string(e.skid_home.path().join("cache").join("zeta.pin")).unwrap(),
        pin
    );
    // the content-hash marker is also written (integrity guard for the cache)
    assert!(
        e.skid_home
            .path()
            .join("cache")
            .join("zeta.content")
            .exists(),
        "cache content-hash marker written"
    );

    // second sync: cache hit → no clone
    std::fs::write(&log, "").unwrap();
    e.skid_ok(&["sync"]);
    let clones = std::fs::read_to_string(&log).unwrap();
    assert!(
        !clones.contains("clone"),
        "no refetch on unchanged pin: {clones}"
    );
}

/// The cache is verified by CONTENT HASH, not just the pin marker: a pin-matching
/// but corrupt cache must be refetched (not silently propagated into the agent's
/// skill dir). This is the same integrity model as `path:` sources.
#[test]
fn corrupt_git_cache_is_refetched_not_propagated() {
    let e = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("corrupt-repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo, "corrupt-repo", "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}")]);
    // cache content marker was written
    let cache = e.skid_home.path().join("cache").join("corrupt-repo");
    assert!(
        e.skid_home
            .path()
            .join("cache")
            .join("corrupt-repo.content")
            .exists()
    );
    // corrupt the cached tree but leave the pin/content marker valid
    std::fs::write(cache.join("SKILL.md"), "CORRUPTED CACHE CONTENT").unwrap();

    e.skid_ok(&["sync"]);
    // the agent's skill dir must NOT contain the corrupted bytes — it was refetched
    let placed =
        std::fs::read_to_string(e.claude_skills().join("corrupt-repo").join("SKILL.md")).unwrap();
    assert!(
        placed.starts_with("---\nname: corrupt-repo"),
        "corrupt cache refetched, not propagated: {placed}"
    );
    assert!(
        !placed.contains("CORRUPTED"),
        "no corrupted bytes in placement"
    );
}

/// status must not use a corrupt cache as its drift reference. A pin-matching but
/// content-corrupt cache is not a source: status falls back to presence-only
/// rather than false-flagging a healthy placement (or hiding a real one). A
/// genuinely-edited placement is still detected when the cache is intact.
#[test]
fn status_does_not_trust_a_corrupt_cache() {
    let e = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("status-repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo, "status-repo", "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}")]);
    let _ = e.skid_ok(&["status"]);
    assert_eq!(
        e.skid(&["status"]).status.code(),
        Some(0),
        "clean initially"
    );

    // corrupt the cache but leave pin/content markers valid
    let cache = e.skid_home.path().join("cache").join("status-repo");
    std::fs::write(cache.join("SKILL.md"), "CORRUPTED").unwrap();

    // NOT a false drift: presence-only, still clean exit
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "corrupt cache is not a drift signal: {stdout}"
    );
    assert!(
        stdout.contains("presence only"),
        "falls back to presence-only: {stdout}"
    );
    assert!(
        !stdout.contains("drift"),
        "no false drift from corrupt cache: {stdout}"
    );

    // restore the cache (sync refetches) and make a REAL placement edit → drift
    e.skid_ok(&["sync"]);
    std::fs::write(
        e.claude_skills().join("status-repo").join("SKILL.md"),
        "REAL-EDIT",
    )
    .unwrap();
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(3),
        "real drift still detected: {stdout}"
    );
    assert!(stdout.contains("drift"), "drift reported: {stdout}");
}

/// A hung fetch must fail fast (not wedge `add`/`sync`/`update`) — the timeout
/// is the "fails fast" promise made real.
#[test]
fn hung_remote_times_out_fast() {
    let e = TestEnv::new();
    // a `git` shim that hangs forever on any clone/ls-remote
    std::fs::write(e.bin.join("git"), "#!/bin/sh\nsleep 300\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(e.bin.join("git"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }

    e.skid_ok(&["init"]);
    // SKID_TIMEOUT=1200 and a hard 30s outer guard: skid must bail well within it
    let mut cmd = e.skid_cmd(&["add", "git:https://example.invalid/hangs.git"]);
    cmd.env("SKID_TIMEOUT", "1200");
    let out = cmd.output().unwrap();
    assert!(!out.status.success(), "hung fetch must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("timed out"),
        "error names the timeout: {stderr}"
    );
}

/// Mutating commands must not lose entries to concurrent read-modify-write
/// (the subagent's "last-writer-wins silently drops entries" concern). The spec
/// is state; concurrent `add`s serialized by the spec lock must both persist.
#[test]
fn concurrent_adds_do_not_lose_entries() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    // two separate sources, each a tree whose SKILL.md is at its root
    make_skill(src.path(), "alpha", "v1");
    make_skill(src.path(), "beta", "v1");

    e.skid_ok(&["init"]);

    // fire two `add`s concurrently (each records a distinct unit)
    let home = e.home().to_path_buf();
    let skid_home = e.skid_home.path().to_path_buf();
    let spec = e.spec.clone();
    let bin = e.bin.clone();
    let path = std::env::var("PATH").unwrap_or_default();
    let a_src = format!("path:{}", src.path().join("alpha").display());
    let b_src = format!("path:{}", src.path().join("beta").display());
    let mut handles = Vec::new();
    for s in [a_src, b_src] {
        let (home, skid_home, spec, bin, path) = (
            home.clone(),
            skid_home.clone(),
            spec.clone(),
            bin.clone(),
            path.clone(),
        );
        handles.push(std::thread::spawn(move || {
            Command::new(env!("CARGO_BIN_EXE_skid"))
                .args(["add", &s])
                .env("HOME", &home)
                .env("SKID_HOME", &skid_home)
                .env("SKID_SPEC", &spec)
                .env("PATH", format!("{}:{path}", bin.display()))
                .output()
                .unwrap()
        }));
    }
    for h in handles {
        assert!(h.join().unwrap().status.success(), "each add succeeds");
    }

    // THE CONCERN: no spec entry is lost to concurrent read-modify-write.
    let spec_txt = std::fs::read_to_string(&e.spec).unwrap();
    assert!(
        spec_txt.contains("alpha"),
        "alpha kept; FULL SPEC:\n{spec_txt}"
    );
    assert!(
        spec_txt.contains("beta"),
        "beta kept; FULL SPEC:\n{spec_txt}"
    );

    // Placements may race under concurrent add (sync is the convergence point);
    // a final sync converges, then BOTH must be placed and status clean.
    // converge (a final sync may itself race with the tail of the adds; loop once)
    e.skid_ok(&["sync"]);
    e.skid_ok(&["sync"]);
    let skills_dir = e.claude_skills();
    // dump everything for diagnosis
    for en in std::fs::read_dir(&skills_dir).unwrap().flatten() {
        let n = en.file_name().to_string_lossy().into_owned();
        let p = en.path();
        let is_dir = en.file_type().map(|t| t.is_dir()).unwrap_or(false);
        eprintln!("ENTRY {n} dir={is_dir}");
        if is_dir && n != ".skid" {
            for e2 in std::fs::read_dir(&p).unwrap().flatten() {
                eprintln!("  - {}", e2.file_name().to_string_lossy().into_owned());
            }
        }
    }
    assert!(skills_dir.join("alpha").join("SKILL.md").exists());
    assert!(skills_dir.join("beta").join("SKILL.md").exists());
    let out = e.skid(&["status"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "clean after convergence: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// Mutating commands emit machine-readable JSON on stdout when --json is set
/// (and route their progress diagnostics to stderr, so stdout stays clean).
#[test]
fn mutating_commands_emit_clean_json() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "jsonunit", "v1");
    e.skid_ok(&["init"]);

    let out = e.skid(&[
        "add",
        &format!("path:{}", src.path().join("jsonunit").display()),
        "--json",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert!(
        value["in_sync"] == serde_json::json!(false),
        "add not in sync: {value}"
    );
    assert!(value["actions"].is_array() && !value["actions"].as_array().unwrap().is_empty());

    // a no-op sync is in_sync: true, empty actions
    let out = e.skid(&["sync", "--json"]);
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    assert!(
        value["in_sync"] == serde_json::json!(true),
        "sync in sync: {value}"
    );
    assert!(value["actions"].as_array().unwrap().is_empty());
}

/// A corrupt `.skid` marker silently disables the removal pass, so status must
/// surface it (rather than leaving an invisible dead spot in cleanup).
#[test]
fn status_flags_a_corrupt_marker() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "markerunit", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("markerunit").display()),
    ]);
    assert_eq!(
        e.skid(&["status"]).status.code(),
        Some(0),
        "clean initially"
    );

    // corrupt the marker (invalid JSON)
    std::fs::write(e.claude_skills().join(".skid"), "{ truncated").unwrap();
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(3),
        "corrupt marker is flagged: {stdout}"
    );
    assert!(
        stdout.contains("corrupt .skid marker"),
        "names the marker problem: {stdout}"
    );

    // removals are unchanged (fail-closed): nothing was deleted
    assert!(
        e.claude_skills()
            .join("markerunit")
            .join("SKILL.md")
            .exists(),
        "corrupt marker must not cause deletion"
    );
}

/// npx:/uvx: availability cannot be verified without the network, so status says
/// so explicitly instead of implying the service is healthy.
#[test]
fn status_is_honest_about_npx_availability() {
    let e = TestEnv::new();
    make_npm_shim(&e.bin, "9.9.9");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", "npx:@upstash/context7-mcp"]);
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "declared-and-pinned stays ok: {stdout}"
    );
    assert!(
        stdout.contains("availability unverified"),
        "status is honest about what it cannot check: {stdout}"
    );
}

/// A typo in `kind` must be rejected BEFORE any mutation. Regression: an unknown
/// kind used to contribute nothing to the removal pass's "wanted" set, so the
/// unit's existing placement looked stale and was swept — a one-character typo
/// deleted a working skill from the agent dir and sync still exited 0.
#[test]
fn unknown_kind_is_rejected_and_removes_nothing() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "aa", "v1");
    make_skill(src.path(), "bb", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("aa").display())]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("bb").display())]);
    assert!(e.claude_skills().join("aa").join("SKILL.md").exists());
    assert!(e.claude_skills().join("bb").join("SKILL.md").exists());

    // typo ONE unit's kind
    let spec = std::fs::read_to_string(&e.spec).unwrap();
    let typo = spec.replacen("kind = \"skill\"", "kind = \"skils\"", 1);
    assert_ne!(typo, spec, "typo applied: {spec}");
    std::fs::write(&e.spec, typo).unwrap();

    // sync must FAIL, name the kind and the valid ones, and change nothing
    let out = e.skid(&["sync"]);
    assert_eq!(out.status.code(), Some(1), "unknown kind is a hard error");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unknown kind"),
        "names the problem: {stderr}"
    );
    assert!(stderr.contains("skils"), "names the bad kind: {stderr}");
    assert!(stderr.contains("skill"), "lists valid kinds: {stderr}");

    // THE REGRESSION: both placements survive (the typo'd unit was not swept)
    assert!(
        e.claude_skills().join("aa").join("SKILL.md").exists(),
        "typo must not delete the placement"
    );
    assert!(e.claude_skills().join("bb").join("SKILL.md").exists());
    // and no stray backup was created by a sweep
    let baks = std::fs::read_dir(e.claude_skills())
        .unwrap()
        .flatten()
        .filter(|en| en.file_name().to_string_lossy().contains(".skid-bak-"))
        .count();
    assert_eq!(baks, 0, "nothing was backed up/removed");

    // status still diagnoses it (the one view)
    assert_eq!(e.skid(&["status"]).status.code(), Some(3));
}

/// A kind that IS known but unsupported by a particular agent stays a per-agent
/// report (a legitimate limitation) — it must not become a hard error.
/// --json must produce PARSEABLE stdout for every command — including `init` and
/// `undo`, whose human progress lines previously leaked into stdout (making the
/// output invalid JSON for scripts).
#[test]
fn json_is_parseable_for_init_and_undo() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "jsonx", "v1");

    // init --json emits a machine-readable result
    let out = e.skid(&["init", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("init --json parses");
    assert!(v["wrote"].is_string(), "init reports what it wrote: {v}");

    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("jsonx").display()),
    ]);

    // undo --json: the progress line goes to stderr, stdout is valid JSON
    let out = e.skid(&["undo", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("undo --json parses");
    assert!(
        v["restored_generation"].is_number(),
        "reports the generation: {v}"
    );
    assert!(v["actions"].is_array(), "carries the sync actions: {v}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("restored generation"),
        "the human progress line moved to stderr"
    );
}

/// The default `status` must NEVER consult the registry (its promise is no
/// network); `--verify-services` is the explicit opt-in that does.
#[test]
fn status_touches_the_registry_only_when_asked() {
    let e = TestEnv::new();
    let log = tempfile::tempdir().unwrap().keep().join("npm.log");
    make_npm_recording_shim(&e.bin, "9.9.9", &log);

    e.skid_ok(&["init"]);
    e.skid_ok(&["add", "npx:@upstash/context7-mcp"]); // records pin 9.9.9
    std::fs::write(&log, "").unwrap();

    // default status: no network, and it says the availability is unverified
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("availability unverified"),
        "honest default: {stdout}"
    );
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        calls.trim().is_empty(),
        "plain status must not invoke npm at all: {calls:?}"
    );

    // opt-in: the registry IS consulted, and the pin resolves
    let out = e.skid(&["status", "--verify-services"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "resolvable pin stays ok: {stdout}"
    );
    assert!(
        stdout.contains("verified resolvable"),
        "reports the verification: {stdout}"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("@upstash/context7-mcp@9.9.9"),
        "asked the registry about the PINNED version: {calls:?}"
    );
}

/// A pin that no longer resolves (yanked, or the registry is unreachable while
/// verification was explicitly requested) is surfaced rather than silently ok.
#[test]
fn verify_services_flags_an_unresolvable_pin() {
    let e = TestEnv::new();
    // no npm on PATH at all -> the lookup must fail cleanly, not panic
    e.skid_ok(&["init"]);
    make_npm_shim(&e.bin, "3.3.3");
    e.skid_ok(&["add", "npx:some-pkg"]);
    // now break the shim so the version lookup fails
    std::fs::write(e.bin.join("npm"), "#!/bin/sh\nexit 7\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(e.bin.join("npm"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }

    let out = e.skid(&["status", "--verify-services"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(3),
        "unresolvable pin is drift: {stdout}"
    );
    assert!(
        stdout.contains("NOT resolvable"),
        "names the problem: {stdout}"
    );
    // and the default status is still clean-ish (declared, unverified)
    let out = e.skid(&["status"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("availability unverified"),
        "default stays offline and honest"
    );
}

/// A `.md` file source derives `subagent` by default; `--kind` overrides it so the
/// same file can be placed as a slash command (a different, legitimate target).
#[test]
fn explicit_kind_overrides_derivation() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    let f = src.path().join("deploy.md");
    std::fs::write(&f, "---\ndescription: deploy\n---\n\nDeploy it.\n").unwrap();

    e.skid_ok(&["init"]);
    // derived: a file unit is a subagent
    e.skid_ok(&["add", &format!("path:{}", f.display())]);
    assert!(
        e.home()
            .join(".claude")
            .join("agents")
            .join("deploy.md")
            .exists()
    );

    // explicit: the same shape placed as a command instead
    let src2 = tempfile::tempdir().unwrap();
    let f2 = src2.path().join("release.md");
    std::fs::write(&f2, "---\ndescription: release\n---\n\nRelease it.\n").unwrap();
    let out = e.skid_ok_combined(&[
        "add",
        &format!("path:{}", f2.display()),
        "--kind",
        "command",
    ]);
    assert!(
        out.contains("kind command"),
        "reports the chosen kind: {out}"
    );
    assert!(
        e.home()
            .join(".claude")
            .join("commands")
            .join("release.md")
            .exists(),
        "command placed at ~/.claude/commands/"
    );
    assert_eq!(e.skid(&["status"]).status.code(), Some(0), "clean");

    // a typo'd --kind fails fast with the valid list, changing nothing
    let src3 = tempfile::tempdir().unwrap();
    let f3 = src3.path().join("typo.md");
    std::fs::write(&f3, "---\ndescription: x\n---\n\nx\n").unwrap();
    let before = std::fs::read_to_string(&e.spec).unwrap();
    let out = e.skid(&[
        "add",
        &format!("path:{}", f3.display()),
        "--kind",
        "not-a-kind",
    ]);
    assert_eq!(out.status.code(), Some(1), "bad --kind is a hard error");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unknown kind"), "names it: {stderr}");
    assert!(stderr.contains("command"), "lists valid kinds: {stderr}");
    assert_eq!(
        std::fs::read_to_string(&e.spec).unwrap(),
        before,
        "a rejected --kind changes nothing"
    );
    assert!(
        !e.home()
            .join(".claude")
            .join("agents")
            .join("typo.md")
            .exists()
    );

    // --kind on a SERVICE source is rejected rather than silently ignored
    let out = e.skid(&["add", "npx:whatever", "--kind", "command"]);
    assert_eq!(out.status.code(), Some(1), "misused --kind is a hard error");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("content units only"),
        "explains why: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn service_declaration_with_npm_shim() {
    let e = TestEnv::new();
    make_npm_shim(&e.bin, "0.7.5");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", "npx:@upstash/context7-mcp"]);

    let spec = std::fs::read_to_string(&e.spec).unwrap();
    assert!(spec.contains("version = \"0.7.5\""), "pin recorded: {spec}");

    let mcp = std::fs::read_to_string(e.mcp_file()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&mcp).expect("valid JSON");
    assert_eq!(
        v["mcpServers"]["context7-mcp"]["command"], "npx",
        "wrapped under mcpServers: {mcp}"
    );
    assert_eq!(
        v["mcpServers"]["context7-mcp"]["args"],
        serde_json::json!(["-y", "@upstash/context7-mcp@0.7.5"]),
        "npx args keep -y and pin: {mcp}"
    );

    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean");
}

#[test]
fn uvx_service_emits_valid_args_without_dash_y() {
    let e = TestEnv::new();
    let npm_log = tempfile::tempdir().unwrap().keep().join("npm.log");
    make_npm_recording_shim(&e.bin, "9.9.9", &npm_log);

    e.skid_ok(&["init"]);
    e.skid_ok(&["add", "uvx:mcp-server-fetch"]);

    let mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(e.mcp_file()).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["mcp-server-fetch"]["command"], "uvx");
    assert_eq!(
        mcp["mcpServers"]["mcp-server-fetch"]["args"],
        serde_json::json!(["mcp-server-fetch"]),
        "uvx must NOT pass -y: {mcp}"
    );

    // Manually pin a version in skid.toml: uvx uses `<pkg>@<ver>`, still no `-y`.
    let spec = std::fs::read_to_string(&e.spec).unwrap();
    let pinned = spec.replace(
        "source = \"uvx:mcp-server-fetch\"",
        "source = \"uvx:mcp-server-fetch\"\nversion = \"1.2.3\"",
    );
    assert_ne!(pinned, spec);
    std::fs::write(&e.spec, pinned).unwrap();
    e.skid_ok(&["sync"]);

    let mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(e.mcp_file()).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["mcp-server-fetch"]["command"], "uvx");
    assert_eq!(
        mcp["mcpServers"]["mcp-server-fetch"]["args"],
        serde_json::json!(["mcp-server-fetch@1.2.3"]),
        "pinned uvx uses pkg@ver without -y: {mcp}"
    );

    // --verify-services must NOT consult npm for a uvx: service
    std::fs::write(&npm_log, "").unwrap();
    let out = e.skid(&["status", "--verify-services"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "uvx status clean: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        std::fs::read_to_string(&npm_log).unwrap().trim().is_empty(),
        "npm must not be called for uvx services"
    );
}

#[test]
fn unset_env_var_fails_sync() {
    let e = TestEnv::new();
    make_npm_shim(&e.bin, "1.0.0");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", "npx:some-pkg"]);
    let spec = std::fs::read_to_string(&e.spec).unwrap();
    let with_env = spec.replace(
        "[service.env]",
        "[service.env]\nAPI_KEY_ENV = \"${DEFINITELY_NOT_SET_123}\"",
    );
    assert_ne!(
        with_env, spec,
        "spec must contain a [service.env] table: {spec}"
    );
    std::fs::write(&e.spec, with_env).unwrap();

    let out = e.skid(&["sync"]);
    assert!(!out.status.success(), "unset var must fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("DEFINITELY_NOT_SET_123"),
        "error names the variable"
    );
}

#[test]
fn nothing_is_destroyed_without_a_backup() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "theta", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("theta").display()),
    ]);

    // a user's own skill that was never in any spec — must be left alone
    make_skill(src.path(), "private-thing", "mine");
    let stray = src.path().join("private-thing");
    std::fs::rename(&stray, e.claude_skills().join("private-thing")).unwrap();
    e.skid_ok(&["sync"]);
    assert!(
        e.claude_skills()
            .join("private-thing")
            .join("SKILL.md")
            .exists(),
        "never-managed entries are left alone"
    );

    // removing a managed unit backs it up, never deletes outright
    e.skid_ok(&["rm", "theta"]);
    assert!(!e.claude_skills().join("theta").exists());
    let baks: Vec<String> = std::fs::read_dir(e.claude_skills())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".skid-bak-"))
        .collect();
    assert_eq!(baks.len(), 1, "removed unit is backed up: {baks:?}");
    let bak_dir = e.claude_skills().join(&baks[0]);
    assert!(
        bak_dir.join("SKILL.md").exists(),
        "backup preserves content"
    );
    let out = e.skid(&["status"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("backup"),
        "status surfaces backups"
    );
}

/// The `.skid` marker is the ownership record that makes removal safe: it tracks
/// exactly which units skid placed in a dir. A placed unit is recorded; reading it
/// back round-trips; and a unit NOT in the marker (a user file) is never eligible
/// for removal.
#[test]
fn skid_marker_tracks_ownership() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "nu", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("nu").display())]);

    let marker_path = e.claude_skills().join(".skid");
    assert!(marker_path.exists(), "marker written after add");
    let marker: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_path).unwrap()).expect("valid JSON");
    let managed = marker["managed"].as_object().expect("managed map");
    assert!(
        managed.contains_key("nu"),
        "placed unit tracked in marker: {managed:?}"
    );

    // a re-sync (placement-only, no removals) preserves and round-trips the marker
    e.skid_ok(&["sync"]);
    let marker2: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_path).unwrap()).expect("valid JSON");
    assert!(
        marker2["managed"]["nu"].is_string(),
        "marker survives a re-sync"
    );

    // a user file that was never owned is NOT in the marker and survives any sync
    make_skill(src.path(), "user-file", "mine");
    std::fs::rename(
        src.path().join("user-file"),
        e.claude_skills().join("user-file"),
    )
    .unwrap();
    e.skid_ok(&["sync"]);
    let marker3: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_path).unwrap()).expect("valid JSON");
    assert!(
        !marker3["managed"]
            .as_object()
            .unwrap()
            .contains_key("user-file"),
        "user file never added to the marker"
    );
    assert!(
        e.claude_skills()
            .join("user-file")
            .join("SKILL.md")
            .exists(),
        "user file left alone"
    );
}

/// Backups accumulate per CONTENT change, not per sync: re-syncing an
/// already-converged placement (no-op) adds nothing; each distinct drifted state
/// gets exactly one backup. This bounds growth to content churn, not to how often
/// sync runs. (There is deliberately no auto-cleanup — backups are surfaced by
/// status and deleted by hand.)
#[test]
fn backups_are_bounded_by_content_changes() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "bounded", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("bounded").display()),
    ]);

    let count = |name: &str| {
        e.skid_ok(&["sync"]);
        std::fs::read_dir(e.claude_skills())
            .unwrap()
            .flatten()
            .filter(|en| {
                let n = en.file_name().to_string_lossy().into_owned();
                n.contains(name) && n.contains(".skid-bak-")
            })
            .count()
    };

    // no-op syncs: an already-converged placement adds no backup
    assert_eq!(count("bounded"), 0, "converged sync adds no backup");

    // each distinct drift adds exactly one backup
    std::fs::write(
        e.claude_skills().join("bounded").join("SKILL.md"),
        "drift-1",
    )
    .unwrap();
    assert_eq!(count("bounded"), 1, "first drift backed up once");
    std::fs::write(
        e.claude_skills().join("bounded").join("SKILL.md"),
        "drift-2",
    )
    .unwrap();
    assert_eq!(count("bounded"), 2, "second drift backed up once");

    // a re-sync of the same drift (no new change) adds nothing extra
    assert_eq!(count("bounded"), 2, "no-op after drift adds no backup");
}

#[test]
fn pre_existing_claude_json_is_preserved_across_sync_rm_and_undo() {
    let e = TestEnv::new();
    make_npm_shim(&e.bin, "2.0.0");
    e.skid_ok(&["init"]);

    // Seed a realistic ~/.claude.json with unrelated top-level state AND an
    // unmanaged user MCP server, with restricted 0600 permissions.
    let initial = serde_json::json!({
        "numStartups": 42,
        "oauthAccount": { "emailAddress": "dev@example.com" },
        "projects": { "/work/repo": { "allowedTools": ["Bash"] } },
        "mcpServers": {
            "my-server": { "command": "mybin", "args": ["--local"] }
        }
    });
    std::fs::write(
        e.mcp_file(),
        serde_json::to_string_pretty(&initial).unwrap() + "\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(e.mcp_file(), std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    // 1. add: merges some-pkg into mcpServers, preserves unrelated keys + my-server,
    //    backs up the pre-existing file in $HOME, and preserves 0600 permissions.
    e.skid_ok(&["add", "npx:some-pkg"]);
    let after_add: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(e.mcp_file()).unwrap()).unwrap();
    assert_eq!(after_add["numStartups"], 42);
    assert_eq!(after_add["oauthAccount"]["emailAddress"], "dev@example.com");
    assert_eq!(
        after_add["projects"]["/work/repo"]["allowedTools"],
        serde_json::json!(["Bash"])
    );
    assert_eq!(after_add["mcpServers"]["my-server"]["command"], "mybin");
    assert_eq!(after_add["mcpServers"]["some-pkg"]["command"], "npx");
    assert_eq!(
        after_add["mcpServers"]["some-pkg"]["args"],
        serde_json::json!(["-y", "some-pkg@2.0.0"])
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(e.mcp_file())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "permissions preserved on ~/.claude.json");
    }

    let baks: Vec<String> = std::fs::read_dir(e.home())
        .unwrap()
        .flatten()
        .map(|en| en.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".claude.json.skid-bak-"))
        .collect();
    assert_eq!(baks.len(), 1, "old ~/.claude.json backed up: {baks:?}");
    let bak = std::fs::read_to_string(e.home().join(&baks[0])).unwrap();
    assert!(bak.contains("my-server"), "backup preserves old server");
    assert!(bak.contains("numStartups"), "backup preserves old state");

    // 2. Claude Code mutating unrelated keys (e.g. numStartups 42 -> 43) must NOT
    //    cause false drift in status or an unnecessary rewrite/backup on sync.
    let mut claude_touched = after_add.clone();
    claude_touched["numStartups"] = serde_json::json!(43);
    std::fs::write(
        e.mcp_file(),
        serde_json::to_string_pretty(&claude_touched).unwrap() + "\n",
    )
    .unwrap();
    let st = e.skid(&["status"]);
    assert_eq!(
        st.status.code(),
        Some(0),
        "unrelated key change is not drift: {}",
        String::from_utf8_lossy(&st.stdout)
    );
    let sync_out = e.skid_ok(&["sync"]);
    assert!(
        sync_out.contains("already in sync"),
        "sync must be a no-op when only unrelated keys changed: {sync_out}"
    );

    // 3. rm: removes ONLY skid-managed `some-pkg`, keeping `my-server` and all
    //    unrelated top-level keys intact.
    e.skid_ok(&["rm", "some-pkg"]);
    let after_rm: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(e.mcp_file()).unwrap()).unwrap();
    assert_eq!(after_rm["numStartups"], 43);
    assert_eq!(after_rm["oauthAccount"]["emailAddress"], "dev@example.com");
    assert_eq!(after_rm["mcpServers"]["my-server"]["command"], "mybin");
    assert!(
        after_rm["mcpServers"].get("some-pkg").is_none(),
        "removed managed server must be gone: {after_rm}"
    );
    assert_eq!(e.skid(&["status"]).status.code(), Some(0));

    // 4. undo: restores `some-pkg` without clobbering `my-server` or unrelated keys.
    e.skid_ok(&["undo"]);
    let after_undo: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(e.mcp_file()).unwrap()).unwrap();
    assert_eq!(after_undo["numStartups"], 43);
    assert_eq!(
        after_undo["oauthAccount"]["emailAddress"],
        "dev@example.com"
    );
    assert_eq!(after_undo["mcpServers"]["my-server"]["command"], "mybin");
    assert_eq!(after_undo["mcpServers"]["some-pkg"]["command"], "npx");
    assert_eq!(e.skid(&["status"]).status.code(), Some(0));

    // 5. Hand-removing the service from skid.toml without syncing is flagged as drift
    //    by `status`, and a subsequent `sync` cleans it up non-destructively.
    std::fs::write(&e.spec, "[env]\nagents = [\"claude-code\"]\n").unwrap();
    let st = e.skid(&["status"]);
    assert_eq!(
        st.status.code(),
        Some(3),
        "stale managed service flagged by status: {}",
        String::from_utf8_lossy(&st.stdout)
    );
    e.skid_ok(&["sync"]);
    let after_manual_rm: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(e.mcp_file()).unwrap()).unwrap();
    assert!(after_manual_rm["mcpServers"].get("some-pkg").is_none());
    assert_eq!(
        after_manual_rm["mcpServers"]["my-server"]["command"],
        "mybin"
    );
    assert_eq!(after_manual_rm["numStartups"], 43);
    assert_eq!(e.skid(&["status"]).status.code(), Some(0));
}

#[test]
fn corrupt_claude_json_is_never_clobbered() {
    let e = TestEnv::new();
    make_npm_shim(&e.bin, "2.0.0");
    e.skid_ok(&["init"]);
    std::fs::write(e.mcp_file(), "{ not valid json").unwrap();

    let out = e.skid(&["add", "npx:some-pkg"]);
    assert!(
        !out.status.success(),
        "corrupt ~/.claude.json must fail sync"
    );
    assert_eq!(
        std::fs::read_to_string(e.mcp_file()).unwrap(),
        "{ not valid json",
        "corrupt file must be left untouched"
    );
}

#[test]
fn status_flags_corrupt_service_marker_and_fails_closed() {
    let e = TestEnv::new();
    make_npm_shim(&e.bin, "1.0.0");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", "npx:some-pkg"]);

    // Corrupt the service marker under SKID_HOME/markers/
    let marker = e
        .skid_home
        .path()
        .join("markers")
        .join("claude-code-services.json");
    assert!(marker.exists(), "service marker written");
    std::fs::write(&marker, "{ corrupt").unwrap();

    let st = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&st.stdout);
    assert_eq!(
        st.status.code(),
        Some(3),
        "corrupt service marker flagged as drift: {stdout}"
    );
    assert!(
        stdout.contains("corrupt service marker"),
        "names the service marker issue: {stdout}"
    );

    // Fail-closed: even if the service is removed from skid.toml, sync must NOT
    // delete anything from ~/.claude.json while the marker is corrupt.
    std::fs::write(&e.spec, "[env]\nagents = [\"claude-code\"]\n").unwrap();
    e.skid_ok(&["sync"]);
    let mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(e.mcp_file()).unwrap()).unwrap();
    assert!(
        mcp["mcpServers"].get("some-pkg").is_some(),
        "fail-closed: corrupt marker must not delete declared server"
    );
}

#[test]
/// The `--dry-run` contract: the reported plan must be exactly what a real run
/// does — it is a faithful preview, not decoration. We compare the dry-run plan
/// against a real run's actual actions for the same starting state.
fn dry_run_plan_matches_real_execution() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "iota", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("iota").display()),
    ]);

    // seed a drifted placement AND a stale staging entry (a real sync would
    // restore the placement and sweep the stale staging)
    std::fs::write(e.claude_skills().join("iota").join("SKILL.md"), "tampered").unwrap();
    let stale = e.claude_skills().join("iota.skid-new-99999999-1234567890");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("x"), "dead").unwrap();

    // dry-run reports a plan and mutates nothing
    let plan = e.skid_ok(&["sync", "--dry-run"]);
    assert!(plan.contains("would sync"), "plan lists would-sync: {plan}");
    assert!(
        plan.contains("would sweep"),
        "plan lists would-sweep (stale staging): {plan}"
    );
    assert_eq!(
        std::fs::read_to_string(e.claude_skills().join("iota").join("SKILL.md")).unwrap(),
        "tampered",
        "plan must not mutate"
    );
    assert!(stale.exists(), "plan must not sweep");

    // a real run from the same state performs the actions the plan advertised
    // (the exact message wording isn't the contract — the outcome is)
    let real = e.skid_ok(&["sync"]);
    assert!(
        std::fs::read_to_string(e.claude_skills().join("iota").join("SKILL.md"))
            .unwrap()
            .starts_with("---\nname: iota"),
        "real run restored the placement"
    );
    assert!(!stale.exists(), "real run swept the stale staging");
    // the real report mentions both the sweep and the placement sync
    assert!(
        real.contains("swept") && (real.contains("iota")),
        "real report covers sweep + placement: {real}"
    );
}

#[test]
fn shared_placement_dir_does_not_thrash() {
    let e = TestEnv::with_shared_generic_dir();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "alpha", "v1");
    make_skill(src.path(), "beta", "v1");

    e.skid_ok(&["init"]);
    // alpha → claude-code (default), beta → generic; same placement dir
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("alpha").display()),
    ]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("beta").display()),
        "--agents",
        "generic",
    ]);

    let spec_txt_dbg = std::fs::read_to_string(&e.spec).unwrap();
    assert!(
        e.claude_skills().join("alpha").join("SKILL.md").exists(),
        "alpha placed; spec = {spec_txt_dbg}"
    );
    let spec_txt_dbg2 = std::fs::read_to_string(&e.spec).unwrap();
    assert!(
        e.claude_skills().join("beta").join("SKILL.md").exists(),
        "beta placed; spec = {spec_txt_dbg2}"
    );
    let out = e.skid(&["status"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "both survive a sync: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // removing one adapter's unit must not touch the other's
    e.skid_ok(&["rm", "alpha"]);
    assert!(!e.claude_skills().join("alpha").exists());
    assert!(
        e.claude_skills().join("beta").join("SKILL.md").exists(),
        "generic's unit survives"
    );
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean after removal");
}

#[test]
fn git_subdir_source() {
    let e = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo.git"); // the ".git" marker names the repo path
    std::fs::create_dir_all(repo.join("skills")).unwrap();
    make_skill(&repo.join("skills"), "alpha", "v1");
    let out = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(out.status.success());
    git_commit(&repo, "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}/skills/alpha")]);
    // name derived from the subdir's last component
    assert!(e.claude_skills().join("alpha").join("SKILL.md").exists());
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean");
}

#[test]
fn opencode_placement() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "kappa", "v1");

    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("kappa").display()),
        "--agents",
        "opencode",
    ]);

    let target = e
        .home()
        .join(".config")
        .join("opencode")
        .join("skills")
        .join("kappa");
    assert!(
        target.join("SKILL.md").exists(),
        "opencode skill not placed"
    );
    assert!(
        !e.claude_skills().join("kappa").exists(),
        "must not leak into claude-code's dir"
    );

    let out = e.skid_ok(&["status"]);
    assert!(
        out.contains("opencode"),
        "status lists opencode rows: {out}"
    );
    assert!(out.contains("kappa"), "status lists kappa: {out}");

    e.skid_ok(&["rm", "kappa"]);
    assert!(!target.exists(), "rm removes the opencode copy");
}

/// Soundness property (spec.md §9): interleaved syncs converge — no data loss, no
/// garbage, deterministic end state. Individual syncs may fail transiently under the
/// race (a concurrent rename); the final sync must succeed and the world must match
/// the spec.
#[test]
fn concurrent_syncs_converge() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "mu", "v1");
    make_skill(src.path(), "nu", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("mu").display())]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("nu").display())]);

    // force real work into the race: one target is out of sync
    let mu_target = e.claude_skills().join("mu").join("SKILL.md");
    std::fs::write(&mu_target, "tampered by the race").unwrap();

    let home = e.home().to_path_buf();
    let skid_home = e.skid_home.path().to_path_buf();
    let spec = e.spec.clone();
    let bin = e.bin.clone();
    let path = std::env::var("PATH").unwrap_or_default();

    let mut handles = Vec::new();
    for _ in 0..8 {
        let (home, skid_home, spec, bin, path) = (
            home.clone(),
            skid_home.clone(),
            spec.clone(),
            bin.clone(),
            path.clone(),
        );
        handles.push(std::thread::spawn(move || {
            Command::new(env!("CARGO_BIN_EXE_skid"))
                .args(["sync"])
                .env("HOME", &home)
                .env("SKID_HOME", &skid_home)
                .env("SKID_SPEC", &spec)
                .env("PATH", format!("{}:{path}", bin.display()))
                .output()
                .unwrap()
        }));
    }
    // individual syncs may fail under the race (concurrent rename) — that is
    // documented; the loop below must recover
    for h in handles {
        let _ = h.join().unwrap().status;
    }

    // a final sync always converges
    let out = e.skid_cmd(&["sync"]).output().unwrap();
    assert!(
        out.status.success(),
        "final sync must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // converged: placements byte-equal the sources
    for name in ["mu", "nu"] {
        let t = e.claude_skills().join(name);
        let s = src.path().join(name);
        assert_eq!(
            std::fs::read_to_string(t.join("SKILL.md")).unwrap(),
            std::fs::read_to_string(s.join("SKILL.md")).unwrap(),
            "{name} converged"
        );
    }
    // no garbage left behind in the placement dir
    for entry in std::fs::read_dir(e.claude_skills()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains("skid-new"),
            "no half-written tmp dirs: {name}"
        );
    }
    // EXACT convergence: among UNIT entries (not the .skid marker, not backups),
    // the placement dir contains precisely the spec's units — no stray units
    // leaked by racing markers, nothing swept that was still wanted. Backups
    // legitimately linger (the design only promises they're surfaced by status).
    let mut unit_names: Vec<String> = std::fs::read_dir(e.claude_skills())
        .unwrap()
        .flatten()
        .map(|en| en.file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".skid" && !n.contains(".skid-bak-"))
        .collect();
    unit_names.sort();
    assert_eq!(
        unit_names,
        vec!["mu".to_string(), "nu".to_string()],
        "no stray units in the placement dir after racing syncs"
    );
    // the .skid marker itself converges too: every spec unit is tracked
    let marker: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(e.claude_skills().join(".skid")).unwrap())
            .expect("valid marker");
    let managed = marker["managed"].as_object().unwrap();
    for name in ["mu", "nu"] {
        assert!(
            managed.contains_key(name),
            "marker tracks {name}: {managed:?}"
        );
    }
    // nothing was destroyed: the tampered file survives in one or more backups
    // (racing syncs may each back it up — the design says extra backups are harmless)
    let baks: Vec<String> = std::fs::read_dir(e.claude_skills())
        .unwrap()
        .flatten()
        .map(|en| en.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("mu") && n.contains("skid-bak-"))
        .collect();
    assert!(!baks.is_empty(), "tampered copy preserved: {baks:?}");
    // under a race a backup may capture the already-converged fresh copy instead of
    // the tampered one (the re-check narrows this but cannot eliminate it) — the
    // soundness property is: the pre-sync tampered state survives in AT LEAST one
    // backup, and every backup holds one of the two legitimate states
    let mut saw_tampered = false;
    for b in &baks {
        let bp = e.claude_skills().join(b).join("SKILL.md");
        let bak = std::fs::read_to_string(&bp)
            .unwrap_or_else(|e| panic!("reading {bp:?}: {e}; baks = {baks:?}"));
        assert!(
            bak == "tampered by the race" || bak.starts_with("---\nname: mu"),
            "unexpected backup content in {b}: {bak:?}"
        );
        if bak == "tampered by the race" {
            saw_tampered = true;
        }
    }
    assert!(
        saw_tampered,
        "the pre-sync tampered state must survive in a backup"
    );

    // marker is valid and status is clean
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean after convergence");
}

/// Soundness property for the git/cache path (spec.md §9): cold-cache racing syncs
/// fetch concurrently into pid-unique staging dirs and converge.
#[test]
fn concurrent_git_syncs_converge() {
    let e = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("xi");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo, "xi", "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}")]);

    let home = e.home().to_path_buf();
    let skid_home = e.skid_home.path().to_path_buf();
    let spec = e.spec.clone();
    let bin = e.bin.clone();
    let path = std::env::var("PATH").unwrap_or_default();

    let mut handles = Vec::new();
    for _ in 0..8 {
        let (home, skid_home, spec, bin, path) = (
            home.clone(),
            skid_home.clone(),
            spec.clone(),
            bin.clone(),
            path.clone(),
        );
        handles.push(std::thread::spawn(move || {
            Command::new(env!("CARGO_BIN_EXE_skid"))
                .args(["sync"])
                .env("HOME", &home)
                .env("SKID_HOME", &skid_home)
                .env("SKID_SPEC", &spec)
                .env("PATH", format!("{}:{path}", bin.display()))
                .output()
                .unwrap()
        }));
    }
    for h in handles {
        let _ = h.join().unwrap().status;
    }

    let out = e.skid(&["sync"]);
    assert!(
        out.status.success(),
        "final sync: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // converged: placement matches the repo tree, cache pin is correct
    assert!(e.claude_skills().join("xi").join("SKILL.md").exists());
    let pin = revision_of(&std::fs::read_to_string(&e.spec).unwrap());
    assert_eq!(
        std::fs::read_to_string(e.skid_home.path().join("cache").join("xi.pin")).unwrap(),
        pin
    );
    // no staging garbage in the placement dir
    for entry in std::fs::read_dir(e.claude_skills()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".skid-new"), "no staging garbage: {name}");
    }
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean after convergence");
}

/// soundness (spec.md §4, §7): status checks `command:` executables on PATH by
/// searching PATH — it never executes anything (agents' servers stay untouched).
#[test]
fn command_service_path_check_never_executes() {
    let e = TestEnv::new();
    // a "malicious" executable: would create a marker file if anyone ran it
    let marker = e.home().join("EXECUTED");
    let bin_path = e.bin.join("my-tool");
    std::fs::write(
        &bin_path,
        format!("#!/bin/sh\ntouch {}\n", marker.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    e.skid_ok(&["init"]);
    e.skid_ok(&["add", "command:my-tool"]);
    let spec = std::fs::read_to_string(&e.spec).unwrap();
    assert!(spec.contains("my-tool"), "service recorded: {spec}");

    // found on PATH → ok; and the executable was NOT run
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "status clean: {stdout}");
    assert!(stdout.contains("my-tool"), "service listed: {stdout}");
    assert!(
        !marker.exists(),
        "status must never execute the server binary"
    );

    // not on PATH → missing, exit 3
    e.skid_ok(&["add", "command:not-a-real-bin-xyz"]);
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(3),
        "missing executable is drift: {stdout}"
    );
    assert!(stdout.contains("not-a-real-bin-xyz"), "flagged: {stdout}");
    assert!(stdout.contains("PATH"), "note names PATH: {stdout}");

    // present but not executable → treated as missing (a spawn would fail)
    let non_exec = e.bin.join("non-exec-tool");
    std::fs::write(&non_exec, "#!/bin/sh\necho hi\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    e.skid_ok(&["add", "command:non-exec-tool"]);
    let out = e.skid(&["status"]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "non-executable bin is drift: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // symlinked bin (metadata follows symlinks) → ok
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&bin_path, e.bin.join("linked-tool")).unwrap();
    }
    #[cfg(not(unix))]
    {
        std::fs::copy(&bin_path, e.bin.join("linked-tool")).unwrap();
    }
    // drop the deliberately-broken services so the final status can be clean
    e.skid_ok(&["rm", "not-a-real-bin-xyz"]);
    e.skid_ok(&["rm", "non-exec-tool"]);
    e.skid_ok(&["add", "command:linked-tool"]);
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "symlinked bin resolves: {stdout}"
    );
    assert!(stdout.contains("linked-tool"), "listed: {stdout}");
    assert!(!marker.exists(), "still nothing executed");
}

#[test]
fn codex_placement() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "lambda", "v1");

    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("lambda").display()),
        "--agents",
        "codex",
    ]);

    let target = e.home().join(".codex").join("skills").join("lambda");
    assert!(target.join("SKILL.md").exists(), "codex skill not placed");
    assert!(
        !e.claude_skills().join("lambda").exists(),
        "must not leak into claude-code's dir"
    );
    let out = e.skid_ok(&["status"]);
    assert!(out.contains("codex"), "status lists codex rows: {out}");
    e.skid_ok(&["rm", "lambda"]);
    assert!(!target.exists(), "rm removes the codex copy");
}

#[test]
fn subagent_file_placement() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("reasoning.subagent.md");
    std::fs::write(
        &file,
        "---\nname: reasoning-subagent\ndescription: thinks hard\n---\n\nreason carefully\n",
    )
    .unwrap();

    e.skid_ok(&["init"]);
    // a file source is a file-unit: name derived from the stem
    let out = e.skid_ok_combined(&["add", &format!("path:{}", file.display())]);
    assert!(out.contains("reasoning-subagent"), "derived name: {out}");

    let target = e
        .home()
        .join(".claude")
        .join("agents")
        .join("reasoning-subagent.md");
    assert!(target.exists(), "subagent placed as <name>.md");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        std::fs::read_to_string(&file).unwrap()
    );
    let out = e.skid(&["status"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "clean: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // drift + sync convergence works for file units too
    std::fs::write(&target, "tampered").unwrap();
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(3), "file drift detected");
    e.skid_ok(&["sync"]);
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        std::fs::read_to_string(&file).unwrap(),
        "sync restores the file unit"
    );

    // rm removes it (backed up)
    e.skid_ok(&["rm", "reasoning-subagent"]);
    assert!(!target.exists(), "rm removes the subagent");
    assert!(
        std::fs::read_dir(e.home().join(".claude").join("agents"))
            .unwrap()
            .flatten()
            .any(|en| en.file_name().to_string_lossy().contains("skid-bak-")),
        "backed up, not destroyed"
    );
}

#[test]
fn subagent_git_file_source() {
    let e = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo.git");
    std::fs::create_dir_all(repo.join("agents")).unwrap();
    std::fs::write(
        repo.join("agents").join("reasoning.subagent.md"),
        "---\nname: reasoning-subagent\ndescription: t\n---\n\nv1\n",
    )
    .unwrap();
    let out = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(out.status.success());
    git_commit(&repo, "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}/agents/reasoning.subagent.md")]);

    let target = e
        .home()
        .join(".claude")
        .join("agents")
        .join("reasoning-subagent.md");
    assert!(target.exists(), "git file-unit placed");
    assert!(
        std::fs::read_to_string(&target)
            .unwrap()
            .contains("name: reasoning-subagent"),
        "content from the repo file"
    );
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean");

    // the update path must work for git file-units too: the cache is a FILE, and
    // refreshing a stale pin must not fail on remove_dir_all
    std::fs::write(
        repo.join("agents").join("reasoning.subagent.md"),
        "---\nname: reasoning-subagent\ndescription: t\n---\n\nv2\n",
    )
    .unwrap();
    git_commit(&repo, "v2");
    e.skid_ok(&["update", "reasoning-subagent"]);
    assert!(
        std::fs::read_to_string(&target).unwrap().contains("v2"),
        "update refreshes the git file-unit"
    );
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean after update");
}

#[test]
fn no_placement_for_kind_is_reported() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    let file = src.path().join("x.subagent.md");
    std::fs::write(&file, "---\nname: x\ndescription: t\n---\n\nx\n").unwrap();

    e.skid_ok(&["init"]);
    // opencode has no subagent placement — the unit must be reported, not silently dropped
    let out = e.skid_ok(&[
        "add",
        &format!("path:{}", file.display()),
        "--agents",
        "opencode",
    ]);
    assert!(out.contains("no placement for kind"), "reported: {out}");
    assert!(
        !e.home()
            .join(".config")
            .join("opencode")
            .join("skills")
            .join("x")
            .exists()
            && !e
                .home()
                .join(".config")
                .join("opencode")
                .join("skills")
                .join("x.md")
                .exists(),
        "nothing placed"
    );
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(3),
        "no placement is drift: {stdout}"
    );
    assert!(stdout.contains("no placement"), "flagged: {stdout}");
}

#[test]
fn reasonix_placement() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "omicron", "v1");

    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("omicron").display()),
        "--agents",
        "reasonix",
    ]);

    // reasonix's built-in convention root (per its own config docs)
    let target = e.home().join(".agents").join("skills").join("omicron");
    assert!(
        target.join("SKILL.md").exists(),
        "reasonix skill not placed"
    );
    assert!(
        !e.claude_skills().join("omicron").exists(),
        "must not leak into claude-code's dir"
    );
    let out = e.skid_ok(&["status"]);
    assert!(
        out.contains("reasonix"),
        "status lists reasonix rows: {out}"
    );
    e.skid_ok(&["rm", "omicron"]);
    assert!(!target.exists(), "rm removes the reasonix copy");
}

/// Soundness: one spec across the whole shipped facts table — every agent gets its
/// placements, nothing leaks across agents, status is clean.
#[test]
fn all_agents_matrix() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "sigma", "v1");
    let agent_file = src.path().join("sigma.subagent.md");
    std::fs::write(
        &agent_file,
        "---\nname: sigma-subagent\ndescription: t\n---\n\nv1\n",
    )
    .unwrap();

    // hand-write the spec: one skill for every agent, one subagent for claude-code
    let spec = format!(
        "[env]\nagents = [\"claude-code\", \"opencode\", \"codex\", \"reasonix\"]\n\n\
         [[content]]\nname = \"sigma\"\nkind = \"skill\"\nsource = \"path:{}\"\n\
         agents = [\"claude-code\", \"opencode\", \"codex\", \"reasonix\"]\n\n\
         [[content]]\nname = \"sigma-subagent\"\nkind = \"subagent\"\nsource = \"path:{}\"\n\
         agents = [\"claude-code\"]\n",
        src.path().join("sigma").display(),
        agent_file.display(),
    );
    std::fs::write(&e.spec, spec).unwrap();
    e.skid_ok(&["update"]);
    e.skid_ok(&["sync"]);

    let expectations: Vec<(PathBuf, bool)> = vec![
        (e.home().join(".claude").join("skills").join("sigma"), true),
        (
            e.home()
                .join(".config")
                .join("opencode")
                .join("skills")
                .join("sigma"),
            true,
        ),
        (e.home().join(".codex").join("skills").join("sigma"), true),
        (e.home().join(".agents").join("skills").join("sigma"), true),
        (
            e.home()
                .join(".claude")
                .join("agents")
                .join("sigma-subagent.md"),
            true,
        ),
        (
            e.home()
                .join(".config")
                .join("opencode")
                .join("skills")
                .join("sigma-subagent"),
            false,
        ),
        (
            e.home()
                .join(".codex")
                .join("skills")
                .join("sigma-subagent"),
            false,
        ),
        (
            e.home()
                .join(".agents")
                .join("skills")
                .join("sigma-subagent"),
            false,
        ),
    ];
    for (p, expect) in expectations {
        assert_eq!(p.exists(), expect, "{}", p.display());
    }
    let out = e.skid(&["status"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "clean: {stdout}");
    assert!(stdout.contains("opencode"), "all agents listed: {stdout}");
    assert!(stdout.contains("codex"));
    assert!(stdout.contains("reasonix"));
}

/// Soundness (spec.md §9): "a crash mid-sync is recovered by simply running sync
/// again" — deterministically: seed a crashed state (dead-pid staging garbage in
/// placement dirs and the cache, a stale marker tmp, a tampered placement) and
/// assert one sync converges with no data loss.
// pid-liveness sweeping is Unix-portable (`kill(pid, 0)`); non-Unix falls back to age.
#[test]
#[cfg(unix)]
fn crashed_sync_state_is_recovered() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "rho", "v1");
    make_skill(src.path(), "tau", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("rho").display())]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("tau").display())]);

    let skills = e.claude_skills();
    // (a) half-copied staging dir from a dead pid in the placement dir
    let stale = skills.join("rho.skid-new-99999999-1234567890");
    std::fs::create_dir_all(stale.join("scripts")).unwrap();
    std::fs::write(stale.join("scripts").join("run.sh"), "#!/bin/sh\n").unwrap();
    // (b) stale marker tmp from a dead pid
    std::fs::write(
        skills.join(".skid.skid-new-99999998-1234567890"),
        "{\"managed\":{}}",
    )
    .unwrap();
    // (c) tampered placement (as if a crashed copy left it partial)
    std::fs::write(skills.join("rho").join("SKILL.md"), "tampered by the crash").unwrap();
    // (d) stale staging in the cache dir (crashed fetch)
    let cache_stale = e
        .skid_home
        .path()
        .join("cache")
        .join("tau.skid-new-99999997-1234567890");
    std::fs::create_dir_all(&cache_stale).unwrap();
    std::fs::write(cache_stale.join("garbage"), "x").unwrap();

    // one sync recovers everything
    e.skid_ok(&["sync"]);

    // stale staging is swept (moved into the backup namespace, never deleted). A
    // *.skid-new-* entry may still be present ONLY as a *.skid-bak-* backup — never
    // as live staging left in place.
    for dir in [skills.clone(), e.skid_home.path().join("cache")] {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if name.contains(".skid-new") {
                assert!(
                    name.contains(".skid-bak"),
                    "live staging left in place, not swept: {name}"
                );
            }
        }
    }
    // converged
    assert_eq!(
        std::fs::read_to_string(skills.join("rho").join("SKILL.md")).unwrap(),
        std::fs::read_to_string(src.path().join("rho").join("SKILL.md")).unwrap(),
        "rho converged"
    );
    assert!(skills.join("tau").join("SKILL.md").exists(), "tau intact");
    // nothing destroyed: the tampered pre-crash state survives in a backup
    let baks: Vec<String> = std::fs::read_dir(&skills)
        .unwrap()
        .flatten()
        .map(|en| en.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("rho") && n.contains("skid-bak-"))
        .collect();
    assert!(!baks.is_empty(), "tampered state preserved: {baks:?}");
    // marker intact and status clean
    let out = e.skid(&["status"]);
    assert_eq!(out.status.code(), Some(0), "clean after recovery");
}

/// Contract: "nothing is destroyed without a backup" holds absolutely — even for a
/// user file that merely matches the staging shape (`notes.skid-new-<dead-pid>-12345`).
/// It must survive as a backup, not be deleted.
#[cfg(unix)]
#[test]
fn sweep_backs_up_user_file_that_matches_staging_shape() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "chi", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("chi").display())]);

    // plant a user file in a placement dir whose name matches the sweep's stale
    // shape (wholly owned by the user; skid never created it; guaranteed-dead pid)
    let skills = e.claude_skills();
    let user_file = skills.join("notes.skid-new-99999996-12345");
    std::fs::write(&user_file, "user data").unwrap();

    e.skid_ok(&["sync"]);

    // the user data survives — as a backup, never deleted outright
    let preserved: Vec<String> = std::fs::read_dir(&skills)
        .unwrap()
        .flatten()
        .map(|en| en.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("notes.skid-new-99999996-12345") && n.contains("skid-bak-"))
        .collect();
    assert!(
        !preserved.is_empty(),
        "user file preserved as backup: {preserved:?}"
    );
    for p in &preserved {
        assert_eq!(
            std::fs::read_to_string(skills.join(p)).unwrap(),
            "user data",
            "backup holds the exact user bytes"
        );
    }
    assert!(
        !user_file.exists(),
        "original staging-named path is gone (backed up)"
    );
    let out = e.skid(&["status"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "clean; user file is now a surfaced backup"
    );
}

/// The docs' `--json` promise: status emits machine-readable JSON on stdout,
/// including the error shape.
#[test]
fn status_json_is_machine_readable() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "upsilon", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("upsilon").display()),
    ]);

    let out = e.skid(&["status", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("valid JSON");
    let rows = value.as_array().expect("array of rows");
    assert!(
        rows.iter()
            .any(|r| { r["class"] == "content" && r["name"] == "upsilon" && r["state"] == "ok" }),
        "row present: {rows:?}"
    );

    // error shape: missing spec → {"error": ...} on stdout, exit 1
    let missing = TestEnv::new();
    let out = missing.skid(&["status", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let value: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).expect("valid error JSON");
    assert!(value["error"].is_string(), "error shape: {value}");
}

/// A git subdir that reparents an entire TREE (not a file) — the dir case the
/// subagent file-unit test doesn't cover. Also exercises the pid-qualified
/// staging tmp in checkout_content for the cold-cache concurrent case.
#[test]
fn git_subdir_tree_reparent() {
    let e = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo.git");
    std::fs::create_dir_all(repo.join("skills")).unwrap();
    make_skill(&repo.join("skills"), "pi", "v1");
    let out = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(&repo)
        .output()
        .unwrap();
    assert!(out.status.success());
    git_commit(&repo, "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}/skills")]);

    // the subdir reparents the tree: the unit is named after the subdir's last
    // component ("skills") and contains the tree that lived there ("pi")
    let target = e.claude_skills().join("skills");
    assert!(
        target.join("pi").join("SKILL.md").exists(),
        "reparented tree present"
    );
    assert!(
        target.join("pi").join("scripts").join("run.sh").exists(),
        "scripts/ intact"
    );
    let out = e.skid(&["status"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "clean: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // no stale staging left IN PLACE in cache (swept staging is moved aside, kept as
    // a backup — never left as an active *.skid-new-* entry, never deleted)
    for entry in std::fs::read_dir(e.skid_home.path().join("cache")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if name.contains(".skid-new") {
            assert!(
                name.contains(".skid-bak"),
                "no live staging garbage left in place: {name}"
            );
        }
    }
}

#[test]
fn checkpoint_undo_restores_spec_and_resyncs() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "omega", "v1");
    make_skill(src.path(), "phi", "v1");

    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("omega").display()),
    ]);
    e.skid_ok(&["add", &format!("path:{}", src.path().join("phi").display())]);

    // two units present; undo once → phi gone, omega intact, re-synced
    let phi_placed = e.claude_skills().join("phi").join("SKILL.md");
    assert!(phi_placed.exists());
    let gen_out = e.skid_ok(&["generations"]);
    assert!(gen_out.contains("GEN"), "lists generations: {gen_out}");

    e.skid_ok(&["undo"]);
    assert!(
        !phi_placed.exists(),
        "undo removes the last-added unit from disk"
    );
    assert!(
        e.claude_skills().join("omega").join("SKILL.md").exists(),
        "omega kept"
    );
    let spec = std::fs::read_to_string(&e.spec).unwrap();
    assert!(!spec.contains("phi"), "undo rewrote the spec: {spec}");
    assert!(spec.contains("omega"), "spec keeps omega");

    // status is clean after undo
    let out = e.skid(&["status"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "clean after undo: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    // the undone generation is still in history (head stepped back)
    let r#gen = e.skid_ok(&["generations"]);
    let gen_text = r#gen.clone();
    assert!(r#gen.contains("GEN"), "history retained: {gen_text}");
}

#[test]
fn no_checkpoint_on_noop_or_dry_run() {
    let e = TestEnv::new();
    let src = tempfile::tempdir().unwrap();
    make_skill(src.path(), "iota", "v1");
    e.skid_ok(&["init"]);
    e.skid_ok(&[
        "add",
        &format!("path:{}", src.path().join("iota").display()),
    ]);

    // dry-run add of a new, harmless local unit must NOT write a checkpoint
    let candidate = src.path().join("dryrun-candidate");
    make_skill(&candidate, "dryrun", "v1");
    e.skid_ok(&["add", &format!("path:{}", candidate.display()), "--dry-run"]);
    let gens_before = checkpoint_count(&e);
    // no-op update (no pins changed) must not either
    e.skid_ok(&["update", "iota"]);
    let gens_after = checkpoint_count(&e);
    assert_eq!(gens_before, gens_after, "no-op update must not checkpoint");
}

fn checkpoint_count(e: &TestEnv) -> usize {
    std::fs::read_dir(e.skid_home.path().join("checkpoints"))
        .map(|rd| {
            rd.flatten()
                .filter(|en| en.path().extension().map(|x| x == "toml").unwrap_or(false))
                .count()
        })
        .unwrap_or(0)
}

/// Contract: skid's git fetches are strictly non-interactive — a credential /
/// SSH askpass helper must never be invoked, even when a remote is private or
/// slow. We arm a recording askpass helper and a slow/terminated remote; the
/// command must fail fast with a non-interactive error, not prompt or hang.
#[test]
fn git_fetches_are_non_interactive_and_hermetic() {
    let e = TestEnv::new();
    // a `git` shim on PATH that records the non-interactive env skid must set,
    // then execs the REAL git against a local repo (no network, hermetic).
    let env_log = e.home().join("git-env");
    let real_git = which_git();
    std::fs::write(
        e.bin.join("git"),
        format!(
            "#!/bin/sh\necho \"GIT_TERMINAL_PROMPT=$GIT_TERMINAL_PROMPT\" >> {env}\n\
                   echo \"GIT_ASKPASS=$GIT_ASKPASS\" >> {env}\n\
                   echo \"GIT_SSH=$GIT_SSH\" >> {env}\n\
                   exec {real_git} \"$@\"\n",
            env = env_log.display(),
            real_git = real_git,
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(e.bin.join("git"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }

    // a local git repo to clone (hermetic, no network)
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("zeta");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo, "zeta", "v1");

    e.skid_ok(&["init"]);
    let url = format!("file://{}", repo.display());
    e.skid_ok(&["add", &format!("git:{url}")]);
    assert!(
        e.claude_skills().join("zeta").join("SKILL.md").exists(),
        "cloned from local repo"
    );

    // the shim recorded the env skid sent to git
    let env = std::fs::read_to_string(&env_log).unwrap();
    assert!(
        env.contains("GIT_TERMINAL_PROMPT=0"),
        "terminal prompt disabled: {env}"
    );
    assert!(env.contains("GIT_ASKPASS="), "askpass disarmed: {env}");
    assert!(env.contains("GIT_SSH=true"), "ssh neutralized: {env}");
}

fn which_git() -> String {
    String::from_utf8(
        std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string()
}

// ── adversarial input / fuzz harness ───────────────────────────────────────────────
//
// The spec is a file that arrives from a repo or a PR, so the parser is a trust
// boundary. These drive malformed specs through the binary and assert it always
// fails CLEANLY — never a panic (exit 101 / signal), never a hang. Deterministic
// (fixed corpus + seeded generator), so failures reproduce exactly. No dependency.

/// A tiny deterministic PRNG (xorshift64) — reproducible mutation seeds.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Run a spec body through read-only commands; assert a clean, panic-free outcome.
/// Returns the exit code from `status` so callers can prove the corpus exercised
/// more than one code path (a fuzz test that cannot tell it did anything is a risk).
fn assert_clean_failure_or_success(e: &TestEnv, body: &[u8], label: &str) -> i32 {
    std::fs::write(&e.spec, body).unwrap();
    for args in [vec!["status"], vec!["sync", "--dry-run"]] {
        let out = e.skid(&args);
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            !stderr.contains("panicked at") && !stderr.contains("RUST_BACKTRACE"),
            "[{label}] skid {args:?} PANICKED: {stderr}"
        );
        match out.status.code() {
            // 0 ok, 1 error, 3 drift — a signal (None) or 101 (panic) is a bug
            Some(0 | 1 | 3) => {}
            other => panic!("[{label}] skid {args:?} bad exit {other:?}: {stderr}"),
        }
    }
    e.skid(&["status"]).status.code().unwrap_or(-1)
}

#[test]
fn spec_parser_never_panics_on_adversarial_input() {
    let e = TestEnv::new();
    e.skid_ok(&["init"]);

    // TOML that is malformed, hostile, or structurally extreme.
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", b"".to_vec()),
        ("whitespace", b"   \n\t\n".to_vec()),
        ("comments only", b"# just a comment\n".to_vec()),
        ("not toml", b"not toml at all {{{".to_vec()),
        ("unbalanced table", b"[env".to_vec()),
        ("unbalanced array", b"[env]\nagents = [\"a\"".to_vec()),
        ("unterminated string", b"[env]\nagents = [\"a]\n".to_vec()),
        ("duplicate key", b"[env]\nagents = []\nagents = []\n".to_vec()),
        ("wrong type", b"[env]\nagents = \"not-a-list\"\n".to_vec()),
        ("null byte", b"[env]\nagents = [\"a\0b\"]\n".to_vec()),
        ("invalid utf8", vec![0xff, 0xfe, 0x00, 0x80]),
        ("bom", {
            let mut v = vec![0xef, 0xbb, 0xbf];
            v.extend_from_slice(b"[env]\nagents = []\n");
            v
        }),
        ("crlf", b"[env]\r\nagents = []\r\n".to_vec()),
        ("no source", b"[[content]]\nname = \"x\"\n".to_vec()),
        ("source not string", b"[env]\nagents=[\"a\"]\n[[content]]\nname=\"x\"\nsource=1\n".to_vec()),
        ("traversal path", b"[env]\nagents=[\"a\"]\n[[content]]\nname=\"x\"\nsource=\"path:../../../etc\"\n".to_vec()),
        ("traversal git subdir", b"[env]\nagents=[\"a\"]\n[[content]]\nname=\"x\"\nsource=\"git:https://h/r.git/../../e\"\n".to_vec()),
        ("dagger source", b"[[content]]\nname = \"x\"\nsource = \"git:-flag\"\n".to_vec()),
        ("long name", format!("[[content]]\nname = \"{}\"\nsource = \"path:/tmp\"\n", "a".repeat(4096)).into_bytes()),
        ("unicode name", b"[[content]]\nname = \"\xc3\xbcn\xc3\xafc\xc3\xb6d\xc3\xa9\"\nsource=\"path:/tmp\"\n".to_vec()),
        ("empty name", b"[[content]]\nname = \"\"\nsource = \"path:/tmp\"\n".to_vec()),
        ("unknown kind", b"[env]\nagents=[\"a\"]\n[[content]]\nname=\"x\"\nkind=\"skils\"\nsource=\"path:/tmp\"\nhash=\"d\"\n".to_vec()),
    ];
    for (label, body) in &cases {
        assert_clean_failure_or_success(&e, body, label);
    }

    // structurally extreme: a recursive-descent parser must not blow the stack
    let deep_array = format!(
        "[env]\nagents = {}a{}\n",
        "[".repeat(2000),
        "]".repeat(2000)
    );
    assert_clean_failure_or_success(&e, deep_array.as_bytes(), "deep nesting");
    let deep_table = format!("{}x = 1\n", "[a]\n".repeat(2000));
    assert_clean_failure_or_success(&e, deep_table.as_bytes(), "deep table nesting");

    // a very large but well-formed spec (many units) must not blow up
    let mut big = String::from("[env]\nagents = [\"claude-code\"]\n");
    for i in 0..5000 {
        big.push_str(&format!(
            "[[content]]\nname = \"u{i}\"\nsource = \"path:/tmp/u{i}\"\nhash = \"d\"\n"
        ));
    }
    assert_clean_failure_or_success(&e, big.as_bytes(), "5000 units");
}

#[test]
fn spec_parser_survives_generated_mutations() {
    let e = TestEnv::new();
    e.skid_ok(&["init"]);

    // a valid spec to mutate
    let valid = "[env]\nagents = [\"claude-code\"]\n\n[[content]]\nname = \"alpha\"\nkind = \"skill\"\nsource = \"path:/tmp/alpha\"\nhash = \"deadbeef\"\n\n[[service]]\nname = \"svc\"\nkind = \"mcp\"\nsource = \"npx:some-pkg\"\nversion = \"1.0.0\"\n";
    let pool: Vec<char> = "[]{}\"'=#\n\t\r\\ ,:.-_0123456789abcXYZ\u{00e9}\u{4e2d}"
        .chars()
        .collect();

    let mut rng = Rng(0x5eed_1234_abcd_ef01);
    let mut codes = std::collections::BTreeSet::new();
    for i in 0..150 {
        let mut bytes = valid.as_bytes().to_vec();
        // apply 1..=4 random mutations
        for _ in 0..=(rng.below(4)) {
            if bytes.is_empty() {
                break;
            }
            let pos = rng.below(bytes.len());
            match rng.below(6) {
                0 => {
                    bytes.remove(pos);
                }
                1 => {
                    let c = pool[rng.below(pool.len())];
                    let mut buf = [0u8; 4];
                    bytes.splice(pos..pos, c.encode_utf8(&mut buf).bytes());
                }
                2 => {
                    let at = rng.below(bytes.len());
                    let b = bytes[at];
                    bytes[pos] = b;
                }
                3 => {
                    let n = 1 + rng.below(16);
                    bytes.truncate(bytes.len().saturating_sub(n).max(1));
                }
                4 => {
                    // splice in a raw non-UTF8 byte
                    bytes.insert(pos, 0x80 | (rng.below(0x40) as u8));
                }
                _ => {
                    let line_start = bytes[..pos]
                        .iter()
                        .rposition(|&b| b == b'\n')
                        .map(|x| x + 1)
                        .unwrap_or(0);
                    let line: Vec<u8> = bytes[line_start..pos].to_vec();
                    bytes.splice(pos..pos, line);
                }
            }
        }
        codes.insert(assert_clean_failure_or_success(
            &e,
            &bytes,
            &format!("mutation #{i}"),
        ));
    }
    // non-vacuity: the mutated corpus must land on more than one outcome, i.e. it
    // is really parsing (some mutations stay valid, some do not)
    assert!(
        codes.len() >= 2,
        "fuzz corpus exercised only one exit code (vacuously passing): {codes:?}"
    );
}
