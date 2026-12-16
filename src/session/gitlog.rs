//! What a session did in git, read back from git's own records (no command
//! log): the repo's reflogs (HEAD of every worktree, local and remote-tracking
//! branches, stash) for entries inside the session's live window, the tracked
//! files that differ from HEAD as it was at session start, and the worktrees
//! born in that window.
//!
//! Reflogs don't say who did it: a person or another agent working in the same
//! repo at the same time shows up too. `overlap` names the other den sessions
//! in the repo whose windows overlap, so the reader knows to be careful.

use super::Session;
use super::worktree::{git, window};
use crate::util::{birthtime, canon};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub struct FileChange {
    /// git's status letter: M, A, D, R, C, T
    pub status: char,
    /// path relative to the repo top (renames: "old → new")
    pub path: String,
    /// lines added / deleted; None for binary files
    pub lines: Option<(u64, u64)>,
    /// the file had uncommitted changes already when the session started
    pub dirty_before: bool,
}

pub struct Op {
    pub time: f64,
    /// HEAD, HEAD@<worktree>, a branch, origin/x, stash
    pub refname: String,
    pub old: String,
    pub new: String,
    pub msg: String,
}

pub struct Report {
    pub top: PathBuf,
    /// HEAD at session start
    pub base: Option<String>,
    pub files: Vec<FileChange>,
    pub ops: Vec<Op>,
    pub worktrees: Vec<PathBuf>,
    /// other den sessions in this repo whose live windows overlap
    pub overlap: Vec<String>,
}

impl Report {
    pub fn lines(&self) -> (u64, u64) {
        self.files.iter().filter_map(|f| f.lines).fold((0, 0), |a, l| (a.0 + l.0, a.1 + l.1))
    }
}

struct Repo {
    top: PathBuf,
    common: PathBuf,
    gitdir: PathBuf,
}

