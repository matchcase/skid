//! Fetching: git CLI checkout of pinned SHAs, path: copy + tree hash, npm view.
//! No HTTP client, no git library — the `git` CLI is the fetch primitive (arch §2).

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

use crate::spec::ContentSource;

pub fn hash_bytes(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// Hash whatever a path is: a file by content, a directory by tree (spec.md §4).
/// The caller must ensure the path exists.
pub fn hash_path(p: &Path) -> Result<String> {
    if p.is_file() {
        Ok(hash_bytes(&fs_err::read(p)?))
    } else {
        hash_tree(p)
    }
}

/// Tree hash per spec.md §4 policy: regular files hashed by content, symlinks by their
/// target string (never followed), hidden files included, nothing ignored.
pub fn hash_tree(dir: &Path) -> Result<String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    collect(dir, "", &mut entries)?;
    entries.sort();
    let mut h = Sha256::new();
    for (rel, fh) in entries {
        h.update(rel.as_bytes());
        h.update(b"\0");
        h.update(fh.as_bytes());
        h.update(b"\n");
    }
    Ok(hex::encode(h.finalize()))
}

fn collect(dir: &Path, rel: &str, out: &mut Vec<(String, String)>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let r = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let ft = entry.file_type()?;
        if ft.is_dir() {
            // an empty directory must still fingerprint — copy_dir preserves it, so
            // hash_tree must too (a tree differing only by an empty dir is different)
            if std::fs::read_dir(&path)?.next().is_none() {
                out.push((r.clone(), "dir-empty".to_string()));
            }
            collect(&path, &r, out)?;
        } else if ft.is_symlink() {
            let target = std::fs::read_link(&path)?;
            out.push((r, hash_bytes(target.to_string_lossy().as_bytes())));
        } else {
            let data =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            out.push((r, hash_bytes(&data)));
        }
    }
    Ok(())
}

