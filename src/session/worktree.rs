//! Git worktrees agents leave behind.
//!
//! Agents run in their own `git worktree add` checkouts (Claude Code's
//! `.claude/worktrees/`, swarms of parallel agents …) and often never remove
//! them. den looks at the repos its sessions ran in and removes the ones that
//! are safe to remove:
//!
//! - made by an agent: created while a den session was running in that repo,
//!   or under a known agent worktree dir (`--any` drops this condition)
//! - idle longer than `worktree.expire` (git activity and the dir's mtime)
//! - nothing would be lost: no uncommitted or untracked changes, no ignored
//!   *files* (.env and the like; ignored dirs are build output), HEAD on some
//!   branch, tag or remote, not locked, no live den session inside it
//!
//! Removal is a plain `git worktree remove` (never --force); the branch stays
//! unless `--branches`, and then only `git branch -d` (merged branches).
//! Worktrees whose directory is already gone are pruned.

use super::Session;
use crate::util::{birthtime, canon, find_real, home_dir, human_dur, now, parse_duration};
use anyhow::Result;
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Path parts of the dirs agents put their worktrees in.
const AGENT_DIRS: &[&str] = &["/.claude/worktrees/", "/.codex/worktrees/", "/.cursor/worktrees/"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Clean,
    /// directory is gone; only git's record is left
    Missing,
    Locked,
    InUse(String),
    Dirty(usize),
    IgnoredFiles(String),
    /// detached HEAD with commits on no branch, tag or remote
    Unreachable,
}

