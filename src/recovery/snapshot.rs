//! Session-start snapshot of the files git can't give back.
//!
//! The delete guard only sees deletes. Overwrites (`mv a b`, `> file`,
//! `sed -i`, an agent's own Write tool) lose data just as well and never pass
//! through it, and no rule set will ever cover them all. So instead of adding
//! rules, den keeps a copy of everything that has no other copy:
//!
//! - tracked files with uncommitted changes
//! - untracked files
//! - ignored *files* up to 1 MiB (.env, local settings); ignored directories
//!   are build output and are skipped
//!
//! Clean tracked files are not copied: git already has them.
//!
//! Copies are APFS clones where possible (no data is duplicated until the
//! file changes); otherwise real copies, bounded by `snapshot.copy_limit`.
//!
//! The index doubles as the ownership record: a path listed here existed
//! before the session, whatever its birthtime says now (`sed -i` and editors
//! that write-then-rename give an old file a new birthtime).
//!
//! Layout: <session>/snapshot/{index, info.json, files/<relative path>}

use crate::config::Config;
use crate::util::{den_home, find_real, home_dir, now, parse_size};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const IGNORED_FILE_MAX: u64 = 1024 * 1024;
const TIME_BUDGET: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Info {
    pub time: f64,
    /// files that existed and were recorded in the index
    pub listed: usize,
    /// of those, how many have a copy under files/
    pub saved: usize,
    /// bytes really copied (clones cost nothing)
    pub copied_bytes: u64,
    /// stopped early: max_files or the time budget was hit
    pub partial: bool,
    /// files that kept changing while they were copied: listed, not saved
    #[serde(default)]
    pub unstable: usize,
    /// why there is no snapshot at all
    #[serde(default)]
    pub skipped: Option<String>,
}

pub struct Entry {
    pub rel: PathBuf,
    pub len: u64,
    pub mtime_ns: i128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Modified,
    Deleted,
}

fn dir(session_dir: &Path) -> PathBuf {
    session_dir.join("snapshot")
}

fn mtime_ns(md: &std::fs::Metadata) -> i128 {
    md.mtime() as i128 * 1_000_000_000 + md.mtime_nsec() as i128
}

fn git_list(project: &Path, args: &[&str]) -> Option<Vec<PathBuf>> {
    let out = Command::new(find_real("git"))
        .arg("-C")
        .arg(project)
        .args(["ls-files", "-z"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| {
        out.stdout
            .split(|b| *b == 0)
            // "dir/" = a collapsed directory (nested repo, ignored dir)
            .filter(|s| !s.is_empty() && !s.ends_with(b"/"))
            .map(|s| PathBuf::from(OsStr::from_bytes(s)))
            .collect()
    })
}

/// Relative paths worth keeping, most valuable first (so a `max` cut drops
/// bulk untracked files before uncommitted work), and whether it was cut.
fn candidates(project: &Path, max: usize) -> (Vec<PathBuf>, bool) {
    let mut out = Vec::new();
    if let Some(modified) = git_list(project, &["-m"]) {
        out.extend(modified);
        let ignored = git_list(project, &["-o", "-i", "--exclude-standard", "--directory"]);
        out.extend(ignored.unwrap_or_default().into_iter().filter(|rel| {
            std::fs::symlink_metadata(project.join(rel)).is_ok_and(|m| m.is_file() && m.len() <= IGNORED_FILE_MAX)
        }));
        out.extend(git_list(project, &["-o", "--exclude-standard"]).unwrap_or_default());
    } else {
        // not a git repo: nothing is recoverable, take what the walker shows
        let walker = ignore::WalkBuilder::new(project)
            .hidden(false)
            .require_git(false)
            .filter_entry(|e| {
                let n = e.file_name();
                n != ".git" && n != "node_modules" && n != "target"
            })
            .build();
        let t0 = Instant::now();
        for e in walker.flatten() {
            if e.file_type().is_some_and(|t| t.is_file() || t.is_symlink())
                && let Ok(rel) = e.path().strip_prefix(project)
            {
                out.push(rel.to_path_buf());
            }
            if out.len() > max || t0.elapsed() > TIME_BUDGET {
                break;
            }
        }
    }
    let mut seen = HashSet::new();
    out.retain(|r| !r.components().any(|c| c.as_os_str() == ".git") && seen.insert(r.clone()));
    let partial = out.len() > max;
    out.truncate(max);
    (out, partial)
}

#[cfg(target_os = "macos")]
fn clone_file(src: &Path, dst: &Path) -> bool {
    use std::ffi::CString;
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let (Ok(s), Ok(d)) = (CString::new(src.as_os_str().as_bytes()), CString::new(dst.as_os_str().as_bytes()))
    else {
        return false;
    };
    unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), CLONE_NOFOLLOW) == 0 }
}

