use crate::util::{now, sessions_dir};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    pub name: String,
    pub cmd: Vec<String>,
    pub cwd: String,
    pub pid: u32,
    pub start: f64,
    pub end: Option<f64>,
    pub exit_code: Option<i32>,
}

impl Meta {
    pub fn running(&self) -> bool {
        self.end.is_none() && crate::util::pid_alive(self.pid)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashEntry {
    pub orig: String,
    pub trashed: String,
    pub time: f64,
    pub cmd: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteLog {
    pub time: f64,
    pub cmd: String,
    pub targets: Vec<String>,
    pub class: String,
    pub action: String,
    pub result: String,
}

pub struct Session {
    pub dir: PathBuf,
    pub meta: Meta,
}

impl Session {
    pub fn load(dir: &Path) -> Result<Session> {
        let s = std::fs::read_to_string(dir.join("meta.json"))
            .with_context(|| format!("read {}/meta.json", dir.display()))?;
        Ok(Session {
            dir: dir.to_path_buf(),
            meta: serde_json::from_str(&s)?,
        })
    }

    pub fn save(&self) -> Result<()> {
        let tmp = self.dir.join("meta.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.meta)?)?;
        std::fs::rename(tmp, self.dir.join("meta.json"))?;
        Ok(())
    }

    pub fn tmp(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    pub fn trash_entries(&self) -> Vec<TrashEntry> {
        read_jsonl(&self.dir.join("trash.jsonl"))
    }

    pub fn delete_logs(&self) -> Vec<DeleteLog> {
        read_jsonl(&self.dir.join("deletes.log"))
    }

    pub fn created(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("created.txt"))
            .map(|s| s.lines().map(String::from).filter(|l| !l.is_empty()).collect())
            .unwrap_or_default()
    }
}

pub fn read_jsonl<T: for<'de> Deserialize<'de>>(p: &Path) -> Vec<T> {
    std::fs::read_to_string(p)
        .map(|s| {
            s.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

pub fn append_jsonl<T: Serialize>(p: &Path, v: &T) -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
        .with_context(|| format!("open {}", p.display()))?;
    let mut line = serde_json::to_vec(v)?;
    line.push(b'\n');
    f.write_all(&line)?;
    Ok(())
}

fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(24)
        .collect();
    if s.is_empty() { "session".into() } else { s }
}

pub fn create(name: &str, cmd: &[String], cwd: &Path) -> Result<Session> {
    let root = sessions_dir();
    std::fs::create_dir_all(&root)?;
    let start = now();
    let stamp = crate::util::local_time(start, true);
    let name = sanitize(name);
    for attempt in 0..16u32 {
        let rnd = (std::process::id() as u64)
            .wrapping_mul(2654435761)
            .wrapping_add((start.fract() * 1e9) as u64)
            .wrapping_add(attempt as u64 * 7919);
        let id = format!("{stamp}-{name}-{:04x}", rnd & 0xffff);
        let dir = root.join(&id);
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                std::fs::create_dir(dir.join("tmp"))?;
                let s = Session {
                    dir,
                    meta: Meta {
                        id,
                        name: name.clone(),
                        cmd: cmd.to_vec(),
                        cwd: cwd.display().to_string(),
                        pid: std::process::id(),
                        start,
                        end: None,
                        exit_code: None,
                    },
                };
                s.save()?;
                return Ok(s);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("could not allocate session id")
}

pub fn all() -> Vec<Session> {
    let mut v: Vec<Session> = std::fs::read_dir(sessions_dir())
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir())
                .filter_map(|e| Session::load(&e.path()).ok())
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.meta.start.total_cmp(&b.meta.start));
    v
}

pub fn find(q: &str) -> Result<Session> {
    let all = all();
    if q == "last" {
        return all.into_iter().last().context("no sessions");
    }
    let hits: Vec<Session> = all
        .into_iter()
        .filter(|s| s.meta.id == q || s.meta.id.starts_with(q) || s.meta.id.ends_with(q))
        .collect();
    match hits.len() {
        0 => bail!("no session matches {q:?}"),
        1 => Ok(hits.into_iter().next().unwrap()),
        n => bail!("{n} sessions match {q:?}, be more specific"),
    }
}
