//! Claude Code's own temp area: /tmp/claude-<uid>/<project-slug>/<session-id>/
//! (background task output etc.). Claude never cleans it up.
//!
//! den attributes those dirs to sessions (by Claude's session_id), shows them
//! in `den show`, and `den gc` removes per-session dirs that have been idle
//! longer than claude_tmp.expire. Loose files at the root and Claude's
//! internal files (cache-break-state-*, fswatch-probe-*, bash-edit-diff/) are
//! only reported, never deleted.

use crate::util::{dir_size, human_dur, human_size, now, parse_duration};
use anyhow::{Result, bail};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub fn root() -> PathBuf {
    if let Ok(r) = std::env::var("DEN_CLAUDE_TMP") {
        return PathBuf::from(r);
    }
    let uid = unsafe { libc::getuid() };
    let p = PathBuf::from(format!("/tmp/claude-{uid}"));
    p.canonicalize().unwrap_or(p)
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() }
        })
}

/// Root must be a real dir owned by us; otherwise do nothing.
fn safe_root() -> Option<PathBuf> {
    let r = root();
    let md = std::fs::symlink_metadata(&r).ok()?;
    (md.is_dir() && md.uid() == unsafe { libc::getuid() }).then_some(r)
}

pub struct SessDir {
    pub path: PathBuf,
    pub sid: String,
    pub project_slug: String,
    pub bytes: u64,
    /// newest mtime of anything inside
    pub last: f64,
}

fn newest_mtime(p: &Path) -> f64 {
    walkdir::WalkDir::new(p)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter_map(|m| m.modified().ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .fold(0.0, f64::max)
}

pub fn session_dirs() -> Vec<SessDir> {
    let Some(r) = safe_root() else { return vec![] };
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(&r) else { return out };
    for slug in rd.flatten() {
        let Ok(ft) = slug.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let Ok(inner) = std::fs::read_dir(slug.path()) else { continue };
        for e in inner.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !is_uuid(&name) || !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            out.push(SessDir {
                bytes: dir_size(&p),
                last: newest_mtime(&p),
                sid: name,
                project_slug: slug.file_name().to_string_lossy().into_owned(),
                path: p,
            });
        }
    }
    out
}

pub fn find(sid: &str) -> Option<SessDir> {
    session_dirs().into_iter().find(|d| d.sid == sid)
}

/// Items at the root that aren't project dirs (loose files, Claude internals).
pub fn loose() -> Vec<(PathBuf, u64, f64)> {
    let Some(r) = safe_root() else { return vec![] };
    let mut out = vec![];
    for e in std::fs::read_dir(&r).into_iter().flatten().flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        // project slug dirs start with '-' (path with '/' → '-')
        if is_dir && name.starts_with('-') {
            continue;
        }
        let bytes = if is_dir { dir_size(&p) } else { e.metadata().map(|m| m.len()).unwrap_or(0) };
        out.push((p.clone(), bytes, newest_mtime(&p)));
    }
    out.sort_by_key(|x| std::cmp::Reverse(x.1));
    out
}

fn live_sids() -> std::collections::HashSet<String> {
    crate::session::all()
        .into_iter()
        .filter(|s| s.meta.running())
        .filter_map(|s| s.meta.agent_session)
        .collect()
}

/// Remove idle per-session dirs. Returns (count, bytes).
pub fn gc(expire: f64, dry: bool) -> Result<(usize, u64, Vec<SessDir>)> {
    let live = live_sids();
    let mut n = 0;
    let mut freed = 0;
    let mut removed = vec![];
    for d in session_dirs() {
        if live.contains(&d.sid) || now() - d.last <= expire {
            continue;
        }
        // last sanity check: <root>/<slug>/<uuid>, not a symlink
        let ok = d.path.parent().and_then(|p| p.parent()) == safe_root().as_deref()
            && std::fs::symlink_metadata(&d.path).is_ok_and(|m| m.is_dir());
        if !ok {
            continue;
        }
        if !dry {
            std::fs::remove_dir_all(&d.path)?;
            if let Some(slug) = d.path.parent() {
                let _ = std::fs::remove_dir(slug); // only if now empty
            }
        }
        n += 1;
        freed += d.bytes;
        removed.push(d);
    }
    Ok((n, freed, removed))
}

pub fn report(clean: bool, older: Option<String>, dry: bool) -> Result<()> {
    let cfg = crate::config::load(None)?;
    let expire = parse_duration(older.as_deref().unwrap_or(&cfg.claude_tmp.expire))?;
    let r = root();
    if safe_root().is_none() {
        if r.exists() {
            bail!("{} is not a directory owned by you, leaving it alone", r.display());
        }
        println!("{} does not exist", r.display());
        return Ok(());
    }
    let dirs = session_dirs();
    let live = live_sids();
    let total: u64 = dirs.iter().map(|d| d.bytes).sum();
    let stale: Vec<&SessDir> = dirs.iter().filter(|d| !live.contains(&d.sid) && now() - d.last > expire).collect();
    println!("{}  ({} total)", r.display(), human_size(dir_size(&r)));
    println!(
        "  session dirs: {} ({}), idle > {}: {} ({})",
        dirs.len(),
        human_size(total),
        human_dur(expire),
        stale.len(),
        human_size(stale.iter().map(|d| d.bytes).sum())
    );
    let mut by_proj: std::collections::BTreeMap<&str, (usize, u64)> = Default::default();
    for d in &dirs {
        let e = by_proj.entry(&d.project_slug).or_default();
        e.0 += 1;
        e.1 += d.bytes;
    }
    let mut v: Vec<_> = by_proj.into_iter().collect();
    v.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(b.1.0.cmp(&a.1.0)));
    for (slug, (n, b)) in v.iter().take(10) {
        println!("    {:>3} × {:>7}  {slug}", n, human_size(*b));
    }
    let l = loose();
    if !l.is_empty() {
        println!("  other items at root (not touched by den): {}", l.len());
        for (p, b, t) in l.iter().take(12) {
            println!(
                "    {:>7}  {:>5} ago  {}",
                human_size(*b),
                human_dur(now() - t),
                p.file_name().unwrap_or_default().to_string_lossy()
            );
        }
    }
    if clean || dry {
        let (n, freed, _) = gc(expire, dry)?;
        println!(
            "{} {n} idle session dir(s), {}",
            if dry { "would remove" } else { "removed" },
            human_size(freed)
        );
    } else if !stale.is_empty() {
        println!("clean them: den claude-tmp --clean   (preview: --dry-run)");
    }
    Ok(())
}
