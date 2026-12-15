//! Wiring den into agents, and the CLI on top: `den run` / `den env`,
//! Claude Code hooks, shell attach, setup (`den init`, `den doctor`) and the
//! reports (`den ls`, `den show`).
//!
//! Uses every other layer; nothing uses it.

pub mod attach;
pub mod hook;
pub mod report;
pub mod run;
pub mod setup;

use crate::session::{self, Session};
use anyhow::Result;
use std::path::Path;

/// A new session with its start-of-session snapshot.
pub fn open_session(
    name: &str,
    cmd: &[String],
    cwd: &Path,
    source: &str,
    agent_session: Option<&str>,
    pid: u32,
) -> Result<Session> {
    let s = session::create_with(name, cmd, cwd, source, agent_session, pid)?;
    let cfg = crate::config::load(Some(cwd)).unwrap_or_default();
    crate::recovery::snapshot::take(&s.dir, cwd, &cfg);
    Ok(s)
}
