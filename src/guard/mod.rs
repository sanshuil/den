//! File guard: decides what happens to a delete and keeps the record.
//!
//! - classify: own_tmp / created / existing / outside / protected → action
//! - shim: rm, rmdir, unlink, git clean (and mktemp) via PATH; fail closed
//! - analyze, lex, inline: the hook's static check of shell commands for
//!   deletes the shim can't see
//! - remember: "don't ask again" answers of the delete dialog
//! - leftover: carry out blocked deletes later, when the user says so
//! - audit: deletes.log
//!
//! Uses: session, recovery. Used by: agent.

pub mod analyze;
pub mod audit;
pub mod classify;
pub mod inline;
pub mod leftover;
pub mod lex;
pub mod remember;
pub mod shim;

use crate::config::Action;
use crate::util::resolve;
use anyhow::Result;
use classify::Ctx;
use std::path::{Path, PathBuf};

/// `den check-delete`: what would the guard do with these paths (JSON).
pub fn check_delete(paths: Vec<String>) -> Result<i32> {
    let ctx = Ctx::from_env()?;
    let abs: Vec<PathBuf> = paths
        .iter()
        .map(|p| resolve(Path::new(p), &ctx.cwd))
        .filter(|p| std::fs::symlink_metadata(p).is_ok())
        .collect();
    let scan = ctx.scan(&abs, true);
    let action = if abs.is_empty() { Action::Allow } else { scan.action };
    let v = serde_json::json!({
        "action": action.as_str(),
        "class": scan.worst.as_str(),
        "count": scan.count,
        "bytes": scan.bytes,
        "session": ctx.session,
        "paths": abs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
    });
    println!("{v}");
    Ok(if action == Action::Allow { 0 } else { 2 })
}
