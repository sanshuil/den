//! Removing sessions: by hand (`den clean`) or when idle (`den gc`).

use super::{Session, branch, claudetmp, worktree};
use crate::config;
use crate::util::*;
use anyhow::{Context, Result, bail};

fn remove_session(s: &Session) -> Result<u64> {
    let size = s.purge_tmp()? + dir_size(&s.dir);
    std::fs::remove_dir_all(&s.dir).with_context(|| format!("remove {}", s.dir.display()))?;
    Ok(size)
}

/// The sessions a `den clean` command line names (running ones included).
pub fn select(id: Option<String>, older: Option<String>, ended: bool) -> Result<Vec<Session>> {
    Ok(if let Some(q) = id {
        vec![super::find(&q)?]
    } else if let Some(o) = older {
        let secs = parse_duration(&o)?;
        super::all()
            .into_iter()
            .filter(|s| now() - s.meta.start > secs)
            .collect()
    } else if ended {
        super::all()
    } else {
        bail!("usage: den clean <id> | --older 3d | --ended  [--blocked [--refused] [--dry-run]]");
    })
}

pub fn clean(id: Option<String>, older: Option<String>, ended: bool) -> Result<()> {
    let targets = select(id, older, ended)?;
    let (mut n, mut freed) = (0, 0u64);
    for s in targets {
        if s.meta.running() {
            eprintln!("skip running session {}", s.meta.id);
            continue;
        }
        let t = crate::util::read_jsonl::<serde_json::Value>(&s.dir.join("trash.jsonl")).len();
        if t > 0 {
            eprintln!("note: {} had {t} trashed item(s), now gone", s.meta.id);
        }
        freed += remove_session(&s)?;
        n += 1;
    }
    println!("removed {n} session(s), freed {}", human_size(freed));
    Ok(())
}

pub fn gc(verbose: bool) -> Result<()> {
    let cfg = config::load(None)?;
    let tmp_secs = parse_duration(&cfg.tmp.expire)?;
    let all_secs = parse_duration(&cfg.session.expire)?;
    let (mut n, mut nt, mut freed) = (0, 0, 0u64);
    for s in super::all() {
        if s.meta.running() {
            continue;
        }
        // two stages: scratch files go first, the record (trash, snapshot,
        // logs) stays restorable for session.expire
        let idle = now() - s.last_active();
        if idle > all_secs {
            freed += remove_session(&s)?;
            n += 1;
        } else if idle > tmp_secs && s.tmp().is_dir() {
            freed += s.purge_tmp()?;
            nt += 1;
        }
    }
    if verbose {
        println!(
            "gc: removed {n} session(s) idle > {} and the tmp dir of {nt} idle > {}, freed {}",
            cfg.session.expire,
            cfg.tmp.expire,
            human_size(freed)
        );
    }
    // The Claude tmp sweep walks every session dir. `den gc` always does it;
    // the implicit gc on session start/end at most once an hour.
    let stamp = den_home().join("claude-gc.stamp");
    let recent = std::fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|d| d.as_secs() < 3600);
    if (cfg.claude_tmp.clean || cfg.worktree.clean || cfg.branch.clean) && (verbose || !recent) {
        let _ = std::fs::create_dir_all(den_home()).and_then(|_| std::fs::write(&stamp, ""));
    }
    if cfg.claude_tmp.clean && (verbose || !recent) {
        let w = claudetmp::gc(parse_duration(&cfg.claude_tmp.expire)?, false)?;
        if verbose {
            println!(
                "gc: Claude tmp {} (idle > {}): removed {}",
                claudetmp::root().display(),
                cfg.claude_tmp.expire,
                w.summary()
            );
        }
    }
    // worktrees: one git call per repo, so the same hourly limit
    if cfg.worktree.clean && (verbose || !recent) {
        let o = worktree::Opts {
            older: parse_duration(&cfg.worktree.expire)?,
            any: false,
            branches: false,
            dry_run: false,
            repo: None,
        };
        let (r, p) = worktree::clean(&o, false)?;
        if verbose {
            println!("gc: removed {r} agent worktree(s) idle > {}, pruned {p} missing", cfg.worktree.expire);
        }
    }
    // branches: only when switched on (names mean something to people)
    if cfg.branch.clean && (verbose || !recent) {
        let n = branch::clean(parse_duration(&cfg.branch.expire)?, None, false, false)?;
        if verbose {
            println!("gc: deleted {n} agent branch(es) idle > {} (den branch --restore <name>)", cfg.branch.expire);
        }
    }
    Ok(())
}