impl State {
    fn label(&self) -> String {
        match self {
            State::Clean => "clean".into(),
            State::Missing => "missing".into(),
            State::Locked => "locked".into(),
            State::InUse(id) => format!("in use ({id})"),
            State::Dirty(n) => format!("{n} uncommitted"),
            State::IgnoredFiles(f) => format!("ignored files ({f})"),
            State::Unreachable => "commits on no branch".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Worktree {
    /// a worktree of the repo that still exists, to run git in
    pub repo: PathBuf,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub state: State,
    /// the den session (or agent dir) that made it; None = someone else
    pub origin: Option<String>,
    pub idle: f64,
}

pub(super) fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new(find_real("git"))
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

fn mtime(p: &Path) -> f64 {
    std::fs::symlink_metadata(p).map_or(0.0, |m| m.mtime() as f64 + m.mtime_nsec() as f64 / 1e9)
}

/// Live window of a session: start .. end (or now while it runs, or its last
/// sign of life when it died without an end).
pub(super) fn window(s: &Session) -> (f64, f64) {
    let end = match s.meta.end {
        Some(e) => e,
        None if s.meta.running() => f64::INFINITY,
        None => s.last_active(),
    };
    (s.meta.start, end)
}

fn alive(s: &Session) -> bool {
    s.meta.end.is_none() && (s.meta.running() || (s.meta.pid == 0 && now() - s.last_active() < 900.0))
}

pub(super) struct Repo {
    pub common: PathBuf,
    /// any existing dir inside the repo
    pub dir: PathBuf,
    pub sessions: Vec<Session>,
}

/// Repos den sessions ran in (keyed by git common dir), plus `extra` dirs.
pub(super) fn repos(extra: &[PathBuf]) -> Vec<Repo> {
    let mut out: BTreeMap<PathBuf, Repo> = BTreeMap::new();
    let mut add = |dir: &Path, s: Option<Session>| {
        if !dir.is_dir() {
            return;
        }
        let Some(c) = git(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"]) else { return };
        let common = canon(Path::new(c.trim()));
        let r = out.entry(common.clone()).or_insert_with(|| Repo { common, dir: dir.to_path_buf(), sessions: vec![] });
        r.sessions.extend(s);
    };
    for d in extra {
        add(d, None);
    }
    for s in super::all() {
        let cwd = PathBuf::from(&s.meta.cwd);
        // never the home dir itself: a session there is not "in a repo"
        if cwd != home_dir() {
            add(&cwd, Some(s));
        }
    }
    out.into_values().collect()
}

fn inspect(repo: &Repo, all: &[Session]) -> Vec<Worktree> {
    let Some(list) = git(&repo.dir, &["worktree", "list", "--porcelain"]) else { return vec![] };
    // admin dirs: <common>/worktrees/<name>/gitdir holds "<path>/.git"
    let mut admin: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(repo.common.join("worktrees")) {
        for e in rd.flatten() {
            if let Ok(g) = std::fs::read_to_string(e.path().join("gitdir")) {
                let wt = Path::new(g.trim()).parent().unwrap_or(Path::new("/")).to_path_buf();
                admin.insert(canon(&wt), e.path());
                admin.insert(wt, e.path());
            }
        }
    }
    let mut out = Vec::new();
    for (i, block) in list.split("\n\n").enumerate() {
        if i == 0 || block.trim().is_empty() {
            continue; // the main worktree
        }
        let mut path = None;
        let (mut branch, mut detached, mut locked, mut prunable) = (None, false, false, false);
        for l in block.lines() {
            if let Some(p) = l.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(b) = l.strip_prefix("branch ") {
                branch = Some(b.trim_start_matches("refs/heads/").to_string());
            } else if l == "detached" {
                detached = true;
            } else if l == "locked" || l.starts_with("locked ") {
                locked = true;
            } else if l == "prunable" || l.starts_with("prunable ") {
                prunable = true;
            }
        }
        let Some(raw) = path else { continue };
        let path = canon(&raw);
        let adm = admin.get(&path).or_else(|| admin.get(&raw)).cloned();
        let born = adm.as_deref().and_then(birthtime);
        let last = ["HEAD", "index", "logs/HEAD", "ORIG_HEAD"]
            .iter()
            .filter_map(|f| adm.as_ref().map(|a| mtime(&a.join(f))))
            .fold(mtime(&path), f64::max)
            .max(born.unwrap_or(0.0));
        let ps = path.display().to_string();
        let origin = born
            .and_then(|b| {
                repo.sessions.iter().find(|s| {
                    let (a, z) = window(s);
                    a <= b && b <= z
                })
            })
            .map(|s| s.meta.id.clone())
            .or_else(|| AGENT_DIRS.iter().find(|d| ps.contains(*d)).map(|d| d.trim_matches('/').to_string()));
        let state = if prunable || !path.exists() {
            State::Missing
        } else if locked {
            State::Locked
        } else if let Some(s) = all.iter().find(|s| alive(s) && canon(Path::new(&s.meta.cwd)).starts_with(&path)) {
            State::InUse(s.meta.id.clone())
        } else {
            examine(&path, detached)
        };
        out.push(Worktree { repo: repo.dir.clone(), path, branch, state, origin, idle: now() - last });
    }
    out
}

/// Would `git worktree remove` lose anything here?
fn examine(path: &Path, detached: bool) -> State {
    let Some(st) = git(path, &["status", "--porcelain", "--untracked-files=all"]) else {
        return State::Dirty(0);
    };
    let n = st.lines().filter(|l| !l.is_empty()).count();
    if n > 0 {
        return State::Dirty(n);
    }
    let ign = git(path, &["ls-files", "-o", "-i", "--exclude-standard", "--directory"]).unwrap_or_default();
    if let Some(f) = ign
        .lines()
        .find(|l| !l.is_empty() && !l.ends_with('/') && !l.ends_with(".DS_Store"))
    {
        return State::IgnoredFiles(f.to_string());
    }
    if detached {
        let refs = git(path, &["for-each-ref", "--contains", "HEAD", "--count=1", "refs/heads", "refs/tags", "refs/remotes"]);
        if refs.is_none_or(|r| r.trim().is_empty()) {
            return State::Unreachable;
        }
    }
    State::Clean
}

pub struct Opts {
    pub older: f64,
    /// also worktrees no agent made
    pub any: bool,
    pub branches: bool,
    pub dry_run: bool,
    pub repo: Option<PathBuf>,
}

pub fn list(repo: Option<&Path>) -> Vec<Worktree> {
    let extra: Vec<PathBuf> = repo.map(|r| vec![r.to_path_buf()]).unwrap_or_default();
    let all = super::all();
    let mut out: Vec<Worktree> = repos(&extra).iter().flat_map(|r| inspect(r, &all)).collect();
    if let Some(r) = repo
        && let Some(c) = git(r, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
    {
        let c = canon(Path::new(c.trim()));
        out.retain(|w| {
            git(&w.repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .is_some_and(|x| canon(Path::new(x.trim())) == c)
        });
    }
    out
}

/// What `clean` would do with `w`: Some(reason it stays) or None (goes).
fn keep_reason(w: &Worktree, o: &Opts) -> Option<String> {
    if w.state == State::Missing {
        return None;
    }
    if w.state != State::Clean {
        return Some(w.state.label());
    }
    if w.origin.is_none() && !o.any {
        return Some("not made by an agent (--any)".into());
    }
    if w.idle < o.older {
        return Some(format!("active {} ago", human_dur(w.idle)));
    }
    None
}

/// Remove the safe ones. Returns (removed, pruned).
pub fn clean(o: &Opts, verbose: bool) -> Result<(usize, usize)> {
    let (mut removed, mut pruned) = (0, 0);
    let mut prune_in: Vec<PathBuf> = Vec::new();
    for w in list(o.repo.as_deref()) {
        if let Some(why) = keep_reason(&w, o) {
            if verbose {
                println!("keep    {}  {why}", tilde(&w.path));
            }
            continue;
        }
        if w.state == State::Missing {
            if verbose {
                println!("{}  {}  (directory gone)", if o.dry_run { "would prune " } else { "prune " }, tilde(&w.path));
            }
            if !prune_in.contains(&w.repo) {
                prune_in.push(w.repo.clone());
            }
            pruned += 1;
            continue;
        }
        if o.dry_run {
            println!("would remove  {}  [{}]", tilde(&w.path), w.branch.as_deref().unwrap_or("detached"));
            removed += 1;
            continue;
        }
        let p = w.path.display().to_string();
        if git(&w.repo, &["worktree", "remove", &p]).is_none() {
            eprintln!("den: git worktree remove {} failed; left as is", tilde(&w.path));
            continue;
        }
        removed += 1;
        let mut note = String::new();
        if o.branches
            && let Some(b) = &w.branch
        {
            note = if git(&w.repo, &["branch", "-d", b]).is_some() {
                format!(", branch {b} deleted")
            } else {
                format!(", branch {b} kept (not merged)")
            };
        }
        if verbose {
            println!("removed {}{note}", tilde(&w.path));
        }
    }
    if !o.dry_run {
        for r in prune_in {
            let _ = git(&r, &["worktree", "prune"]);
        }
    }
    Ok((removed, pruned))
}

pub(super) fn tilde(p: &Path) -> String {
    let h = home_dir().display().to_string();
    let s = p.display().to_string();
    match s.strip_prefix(&h) {
        Some(rest) if !h.is_empty() => format!("~{rest}"),
        _ => s,
    }
}

/// `den worktree [--clean]`
pub fn report(clean_: bool, older: Option<String>, any: bool, branches: bool, dry_run: bool, repo: Option<String>) -> Result<()> {
    let cfg = crate::config::load(None)?;
    let older = parse_duration(older.as_deref().unwrap_or(&cfg.worktree.expire))?;
    let repo = repo.map(|r| canon(&crate::util::expand_tilde(&r)));
    let o = Opts { older, any, branches, dry_run, repo };
    if clean_ || dry_run {
        let (r, p) = clean(&o, true)?;
        let verb = if dry_run { "would remove" } else { "removed" };
        println!("{verb} {r} worktree(s), pruned {p} missing");
        return Ok(());
    }
    let ws = list(o.repo.as_deref());
    if ws.is_empty() {
        println!("no extra worktrees in the repos den sessions ran in");
        return Ok(());
    }
    println!("{:<8} {:>6}  {:<24} {:<40} PATH", "CLEAN?", "IDLE", "BRANCH", "STATE / ORIGIN");
    for w in &ws {
        let verdict = if keep_reason(w, &o).is_none() { "yes" } else { "no" };
        let origin = w.origin.as_deref().unwrap_or("-");
        println!(
            "{:<8} {:>6}  {:<24} {:<40} {}",
            verdict,
            human_dur(w.idle),
            w.branch.as_deref().unwrap_or("(detached)"),
            format!("{} · {origin}", w.state.label()),
            tilde(&w.path)
        );
    }
    println!("\nremove the \"yes\" ones: den worktree --clean   (idle > {}; --older, --any, --branches)", cfg.worktree.expire);
    Ok(())
}
