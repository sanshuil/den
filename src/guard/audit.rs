//! The delete log: every decision the guard (shim, hook, shell attach)
//! made in a session, one JSON line each in <session>/deletes.log.

use crate::session::Session;
use crate::util::{append_jsonl, read_jsonl};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteLog {
    pub time: f64,
    pub cmd: String,
    pub targets: Vec<String>,
    pub class: String,
    pub action: String,
    pub result: String,
}

pub fn record(session_dir: &Path, e: &DeleteLog) {
    let _ = append_jsonl(&session_dir.join("deletes.log"), e);
}

pub fn entries(s: &Session) -> Vec<DeleteLog> {
    read_jsonl(&s.dir.join("deletes.log"))
}

/// Decisions that stopped a delete.
pub fn blocked(s: &Session) -> usize {
    entries(s)
        .iter()
        .filter(|l| matches!(l.result.as_str(), "deny" | "confirm_refused" | "hook_deny"))
        .count()
}