#[cfg(not(target_os = "macos"))]
fn clone_file(_src: &Path, _dst: &Path) -> bool {
    false
}

/// Copy one file or symlink. Returns bytes really copied (0 for a clone or a
/// symlink), or None if it wasn't saved (`budget` too small, I/O error).
fn save_one(src: &Path, dst: &Path, md: &std::fs::Metadata, budget: u64) -> Option<u64> {
    if let Some(par) = dst.parent() {
        std::fs::create_dir_all(par).ok()?;
    }
    if md.file_type().is_symlink() {
        let target = std::fs::read_link(src).ok()?;
        return std::os::unix::fs::symlink(target, dst).ok().map(|_| 0);
    }
    if clone_file(src, dst) {
        return Some(0);
    }
    if md.len() > budget {
        return None;
    }
    std::fs::copy(src, dst).ok()
}

enum Saved {
    Yes(u64),
    No,
    Unstable,
}

/// `save_one`, checked: if the file changed while it was copied (size or
/// mtime differ afterwards) the copy may be torn, so drop it and try again.
/// A file still changing after three tries is not saved. `md` ends up as the
/// metadata the saved copy matches.
fn save_stable(src: &Path, dst: &Path, md: &mut std::fs::Metadata, budget: u64) -> Saved {
    for _ in 0..3 {
        let Some(n) = save_one(src, dst, md, budget) else { return Saved::No };
        match std::fs::symlink_metadata(src) {
            Ok(after) if after.len() == md.len() && mtime_ns(&after) == mtime_ns(md) => return Saved::Yes(n),
            Ok(after) => *md = after,
            Err(_) => return Saved::Yes(n), // gone meanwhile: the copy is all that is left
        }
        let _ = std::fs::remove_file(dst);
        if !md.is_file() && !md.file_type().is_symlink() {
            return Saved::No;
        }
    }
    Saved::Unstable
}

/// Take the snapshot for a new session. Never fails the session: whatever
/// goes wrong ends up in info.json.
pub fn take(session_dir: &Path, project: &Path, cfg: &Config) -> Info {
    let mut info = Info { time: now(), ..Default::default() };
    let d = dir(session_dir);
    {
        use std::os::unix::fs::DirBuilderExt;
        // 0700: the snapshot may hold .env files and the like
        if let Err(e) = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d.join("files")) {
            info.skipped = Some(format!("cannot create snapshot dir: {e}"));
            return info;
        }
    }
    if !cfg.snapshot.enabled {
        info.skipped = Some("snapshot.enabled = false".into());
    } else if home_dir().starts_with(project) {
        info.skipped = Some("project is the home directory or above it".into());
    }
    if info.skipped.is_none() {
        let t0 = Instant::now();
        let (set, partial) = candidates(project, cfg.snapshot.max_files);
        info.partial = partial;
        let mut budget = parse_size(&cfg.snapshot.copy_limit).unwrap_or(0);
        let skip = den_home();
        let mut index = Vec::new();
        for rel in set {
            let src = project.join(&rel);
            if src.starts_with(&skip) {
                continue;
            }
            let Ok(mut md) = std::fs::symlink_metadata(&src) else { continue };
            if !md.is_file() && !md.file_type().is_symlink() {
                continue;
            }
            if t0.elapsed() > TIME_BUDGET {
                info.partial = true;
            } else {
                match save_stable(&src, &d.join("files").join(&rel), &mut md, budget) {
                    Saved::Yes(n) => {
                        budget -= n;
                        info.copied_bytes += n;
                        info.saved += 1;
                    }
                    Saved::Unstable => info.unstable += 1,
                    Saved::No => {}
                }
            }
            // listed even when not copied: it still existed before the session
            index.extend_from_slice(format!("{}\t{}\t", md.len(), mtime_ns(&md)).as_bytes());
            index.extend_from_slice(rel.as_os_str().as_bytes());
            index.push(0);
            info.listed += 1;
        }
        if let Err(e) = std::fs::write(d.join("index"), index) {
            info.skipped = Some(format!("cannot write index: {e}"));
        }
    }
    if let Ok(j) = serde_json::to_vec_pretty(&info) {
        let _ = std::fs::write(d.join("info.json"), j);
    }
    info
}