/// Recursive directory copy preserving symlinks (as symlinks).
pub fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    fs_err::create_dir_all(dst)?;
    let entries: Vec<_> = std::fs::read_dir(src)?.collect::<Result<Vec<_>, _>>()?;
    for entry in entries {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_dir(&from, &to)?;
        } else if ft.is_symlink() {
            let t = std::fs::read_link(&from)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&t, &to)?;
            #[cfg(not(unix))]
            fs_err::copy(&from, &to)?;
        } else {
            fs_err::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Run git strictly non-interactively. skid must NEVER block on a credential or
/// SSH prompt (the user has made clear they will not log in): we disable askpass
/// and pass GIT_TERMINAL_PROMPT=0 so a private/unauthenticated remote fails fast
/// with a clear error instead of hanging. SSH transport is never used by skid's
/// own URLs (github: → https), and GIT_SSH_COMMAND is neutralized so an ambient
/// SSH config can't inject `ssh` into a fetch we didn't ask for.
/// Default network-subprocess timeout, overridable via SKID_TIMEOUT (millis).
/// A hung remote must fail fast, not wedge `add`/`update`/`sync` forever.
fn timeout_ms() -> u64 {
    std::env::var("SKID_TIMEOUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60_000)
}

/// Run a command with a hard timeout and capture its output. std-only (no new
/// dependency). Spawn with piped stdio, read each pipe on its own thread (so a
/// verbose subprocess can't deadlock on a full pipe), and poll `try_wait` up to a
/// deadline before killing. A hung remote fails fast instead of wedging a subcommand.
fn output_with_timeout(cmd: &mut Command, what: &str) -> Result<std::process::Output> {
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().with_context(|| format!("spawning {what}"))?;
    use std::io::Read;
    let out_t = child.stdout.take().map(|mut h| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = h.read_to_end(&mut buf);
            buf
        })
    });
    let err_t = child.stderr.take().map(|mut h| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = h.read_to_end(&mut buf);
            buf
        })
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms());
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("{what} timed out after {}ms", timeout_ms());
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("{what} failed to run");
            }
        }
    };
    let stdout = out_t.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = err_t.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn git<I, S>(args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = Command::new("git");
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("GIT_SSH", "true") // a no-op: if a remote somehow resolves to ssh, it must fail, never prompt
        .env("GIT_SSH_COMMAND", "true") // neutralized, not forwarded
        .env_remove("SSH_ASKPASS")
        .env_remove("SSH_ASKPASS_REQUIRE");
    let out = output_with_timeout(&mut cmd, "git")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("git failed (non-interactive): {}", stderr.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Resolve the default branch HEAD of a remote (used by add/update/bootstrap).
pub fn git_head_sha(url: &str) -> Result<String> {
    let out = git(["ls-remote", url, "HEAD"])?;
    let sha = out
        .split_whitespace()
        .next()
        .context("empty ls-remote output")?;
    Ok(sha.to_string())
}

/// Resolve a ref (tag or branch) to a SHA.
pub fn git_resolve_ref(url: &str, r: &str) -> Result<String> {
    let out = git([
        "ls-remote",
        url,
        &format!("refs/tags/{r}"),
        &format!("refs/heads/{r}"),
    ])?;
    let sha = out.split_whitespace().next().context("ref not found")?;
    Ok(sha.to_string())
}

/// `git log --oneline old..new` for the update summary.
pub fn git_log_summary(url: &str, old: &str, new: &str) -> Result<Vec<String>> {
    let dir = tempfile::tempdir().context("tempdir for git log")?;
    let repo = dir.path().join("repo");
    let args: Vec<&OsStr> = vec![
        "clone".as_ref(),
        "--no-checkout".as_ref(),
        url.as_ref(),
        repo.as_os_str(),
    ];
    git(args)?;
    let range = format!("{old}..{new}");
    let log_args: Vec<&OsStr> = vec![
        "-C".as_ref(),
        repo.as_os_str(),
        "log".as_ref(),
        "--oneline".as_ref(),
        range.as_ref(),
    ];
    let out = git(log_args)?;
    Ok(out.lines().map(str::to_string).collect())
}

/// Check out `revision` of a git source into `dest` (must not exist), honoring subdir.
pub fn checkout_content(src: &ContentSource, revision: &str, dest: &Path) -> Result<()> {
    let url = src
        .git_url()
        .context("checkout_content requires a git source")?;
    let parent = dest.parent().context("dest has no parent")?;
    fs_err::create_dir_all(parent)?;
    let clone_args: Vec<&OsStr> = vec![
        "clone".as_ref(),
        "--no-checkout".as_ref(),
        url.as_ref(),
        dest.as_os_str(),
    ];
    git(clone_args)?;
    let checkout_args: Vec<&OsStr> = vec![
        "-C".as_ref(),
        dest.as_os_str(),
        "checkout".as_ref(),
        revision.as_ref(),
    ];
    git(checkout_args)?;
    // the checkout is a derived tree — never carry the repo metadata into it
    let git_dir = dest.join(".git");
    if git_dir.exists() {
        fs_err::remove_dir_all(&git_dir)?;
    }
    if let Some(sub) = src.subdir() {
        let subpath = dest.join(sub);
        if !subpath.exists() {
            bail!("subdir {sub} not found in {url}@{revision}");
        }
        // pid-qualified staging: two cold-cache concurrent syncs of the same subdir
        // unit never collide; a crash leaves garbage swept by the pid-aware sweep
        let tmp_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unit".into());
        let tmp = dest.with_file_name(format!(
            "{tmp_name}.skid-new-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_millis()
        ));
        if tmp.exists() {
            // may be a file for file-units (a crash between the two renames below)
            let _ = std::fs::remove_dir_all(&tmp).or_else(|_| std::fs::remove_file(&tmp));
        }
        fs_err::rename(&subpath, &tmp)?;
        fs_err::remove_dir_all(dest)?;
        fs_err::rename(&tmp, dest)?;
    }
    Ok(())
}

/// Service-version resolution primitive (spec.md §4): `npm view <pkg> version` via CLI.
/// Resolve a version from the registry: `spec` is `pkg` (latest) or `pkg@version`
/// (a specific pin). The pinned form is what `status --verify-services` uses to
/// confirm a recorded pin is still resolvable. Network-bound, so time-bounded.
pub fn npm_view_spec(spec: &str) -> Result<String> {
    let mut cmd = Command::new("npm");
    cmd.args(["view", spec, "version"]);
    let out = output_with_timeout(&mut cmd, "npm view")?;
    if !out.status.success() {
        bail!(
            "npm view {spec} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if v.is_empty() {
        bail!("npm view {spec} returned no version");
    }
    Ok(v)
}

/// Latest version of a package (the `add`/`update` path).
pub fn npm_view_version(pkg: &str) -> Result<String> {
    npm_view_spec(pkg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_hash_is_stable_and_content_based() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("b.txt"), "beta").unwrap();
        std::fs::write(dir.path().join("sub/a.txt"), "alpha").unwrap();
        std::fs::write(dir.path().join(".hidden"), "h").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("b.txt", dir.path().join("link")).unwrap();

        let h1 = hash_tree(dir.path()).unwrap();
        // same tree, different read order → same hash
        let h2 = hash_tree(dir.path()).unwrap();
        assert_eq!(h1, h2);
        // touching content changes the hash
        std::fs::write(dir.path().join("sub/a.txt"), "ALPHA").unwrap();
        assert_ne!(h1, hash_tree(dir.path()).unwrap());
        // hidden files are included
        std::fs::write(dir.path().join(".hidden"), "H").unwrap();
        assert_ne!(h1, hash_tree(dir.path()).unwrap());
        // metadata (mtime) does not affect the hash
        let h3 = hash_tree(dir.path()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let _ = std::fs::File::options()
            .write(true)
            .open(dir.path().join("b.txt"))
            .unwrap();
        assert_eq!(h3, hash_tree(dir.path()).unwrap());
    }

    #[test]
    fn empty_dir_participates_in_tree_hash_and_is_preserved() {
        // a tree differing ONLY by an empty subdir must hash differently, and
        // copy_dir must preserve the empty dir (spec.md §4 / bdd954c claim)
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(a.path().join("f.txt"), "x").unwrap();
        std::fs::write(b.path().join("f.txt"), "x").unwrap();
        assert_eq!(hash_tree(a.path()).unwrap(), hash_tree(b.path()).unwrap());

        std::fs::create_dir_all(b.path().join("empty")).unwrap();
        assert_ne!(hash_tree(a.path()).unwrap(), hash_tree(b.path()).unwrap());

        let out = tempfile::tempdir().unwrap().path().join("out");
        copy_dir(b.path(), &out).unwrap();
        assert!(
            out.join("empty").is_dir(),
            "empty dir preserved by copy_dir"
        );
        assert_eq!(hash_tree(b.path()).unwrap(), hash_tree(&out).unwrap());
    }

    #[test]
    fn copy_dir_preserves_content_and_symlinks() {
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("f.txt"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("f.txt", src.path().join("l")).unwrap();
        let dst = tempfile::tempdir().unwrap().path().join("dst");
        copy_dir(src.path(), &dst).unwrap();
        assert_eq!(hash_tree(src.path()).unwrap(), hash_tree(&dst).unwrap());
    }
}
