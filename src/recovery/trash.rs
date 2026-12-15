//! The session trash: deletes the guard turns into moves to
//! <session>/trash/abs/<original path>, listed in trash.jsonl.

use crate::session::Session;
use crate::util::{append_jsonl, now, read_jsonl};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashEntry {
    pub orig: String,
    pub trashed: String,
    pub time: f64,
    pub cmd: String,
}

pub fn entries(s: &Session) -> Vec<TrashEntry> {
    read_jsonl(&s.dir.join("trash.jsonl"))
}

/// Move `p` into the session trash and record it.
pub fn put(session_dir: &Path, p: &Path, cmd: &str) -> Result<PathBuf> {
    let rel = p.strip_prefix("/").unwrap_or(p);
    let mut dest = session_dir.join("trash/abs").join(rel);
    if std::fs::symlink_metadata(&dest).is_ok() {
        let mut n = 1;
        loop {
            let mut name = dest.file_name().unwrap_or_default().to_os_string();
            name.push(format!(".den{n}"));
            let cand = dest.with_file_name(name);
            if std::fs::symlink_metadata(&cand).is_err() {
                dest = cand;
                break;
            }
            n += 1;
        }
    }
    std::fs::create_dir_all(dest.parent().unwrap())?;
    if let Err(e) = std::fs::rename(p, &dest) {
        if e.raw_os_error() != Some(libc::EXDEV) {
            return Err(e.into());
        }
        let st = Command::new("/bin/cp")
            .arg("-RPp")
            .arg(p)
            .arg(&dest)
            .status()?;
        if !st.success() {
            bail!("copy to trash failed");
        }
        if std::fs::symlink_metadata(p)?.is_dir() {
            std::fs::remove_dir_all(p)?;
        } else {
            std::fs::remove_file(p)?;
        }
    }
    append_jsonl(
        &session_dir.join("trash.jsonl"),
        &TrashEntry {
            orig: p.display().to_string(),
            trashed: dest.display().to_string(),
            time: now(),
            cmd: cmd.into(),
        },
    )?;
    Ok(dest)
}