fn repo_of(dir: &Path) -> Option<Repo> {
    let o = git(dir, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir", "--git-dir"])?;
    let mut l = o.lines();
    let top = canon(Path::new(l.next()?));
    let common = canon(Path::new(l.next()?));
    let gitdir = canon(Path::new(l.next()?));
    Some(Repo { top, common, gitdir })
}

/// HEAD of the repo at `dir`, recorded when a session starts.
pub fn head(dir: &Path) -> Option<String> {
    git(dir, &["rev-parse", "-q", "--verify", "HEAD"]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// One reflog line: "<old> <new> <who> <ts> <tz>\t<msg>". The identity is
/// skipped (never shown).
fn parse(line: &str) -> Option<(f64, String, String, String)> {
    let (head, msg) = line.split_once('\t').unwrap_or((line, ""));
    let mut sp = head.splitn(3, ' ');
    let old = sp.next()?.to_string();
    let new = sp.next()?.to_string();
    let mut back = head.rsplitn(3, ' ');
    let _tz = back.next()?;
    let ts: f64 = back.next()?.parse().ok()?;
    Some((ts, old, new, msg.to_string()))
}

/// Reflog files of the repo: (label, path). HEAD logs first, so a commit seen
/// both on HEAD and on its branch is shown once, as HEAD's.
fn reflogs(r: &Repo) -> Vec<(String, PathBuf)> {
    let mut out = vec![("HEAD".to_string(), r.common.join("logs/HEAD"))];
    if let Ok(rd) = std::fs::read_dir(r.common.join("worktrees")) {
        for e in rd.flatten() {
            out.push((format!("HEAD@{}", e.file_name().to_string_lossy()), e.path().join("logs/HEAD")));
        }
    }
    let refs = r.common.join("logs/refs");
    for e in walkdir::WalkDir::new(&refs).into_iter().flatten().filter(|e| e.file_type().is_file()) {
        let Ok(rel) = e.path().strip_prefix(&refs) else { continue };
        let rel = rel.to_string_lossy();
        let label = rel
            .strip_prefix("heads/")
            .or_else(|| rel.strip_prefix("remotes/"))
            .unwrap_or(rel.as_ref())
            .to_string();
        out.push((label, e.path().to_path_buf()));
    }
    out
}

/// HEAD as of `t`, from the session's own HEAD reflog (older sessions did
/// not record it).
fn head_at(gitdir: &Path, t: f64) -> Option<String> {
    let s = std::fs::read_to_string(gitdir.join("logs/HEAD")).ok()?;
    s.lines().filter_map(parse).take_while(|(ts, ..)| *ts < t).last().map(|(_, _, new, _)| new)
}

fn ops(r: &Repo, a: f64, z: f64) -> Vec<Op> {
    // a commit lands in HEAD's log and in its branch's: keep HEAD's only
    let mut on_head = HashSet::new();
    let mut out = vec![];
    for (label, p) in reflogs(r) {
        let Ok(s) = std::fs::read_to_string(&p) else { continue };
        let is_head = label.starts_with("HEAD");
        for (ts, old, new, msg) in s.lines().filter_map(parse) {
            // reflog times are whole seconds
            if ts < a.floor() || ts > z {
                continue;
            }
            let key = (ts as i64, new.clone(), msg.clone());
            if is_head {
                on_head.insert(key);
            } else if on_head.contains(&key) {
                continue;
            }
            let msg = if msg.is_empty() && old.bytes().all(|b| b == b'0') { "(worktree added)".into() } else { msg };
            out.push(Op { time: ts, refname: label.clone(), old, new, msg });
        }
    }
    out.sort_by(|x, y| x.time.total_cmp(&y.time));
    out
}

fn files(r: &Repo, base: &str, dirty: &HashSet<PathBuf>) -> Vec<FileChange> {
    let diff = |fmt: &str| {
        git(&r.top, &["-c", "core.quotepath=false", "diff", "-M", fmt, base, "--"]).unwrap_or_default()
    };
    let (names, nums) = (diff("--name-status"), diff("--numstat"));
    names
        .lines()
        .zip(nums.lines())
        .filter_map(|(n, c)| {
            let f: Vec<&str> = n.split('\t').collect();
            let status = f.first()?.chars().next()?;
            let path = if f.len() >= 3 { format!("{} → {}", f[1], f[2]) } else { f.get(1)?.to_string() };
            let cur = r.top.join(f.last()?);
            let mut cn = c.split('\t');
            let lines = match (cn.next()?.parse().ok(), cn.next()?.parse().ok()) {
                (Some(a), Some(d)) => Some((a, d)),
                _ => None,
            };
            Some(FileChange { status, path, lines, dirty_before: dirty.contains(&cur) })
        })
        .collect()
}

fn worktrees(r: &Repo, a: f64, z: f64) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(r.common.join("worktrees")) else { return vec![] };
    rd.flatten()
        .filter(|e| birthtime(&e.path()).is_some_and(|b| a <= b && b <= z))
        .filter_map(|e| {
            let g = std::fs::read_to_string(e.path().join("gitdir")).ok()?;
            Some(Path::new(g.trim()).parent()?.to_path_buf())
        })
        .collect()
}

/// `dirty`: absolute paths of files that had uncommitted changes (or were
/// untracked) at session start, from the snapshot.
pub fn report(s: &Session, dirty: &HashSet<PathBuf>) -> Option<Report> {
    let r = repo_of(Path::new(&s.meta.cwd))?;
    let (a, z) = window(s);
    let base = s.meta.git_head.clone().or_else(|| head_at(&r.gitdir, a));
    let files = base.as_deref().map(|b| files(&r, b, dirty)).unwrap_or_default();
    let overlap = super::all()
        .into_iter()
        .filter(|o| o.meta.id != s.meta.id)
        .filter(|o| {
            let (oa, oz) = window(o);
            oa <= z && a <= oz
        })
        .filter(|o| repo_of(Path::new(&o.meta.cwd)).is_some_and(|x| x.common == r.common))
        .map(|o| o.meta.id)
        .collect();
    Some(Report { ops: ops(&r, a, z), worktrees: worktrees(&r, a, z), top: r.top, base, files, overlap })
}
