//! "Remember" answers of the delete dialog, one JSON line each in
//! <session>/grants.jsonl.
//!
//! Only bulk deletes of files the session itself created can be remembered;
//! the caller checks that on every delete, so a grant never covers a file that
//! existed before the session. It names a directory and covers its direct
//! children only. It ends with the reply, after 30 minutes, or with the
//! session, whichever the user picked.
//!
//! The end of a reply is seen as the next UserPromptSubmit hook, which writes
//! a new turn id; without that hook "this reply" is not offered.

use crate::util::{append_jsonl, now, read_jsonl};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MINUTES: u64 = 30;
/// More parent dirs than this in one delete: too much to agree to at once.
const MAX_DIRS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Span {
    Reply,
    Minutes,
    Session,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Grant {
    pub time: f64,
    pub dir: String,
    #[serde(default)]
    pub until: Option<f64>,
    #[serde(default)]
    pub turn: Option<String>,
}

impl Grant {
    fn active(&self, turn: Option<&str>) -> bool {
        self.until.is_none_or(|u| now() < u) && self.turn.as_deref().is_none_or(|t| Some(t) == turn)
    }

    pub fn span(&self) -> String {
        match (&self.turn, self.until) {
            (Some(_), _) => "this reply".into(),
            (_, Some(u)) => format!("until {}", crate::util::local_time(u, false)),
            _ => "whole session".into(),
        }
    }
}

fn path(session_dir: &Path) -> PathBuf {
    session_dir.join("grants.jsonl")
}

pub fn turn(session_dir: &Path) -> Option<String> {
    std::fs::read_to_string(session_dir.join("turn")).ok().filter(|t| !t.is_empty())
}

/// The user sent a message: a new reply starts.
pub fn new_turn(session_dir: &Path) -> Result<()> {
    Ok(std::fs::write(session_dir.join("turn"), format!("{:.6}", now()))?)
}

/// The dirs a "remember" for these targets would cover; None = don't offer it.
pub fn dirs(targets: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = vec![];
    for t in targets {
        let d = t.parent()?.to_path_buf();
        if !out.contains(&d) {
            out.push(d);
        }
    }
    (!out.is_empty() && out.len() <= MAX_DIRS).then_some(out)
}

pub fn add(session_dir: &Path, dirs: &[PathBuf], span: Span) -> Result<()> {
    let turn = if span == Span::Reply { turn(session_dir) } else { None };
    if span == Span::Reply && turn.is_none() {
        return Ok(()); // nothing would end it
    }
    let until = (span == Span::Minutes).then(|| now() + MINUTES as f64 * 60.0);
    for d in dirs {
        let g = Grant { time: now(), dir: d.display().to_string(), until, turn: turn.clone() };
        append_jsonl(&path(session_dir), &g)?;
    }
    Ok(())
}

/// Grants still in force.
pub fn active(session_dir: &Path) -> Vec<Grant> {
    let turn = turn(session_dir);
    read_jsonl::<Grant>(&path(session_dir)).into_iter().filter(|g| g.active(turn.as_deref())).collect()
}

/// Is every target a direct child of a remembered dir?
pub fn covers(session_dir: &Path, targets: &[PathBuf]) -> bool {
    let gs = active(session_dir);
    !targets.is_empty()
        && targets.iter().all(|t| t.parent().is_some_and(|p| gs.iter().any(|g| Path::new(&g.dir) == p)))
}

/// Drop all grants; returns how many were in force.
pub fn clear(session_dir: &Path) -> Result<usize> {
    let n = active(session_dir).len();
    match std::fs::remove_file(path(session_dir)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(n),
    }
}

/// `den forget <id>`
pub fn forget(q: &str) -> Result<()> {
    let s = crate::session::find(q)?;
    println!("forgot {} remembered delete answer(s) of {}", clear(&s.dir)?, s.meta.id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_expire_and_cover_direct_children_only() {
        let d = tempfile::tempdir().unwrap();
        let sd = d.path();
        let t = |s: &str| vec![PathBuf::from(s)];
        // no hook, no turn id: a reply grant would never end, so none is made
        add(sd, &t("/p/a"), Span::Reply).unwrap();
        assert!(!covers(sd, &t("/p/a/x")));

        new_turn(sd).unwrap();
        add(sd, &t("/p/a"), Span::Reply).unwrap();
        assert!(covers(sd, &t("/p/a/x")));
        assert!(!covers(sd, &t("/p/a")) && !covers(sd, &t("/p/a/x/y")) && !covers(sd, &t("/p/ab/x")));
        assert!(!covers(sd, &["/p/a/x".into(), "/p/b/x".into()]));
        std::thread::sleep(std::time::Duration::from_millis(2));
        new_turn(sd).unwrap();
        assert!(!covers(sd, &t("/p/a/x")));

        add(sd, &t("/p/m"), Span::Minutes).unwrap();
        assert!(covers(sd, &t("/p/m/x")));
        let old = Grant { time: 0.0, dir: "/p/old".into(), until: Some(now() - 1.0), turn: None };
        append_jsonl(&path(sd), &old).unwrap();
        assert!(!covers(sd, &t("/p/old/x")));

        assert_eq!(clear(sd).unwrap(), 1);
        assert!(!covers(sd, &t("/p/m/x")));
    }
}
