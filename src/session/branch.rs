//! Local git branches agents leave behind.
//!
//! Agents create branches freely (a branch per task, `backup/…-before-…`
//! before a risky edit) and rarely delete them. In the repos den sessions ran
//! in, a branch is removed by `den branch --clean` only when:
//!
//! - an agent made it: its reflog starts with its creation, and that moment
//!   falls inside a den session that ran in the repo (clones and branches made
//!   outside sessions are never touched; there is no --any)
//! - nothing would be lost: every commit on it is also on a remote branch or
//!   on the default branch (squash/rebase merges are not recognised: those
//!   branches stay)
//! - it is idle longer than `branch.expire`, not checked out in any worktree,
//!   and not named like the default branch
//!
//! Each removal is logged (name, commit, upstream) in den_home/branches.jsonl
//! so `den branch --restore <name>` can bring it back. `den gc` only cleans
//! branches when `branch.clean = true` (off by default: names mean something
//! to people).

use super::worktree::{Repo, git, repos, tilde, window};
use crate::util::{append_jsonl, canon, den_home, expand_tilde, human_dur, now, parse_duration, read_jsonl};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// every commit is on a remote or the default branch
    Safe(String),
    CheckedOut(PathBuf),
    Default,
    /// commits that exist only here
    Unique(usize),
}

