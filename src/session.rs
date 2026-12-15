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
    /// "run" (den run) or the agent whose hooks created it, e.g. "claude"
    #[serde(default = "default_source")]
    pub source: String,
    /// the agent's own session id (Claude Code session_id), if known
    #[serde(default)]
    pub agent_session: Option<String>,
    /// real tmp dir (absent = <session>/tmp, for older sessions)
    #[serde(default)]
    pub tmp: Option<String>,
    /// start time of `pid` as ps reports it; guards against pid reuse
    #[serde(default)]
    pub pid_start: Option<String>,
}

fn default_source() -> String {
    "run".into()
}

impl Meta {
    pub fn running(&self) -> bool {
        self.end.is_none()
            && crate::util::pid_alive(self.pid)
            && match &self.pid_start {
                // same pid, different process: the agent is gone
                Some(t) => crate::util::proc_start(self.pid).as_deref() == Some(t),
                None => true,
            }
    }

    pub fn set_pid(&mut self, pid: u32) {
        self.pid = pid;
        self.pid_start = crate::util::proc_start(pid);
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

    /// The real tmp directory (not the convenience symlink).
    pub fn tmp(&self) -> PathBuf {
        match &self.meta.tmp {
            Some(t) => PathBuf::from(t),
            None => self.dir.join("tmp"),
        }
    }

    /// Heartbeat: the agent just did something in this session.
    pub fn touch(&self) {
        let _ = std::fs::write(self.dir.join("seen"), "");
    }

    /// Last sign of life: start, end, or the latest heartbeat. gc measures
    /// idleness from here, so a session that is in use is never "expired"
    /// just because it started long ago or its recorded pid went stale.
    pub fn last_active(&self) -> f64 {
        let seen = std::fs::metadata(self.dir.join("seen"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64());
        self.meta.start.max(self.meta.end.unwrap_or(0.0)).max(seen)
    }

    /// Make sure the tmp dir exists. It can be gone while the session lives
    /// on: /tmp is wiped at reboot, and gc drops it after tmp.expire.
    pub fn ensure_tmp(&self) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let t = self.tmp();
        if t.is_dir() {
            return Ok(());
        }
        let link = self.dir.join("tmp");
        if t == link || t.starts_with(crate::util::canon(&self.dir)) {
            std::fs::create_dir_all(&link)?;
            return Ok(());
        }
        prepare_tmp_root(t.parent().context("tmp dir has no parent")?)?;
        std::fs::DirBuilder::new().mode(0o700).create(&t)
            .with_context(|| format!("create {}", t.display()))?;
        if std::fs::symlink_metadata(&link).is_err() {
            std::os::unix::fs::symlink(&t, &link)?;
        }
        Ok(())
    }

    /// Remove the scratch tmp dir but keep the session (trash, snapshot,
    /// logs). Returns bytes freed.
    pub fn purge_tmp(&self) -> Result<u64> {
        let t = self.tmp();
        let link = self.dir.join("tmp");
        let inside = t == link || t.starts_with(crate::util::canon(&self.dir));
        // external tmp dir: only ever remove a dir named after this session
        let ours = inside || t.file_name().is_some_and(|n| n.to_string_lossy() == self.meta.id);
        if !ours || !t.is_dir() {
            return Ok(0);
        }
        let size = crate::util::dir_size(&t);
        std::fs::remove_dir_all(&t).with_context(|| format!("remove {}", t.display()))?;
        if !inside {
            let _ = std::fs::remove_file(&link);
        }
        Ok(size)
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
    create_with(name, cmd, cwd, "run", None, std::process::id())
}

pub fn create_with(
    name: &str,
    cmd: &[String],
    cwd: &Path,
    source: &str,
    agent_session: Option<&str>,
    pid: u32,
) -> Result<Session> {
    let root = sessions_dir();
    std::fs::create_dir_all(&root)?;
    let cfg = crate::config::load(Some(cwd)).unwrap_or_default();
    let start = now();
    let stamp = crate::util::local_time(start, true);
    let name = sanitize(name);
    for attempt in 0..16u32 {
        let rnd = (std::process::id() as u64)
            .wrapping_mul(2654435761)
            .wrapping_add((start.fract() * 1e9) as u64)
            .wrapping_add(attempt as u64 * 7919);
        let id = match agent_session {
            Some(a) if attempt == 0 => format!(
                "{stamp}-{name}-{}",
                a.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect::<String>()
            ),
            _ => format!("{stamp}-{name}-{:04x}", rnd & 0xffff),
        };
        let dir = root.join(&id);
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                let tmp = make_tmp(&dir, &id, &cfg.tmp.root)?;
                let s = Session {
                    dir,
                    meta: Meta {
                        id,
                        name: name.clone(),
                        cmd: cmd.to_vec(),
                        cwd: cwd.display().to_string(),
                        pid,
                        start,
                        end: None,
                        exit_code: None,
                        source: source.into(),
                        agent_session: agent_session.map(String::from),
                        tmp: Some(tmp.display().to_string()),
                        pid_start: crate::util::proc_start(pid),
                    },
                };
                s.save()?;
                crate::snapshot::take(&s.dir, cwd, &cfg);
                return Ok(s);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("could not allocate session id")
}

/// The directory session tmp dirs live in: ours, and not writable by others.
fn prepare_tmp_root(root: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(root)
        .with_context(|| format!("create {}", root.display()))?;
    let md = std::fs::metadata(root)?;
    if md.uid() != unsafe { libc::getuid() } {
        bail!("{} is owned by another user; set tmp.root in den config", root.display());
    }
    if md.permissions().mode() & 0o022 != 0 {
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Create the session tmp dir: <tmp.root>/<id> (0700) plus a `tmp` symlink in
/// the session folder, or a plain <session>/tmp when tmp.root is "".
fn make_tmp(dir: &Path, id: &str, root: &str) -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    if root.trim().is_empty() {
        let t = dir.join("tmp");
        std::fs::create_dir(&t)?;
        return Ok(crate::util::canon(&t));
    }
    let root = crate::util::expand_tilde(root.trim());
    prepare_tmp_root(&root)?;
    let t = root.join(id);
    std::fs::DirBuilder::new().mode(0o700).create(&t)
        .with_context(|| format!("create {}", t.display()))?;
    let t = crate::util::canon(&t);
    std::os::unix::fs::symlink(&t, dir.join("tmp"))?;
    Ok(t)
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

/// Held while looking up and creating the session of an agent session, so
/// two shells of one agent session starting together don't make two.
pub fn lock() -> Result<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let home = crate::util::den_home();
    std::fs::create_dir_all(&home)?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(home.join("sessions.lock"))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(f)
}

/// Session previously created for this agent session id (e.g. on resume).
pub fn find_agent(source: &str, agent_session: &str) -> Option<Session> {
    all()
        .into_iter()
        .rev()
        .find(|s| s.meta.source == source && s.meta.agent_session.as_deref() == Some(agent_session))
}

/// Session by den id, or None.
pub fn by_id(id: &str) -> Option<Session> {
    Session::load(&sessions_dir().join(id)).ok()
}