pub fn info(session_dir: &Path) -> Option<Info> {
    serde_json::from_slice(&std::fs::read(dir(session_dir).join("info.json")).ok()?).ok()
}

pub fn entries(session_dir: &Path) -> Vec<Entry> {
    let Ok(raw) = std::fs::read(dir(session_dir).join("index")) else { return vec![] };
    raw.split(|b| *b == 0)
        .filter_map(|rec| {
            let mut it = rec.splitn(3, |b| *b == b'\t');
            let len = std::str::from_utf8(it.next()?).ok()?.parse().ok()?;
            let mtime_ns = std::str::from_utf8(it.next()?).ok()?.parse().ok()?;
            let rel = PathBuf::from(OsStr::from_bytes(it.next()?));
            Some(Entry { rel, len, mtime_ns })
        })
        .collect()
}

/// Absolute paths that existed when the session started.
pub fn existing(session_dir: &Path, project: &Path) -> HashSet<PathBuf> {
    entries(session_dir).into_iter().map(|e| project.join(e.rel)).collect()
}

/// Snapshotted files that have since been modified or deleted.
pub fn changes(session_dir: &Path, project: &Path) -> Vec<(PathBuf, Change)> {
    entries(session_dir)
        .into_iter()
        .filter_map(|e| match std::fs::symlink_metadata(project.join(&e.rel)) {
            Err(_) => Some((e.rel, Change::Deleted)),
            Ok(md) if md.len() != e.len || mtime_ns(&md) != e.mtime_ns => Some((e.rel, Change::Modified)),
            Ok(_) => None,
        })
        .collect()
}

/// The session-start copy of an absolute path, if this session has one.
pub fn copy_of(session_dir: &Path, project: &Path, abs: &Path) -> Option<PathBuf> {
    let p = dir(session_dir).join("files").join(abs.strip_prefix(project).ok()?);
    std::fs::symlink_metadata(&p).is_ok_and(|m| !m.is_dir()).then_some(p)
}

/// Copy a snapshot file back out (the snapshot keeps its copy).
pub fn copy_out(src: &Path, dst: &Path) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(src)?;
    save_one(src, dst, &md, u64::MAX)
        .map(|_| ())
        .ok_or_else(|| std::io::Error::other(format!("cannot copy to {}", dst.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_of_a_file_that_keeps_changing_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let (src, dst) = (d.path().join("busy"), d.path().join("copy"));
        std::fs::write(&src, "0").unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (s2, p2) = (stop.clone(), src.clone());
        let w = std::thread::spawn(move || {
            let mut i = 0u64;
            while !s2.load(std::sync::atomic::Ordering::Relaxed) {
                i += 1;
                let _ = std::fs::write(&p2, i.to_string().repeat((i % 50 + 1) as usize));
            }
        });
        std::thread::sleep(Duration::from_millis(20));
        let mut unstable = false;
        for _ in 0..20 {
            let mut md = std::fs::symlink_metadata(&src).unwrap();
            if matches!(save_stable(&src, &dst, &mut md, u64::MAX), Saved::Unstable) {
                unstable = true;
                assert!(!dst.exists(), "a torn copy was kept");
                break;
            }
            let _ = std::fs::remove_file(&dst);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        w.join().unwrap();
        assert!(unstable);

        // a quiet file is saved, and md matches it
        std::fs::write(&src, "still").unwrap();
        let mut md = std::fs::symlink_metadata(&src).unwrap();
        assert!(matches!(save_stable(&src, &dst, &mut md, u64::MAX), Saved::Yes(_)));
        assert_eq!(std::fs::read(&dst).unwrap(), b"still");
    }
}