impl State {
    fn label(&self) -> String {
        match self {
            State::Safe(w) => w.clone(),
            State::CheckedOut(_) => "checked out".into(),
            State::Default => "default branch".into(),
            State::Unique(n) => format!("{n} commit(s) only here"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Branch {
    pub repo: PathBuf,
    pub common: PathBuf,
    pub name: String,
    pub sha: String,
    pub upstream: Option<String>,
    pub state: State,
    /// den session that made it; None = someone else / unknown
    pub origin: Option<String>,
    pub idle: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Removed {
    pub time: f64,
    /// git common dir of the repo
    pub repo: String,
    pub branch: String,
    pub sha: String,
    #[serde(default)]
    pub upstream: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
}

fn log_path() -> PathBuf {
    den_home().join("branches.jsonl")
}

/// (creation time, last update) from the branch reflog. Creation is only
/// known if the first entry has an all-zero old value (a pruned reflog
/// starts later and proves nothing).
fn reflog_times(common: &Path, name: &str) -> (Option<f64>, Option<f64>) {
    let Ok(s) = std::fs::read_to_string(common.join("logs/refs/heads").join(name)) else { return (None, None) };
    let ts = |l: &str| -> Option<f64> {
        let head = l.split('\t').next()?;
        let mut it = head.rsplitn(3, ' ');
        let _tz = it.next()?;
        it.next()?.parse().ok()
    };
    let mut lines = s.lines().filter(|l| !l.is_empty());
    let first = lines.clone().next();
    let created = first.filter(|l| l.split(' ').next().is_some_and(|o| o.bytes().all(|b| b == b'0'))).and_then(ts);
    let last = lines.next_back().or(first).and_then(ts);
    (created, last)
}

/// The default branch as a ref to compare with: origin/HEAD, else a local
/// main/master. Returns (ref, short name).
fn default_branch(dir: &Path) -> Option<(String, String)> {
    if let Some(r) = git(dir, &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"]) {
        let r = r.trim().to_string();
        let short = r.split_once('/').map_or(r.clone(), |x| x.1.to_string());
        return Some((r, short));
    }
    ["main", "master"]
        .iter()
        .find(|b| git(dir, &["rev-parse", "-q", "--verify", &format!("refs/heads/{b}")]).is_some())
        .map(|b| (format!("refs/heads/{b}"), b.to_string()))
}

fn checked_out(dir: &Path) -> Vec<(String, PathBuf)> {
    let Some(l) = git(dir, &["worktree", "list", "--porcelain"]) else { return vec![] };
    let mut out = vec![];
    for block in l.split("\n\n") {
        let mut path = None;
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(p));
            } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
                out.push((b.to_string(), path.clone().unwrap_or_default()));
            }
        }
    }
    out
}

fn inspect(repo: &Repo) -> Vec<Branch> {
    let fmt = "%(refname:short)%00%(objectname)%00%(committerdate:unix)%00%(upstream:short)";
    let Some(list) = git(&repo.dir, &["for-each-ref", "refs/heads", &format!("--format={fmt}")]) else { return vec![] };
    let default = default_branch(&repo.dir);
    let co = checked_out(&repo.dir);
    let mut out = vec![];
    for l in list.lines() {
        let f: Vec<&str> = l.split('\0').collect();
        if f.len() < 4 {
            continue;
        }
        let (name, sha) = (f[0].to_string(), f[1].to_string());
        let cdate: f64 = f[2].parse().unwrap_or(0.0);
        let upstream = (!f[3].is_empty()).then(|| f[3].to_string());
        let (created, last) = reflog_times(&repo.common, &name);
        let origin = created
            .and_then(|b| {
                repo.sessions.iter().find(|s| {
                    // reflog times are whole seconds
                    let (a, z) = window(s);
                    a.floor() <= b && b <= z
                })
            })
            .map(|s| s.meta.id.clone());
        let state = if let Some((_, p)) = co.iter().find(|(b, _)| *b == name) {
            State::CheckedOut(p.clone())
        } else if default.as_ref().is_some_and(|(_, d)| *d == name) {
            State::Default
        } else {
            let mut args = vec!["rev-list", "--count", sha.as_str(), "--not", "--remotes"];
            if let Some((d, _)) = &default {
                args.push(d);
            }
            match git(&repo.dir, &args).and_then(|n| n.trim().parse::<usize>().ok()) {
                Some(0) => {
                    let merged = default
                        .as_ref()
                        .is_some_and(|(d, _)| git(&repo.dir, &["merge-base", "--is-ancestor", &sha, d]).is_some());
                    State::Safe(match &default {
                        Some((d, _)) if merged => format!("merged into {d}"),
                        _ => "on a remote branch".into(),
                    })
                }
                Some(n) => State::Unique(n),
                None => State::Unique(0),
            }
        };
        let idle = now() - last.unwrap_or(cdate).max(cdate);
        out.push(Branch { repo: repo.dir.clone(), common: repo.common.clone(), name, sha, upstream, state, origin, idle });
    }
    out
}

fn common_dir(dir: &Path) -> Option<PathBuf> {
    git(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).map(|c| canon(Path::new(c.trim())))
}

pub fn list(repo: Option<&Path>) -> Vec<Branch> {
    let extra: Vec<PathBuf> = repo.map(|r| vec![r.to_path_buf()]).unwrap_or_default();
    let want = repo.and_then(common_dir);
    repos(&extra)
        .iter()
        .filter(|r| want.as_ref().is_none_or(|w| *w == r.common))
        .flat_map(inspect)
        .collect()
}

/// Why `clean` keeps `b`; None = it goes.
fn keep_reason(b: &Branch, older: f64) -> Option<String> {
    if !matches!(b.state, State::Safe(_)) {
        return Some(b.state.label());
    }
    if b.origin.is_none() {
        return Some("not made by an agent".into());
    }
    if b.idle < older {
        return Some(format!("active {} ago", human_dur(b.idle)));
    }
    None
}

/// Remove the safe ones. Returns the number removed (or that would be).
pub fn clean(older: f64, repo: Option<&Path>, dry_run: bool, verbose: bool) -> Result<usize> {
    let mut n = 0;
    for b in list(repo) {
        if let Some(why) = keep_reason(&b, older) {
            if verbose && b.origin.is_some() {
                println!("keep    {}  {}  {why}", b.name, tilde(&b.repo));
            }
            continue;
        }
        if dry_run {
            println!("would delete  {}  {}  ({})", b.name, tilde(&b.repo), b.state.label());
            n += 1;
            continue;
        }
        // delete only if it still points where we checked it
        let r = format!("refs/heads/{}", b.name);
        if git(&b.repo, &["update-ref", "-d", &r, &b.sha]).is_none() {
            eprintln!("den: branch {} in {} moved; left as is", b.name, b.repo.display());
            continue;
        }
        let _ = git(&b.repo, &["config", "--remove-section", &format!("branch.{}", b.name)]);
        let _ = std::fs::create_dir_all(den_home());
        append_jsonl(
            &log_path(),
            &Removed {
                time: now(),
                repo: b.common.display().to_string(),
                branch: b.name.clone(),
                sha: b.sha.clone(),
                upstream: b.upstream.clone(),
                origin: b.origin.clone(),
            },
        )?;
        n += 1;
        if verbose {
            println!("deleted {}  {}  at {}", b.name, tilde(&b.repo), &b.sha[..b.sha.len().min(10)]);
        }
    }
    Ok(n)
}

/// Bring a deleted branch back in the repo at `dir`.
pub fn restore(name: &str, dir: &Path) -> Result<()> {
    let Some(common) = common_dir(dir) else { bail!("{} is not in a git repo", dir.display()) };
    let log: Vec<Removed> = read_jsonl(&log_path());
    let Some(e) = log.iter().rev().find(|e| e.branch == name && canon(Path::new(&e.repo)) == common) else {
        bail!("den did not delete a branch {name} in this repo");
    };
    if git(dir, &["rev-parse", "-q", "--verify", &format!("refs/heads/{name}")]).is_some() {
        bail!("branch {name} exists already");
    }
    if git(dir, &["branch", name, &e.sha]).is_none() {
        bail!("git branch {name} {} failed (commit gone?)", e.sha);
    }
    if let Some(u) = &e.upstream {
        let _ = git(dir, &["branch", &format!("--set-upstream-to={u}"), name]);
    }
    println!("restored {name} at {}", &e.sha[..e.sha.len().min(10)]);
    Ok(())
}

/// `den branch [--clean|--dry-run|--restore NAME]`
pub fn report(clean_: bool, dry_run: bool, older: Option<String>, repo: Option<String>, restore_: Option<String>) -> Result<()> {
    let cfg = crate::config::load(None)?;
    let older = parse_duration(older.as_deref().unwrap_or(&cfg.branch.expire))?;
    let repo = repo.map(|r| canon(&expand_tilde(&r)));
    if let Some(name) = restore_ {
        let dir = repo.clone().unwrap_or(std::env::current_dir()?);
        return restore(&name, &dir);
    }
    if clean_ || dry_run {
        let n = clean(older, repo.as_deref(), dry_run, true)?;
        println!("{} {n} branch(es)", if dry_run { "would delete" } else { "deleted" });
        if n > 0 && !dry_run {
            println!("bring one back: den branch --restore <name>");
        }
        return Ok(());
    }
    let bs = list(repo.as_deref());
    if bs.is_empty() {
        println!("no branches in the repos den sessions ran in");
        return Ok(());
    }
    println!("{:<8} {:>6}  {:<36} {:<48} REPO", "CLEAN?", "IDLE", "BRANCH", "STATE / MADE BY");
    for b in &bs {
        let verdict = if keep_reason(b, older).is_none() { "yes" } else { "no" };
        let st = format!("{} · {}", b.state.label(), b.origin.as_deref().unwrap_or("-"));
        println!("{:<8} {:>6}  {:<36} {:<48} {}", verdict, human_dur(b.idle), b.name, st, tilde(&b.repo));
    }
    println!("\ndelete the \"yes\" ones: den branch --clean   (idle > {}; --older, --dry-run)", cfg.branch.expire);
    Ok(())
}
