//! `den restore`: put files back from a session's trash or snapshot.

use super::trash::{self, TrashEntry};
use crate::session;
use crate::util::*;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub fn from_trash(path: Option<String>, session_q: Option<String>, all: bool, force: bool) -> Result<()> {
    let mut entries: Vec<(TrashEntry, PathBuf)> = Vec::new();
    if let Some(q) = &session_q {
        let s = session::find(q)?;
        for e in trash::entries(&s) {
            entries.push((e, s.dir.clone()));
        }
    } else {
        for s in session::all() {
            for e in trash::entries(&s) {
                entries.push((e, s.dir.clone()));
            }
        }
    }
    entries.sort_by(|a, b| b.0.time.total_cmp(&a.0.time));
    let picked: Vec<TrashEntry> = if all && session_q.is_some() {
        entries.into_iter().map(|e| e.0).collect()
    } else if let Some(p) = path {
        let abs = resolve(Path::new(&p), &canon(&std::env::current_dir()?));
        let abs_s = abs.display().to_string();
        let hit = entries
            .into_iter()
            .find(|(e, _)| e.orig == abs_s || e.orig == p)
            .with_context(|| format!("{p} not found in any session trash"))?;
        vec![hit.0]
    } else {
        bail!("usage: den restore <path> | den restore --session <id> --all");
    };
    let mut done = std::collections::HashSet::new();
    for e in picked {
        if !done.insert(e.orig.clone()) {
            continue;
        }
        let src = PathBuf::from(&e.trashed);
        let dst = PathBuf::from(&e.orig);
        if std::fs::symlink_metadata(&src).is_err() {
            eprintln!("missing in trash (already restored?): {}", e.orig);
            continue;
        }
        if std::fs::symlink_metadata(&dst).is_ok() {
            if !force {
                eprintln!("exists, skipped (use --force): {}", e.orig);
                continue;
            }
            let backup = PathBuf::from(format!("{}.den-replaced", e.orig));
            std::fs::rename(&dst, &backup)?;
            eprintln!("moved existing {} → {}", e.orig, backup.display());
        }
        if let Some(par) = dst.parent() {
            std::fs::create_dir_all(par)?;
        }
        std::fs::rename(&src, &dst).with_context(|| format!("restore {}", e.orig))?;
        println!("restored {}", e.orig);
    }
    Ok(())
}

/// Put back a file as it was when a session started (from its snapshot).
/// Newest session that has a copy wins unless --session names one.
pub fn from_snapshot(path: Option<String>, session_q: Option<String>, force: bool) -> Result<()> {
    let p = path.context("usage: den restore --snapshot <path> [--session <id>] [--force]")?;
    let abs = resolve(Path::new(&p), &canon(&std::env::current_dir()?));
    let sessions = match &session_q {
        Some(q) => vec![session::find(q)?],
        None => session::all(),
    };
    let (s, src) = sessions
        .into_iter()
        .rev()
        .find_map(|s| {
            let c = super::snapshot::copy_of(&s.dir, &canon(Path::new(&s.meta.cwd)), &abs)?;
            Some((s, c))
        })
        .with_context(|| format!("{p} is in no session snapshot (clean tracked files are not copied: use git)"))?;
    if std::fs::symlink_metadata(&abs).is_ok() {
        if !force {
            bail!("{} exists; use --force (the current file is kept as {}.den-replaced)", abs.display(), abs.display());
        }
        let backup = PathBuf::from(format!("{}.den-replaced", abs.display()));
        std::fs::rename(&abs, &backup)?;
        eprintln!("moved existing {} → {}", abs.display(), backup.display());
    }
    super::snapshot::copy_out(&src, &abs).with_context(|| format!("restore {}", abs.display()))?;
    println!(
        "restored {} as of {} (session {})",
        abs.display(),
        local_time(s.meta.start, false),
        s.meta.id
    );
    Ok(())
}
