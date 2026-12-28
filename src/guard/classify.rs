use crate::config::{self, Action, Config};
use crate::util::{birthtime, canon, den_home, expand_tilde, find_real, home_dir};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::cell::OnceCell;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    OwnTmp,
    Created,
    Existing,
    Outside,
    Protected,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::OwnTmp => "own_tmp",
            Class::Created => "created",
            Class::Existing => "existing",
            Class::Outside => "outside",
            Class::Protected => "protected",
        }
    }
}

pub struct Ctx {
    pub session: Option<String>,
    pub session_dir: Option<PathBuf>,
    pub project: PathBuf,
    pub cwd: PathBuf,
    pub start: f64,
    pub tmp: Option<PathBuf>,
    pub cfg: Config,
    protected: Vec<PathBuf>,
    den_home: PathBuf,
    home: PathBuf,
    tracked: OnceCell<HashSet<PathBuf>>,
    snapshot: OnceCell<HashSet<PathBuf>>,
    /// other sessions on an overlapping project: (project, start, end)
    others: OnceCell<Vec<(PathBuf, f64, f64)>>,
}

pub struct Scan {
    pub worst: Class,
    pub action: Action,
    pub count: usize,
    pub bytes: u64,
}

impl Ctx {
    pub fn from_env() -> Result<Ctx> {
        let session = std::env::var("DEN_SESSION").ok().filter(|s| !s.is_empty());
        let cwd = canon(&std::env::current_dir().context("cwd")?);
        let session_dir = std::env::var_os("DEN_SESSION_DIR")
            .filter(|s| !s.is_empty())
            .map(|s| canon(Path::new(&s)));
        if session.is_some() && session_dir.is_none() {
            bail!("DEN_SESSION set but DEN_SESSION_DIR missing");
        }
        let project = std::env::var_os("DEN_PROJECT")
            .filter(|s| !s.is_empty())
            .map(|s| canon(Path::new(&s)))
            .unwrap_or_else(|| cwd.clone());
        let start = if session.is_some() {
            std::env::var("DEN_START")
                .context("DEN_START missing")?
                .parse::<f64>()
                .context("DEN_START invalid")?
        } else {
            f64::INFINITY
        };
        Ctx::build(session, session_dir, project, cwd, start)
    }

    /// The guard's view of a recorded session, from outside it.
    pub fn for_session(s: &crate::session::Session) -> Result<Ctx> {
        let project = canon(Path::new(&s.meta.cwd));
        Ctx::build(Some(s.meta.id.clone()), Some(canon(&s.dir)), project.clone(), project, s.meta.start)
    }

    fn build(
        session: Option<String>,
        session_dir: Option<PathBuf>,
        project: PathBuf,
        cwd: PathBuf,
        start: f64,
    ) -> Result<Ctx> {
        let tmp = session_dir.as_ref().map(|d| canon(&d.join("tmp")));
        let cfg = config::load(Some(&project))?;
        let mut protected: Vec<PathBuf> = cfg
            .delete
            .protected
            .iter()
            .map(|s| canon(&expand_tilde(s)))
            .collect();
        if !cfg.tmp.root.trim().is_empty() {
            protected.push(canon(&expand_tilde(cfg.tmp.root.trim())));
        }
        Ok(Ctx {
            session,
            session_dir,
            project,
            cwd,
            start,
            tmp,
            cfg,
            protected,
            den_home: canon(&den_home()),
            home: canon(&home_dir()),
            tracked: OnceCell::new(),
            snapshot: OnceCell::new(),
            others: OnceCell::new(),
        })
    }

    fn tracked(&self) -> &HashSet<PathBuf> {
        self.tracked.get_or_init(|| {
            let out = Command::new(find_real("git"))
                .arg("-C")
                .arg(&self.project)
                .args(["ls-files", "-z"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output();
            match out {
                Ok(o) if o.status.success() => o
                    .stdout
                    .split(|b| *b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| self.project.join(OsStr::from_bytes(s)))
                    .collect(),
                _ => HashSet::new(),
            }
        })
    }

    /// Paths the session-start snapshot recorded as already existing.
    fn in_snapshot(&self, p: &Path) -> bool {
        self.snapshot
            .get_or_init(|| match &self.session_dir {
                Some(d) => crate::recovery::snapshot::existing(d, &self.project),
                None => HashSet::new(),
            })
            .contains(p)
    }

    /// Another den session on the same project was alive when `p` was born,
    /// so `p` may be that session's file (or one the user made for it), not
    /// ours. Such files are treated as existing: deleting them asks.
    fn contested(&self, p: &Path, born: f64) -> bool {
        let others = self.others.get_or_init(|| {
            let me = self.session.as_deref();
            crate::session::all()
                .into_iter()
                .filter(|s| Some(s.meta.id.as_str()) != me)
                .filter_map(|s| {
                    let proj = canon(Path::new(&s.meta.cwd));
                    if !(proj.starts_with(&self.project) || self.project.starts_with(&proj)) {
                        return None;
                    }
                    // a session that died without an end counts until its last sign of life
                    let end = match s.meta.end {
                        Some(e) => e,
                        None if s.meta.running() => f64::INFINITY,
                        None => s.last_active(),
                    };
                    Some((proj, s.meta.start, end))
                })
                .collect()
        });
        others.iter().any(|(proj, start, end)| p.starts_with(proj) && *start <= born && born <= *end)
    }

    fn is_protected(&self, p: &Path) -> bool {
        if p.parent().is_none() || p == self.home {
            return true;
        }
        if p.components().any(|c| c.as_os_str() == ".git") {
            return true;
        }
        if self.protected.iter().any(|x| x == p) {
            return true;
        }
        // project root or any ancestor of it
        if self.project.starts_with(p) {
            return true;
        }
        // den's own data (trash, logs) — except inside this session's tmp
        if self.den_home.starts_with(p) {
            return true;
        }
        if p.starts_with(&self.den_home) {
            let in_own_tmp = self.tmp.as_ref().is_some_and(|t| p.starts_with(t) && p != t);
            return !in_own_tmp;
        }
        false
    }

    pub fn class_of(&self, p: &Path) -> Class {
        if self.is_protected(p) {
            return Class::Protected;
        }
        if let Some(t) = &self.tmp
            && p.starts_with(t)
        {
            // the tmp dir itself is den's; only its contents are the agent's
            return if p == t { Class::Protected } else { Class::OwnTmp };
        }
        // existed at session start, even if a rewrite gave it a new birthtime
        if self.tracked().contains(p) || self.in_snapshot(p) {
            return Class::Existing;
        }
        if let Some(bt) = birthtime(p)
            && bt >= self.start
            && !self.contested(p, bt)
        {
            return Class::Created;
        }
        if p.starts_with(&self.project) {
            Class::Existing
        } else {
            Class::Outside
        }
    }

    pub fn action_for(&self, c: Class) -> Action {
        let d = &self.cfg.delete;
        match c {
            Class::OwnTmp => d.own_tmp,
            Class::Created => d.created,
            Class::Existing => d.existing,
            Class::Outside => d.outside,
            Class::Protected => Action::Deny,
        }
    }

    /// Classify existing paths (directories walked when `recursive`).
    pub fn scan(&self, paths: &[PathBuf], recursive: bool) -> Scan {
        let mut worst = Class::OwnTmp;
        let mut action = Action::Allow;
        let mut count = 0usize;
        let mut bulk = 0usize;
        let mut bytes = 0u64;
        let mut note = |c: Class, len: u64, worst: &mut Class, action: &mut Action| {
            *worst = (*worst).max(c);
            *action = (*action).max(self.action_for(c));
            count += 1;
            if c != Class::OwnTmp {
                bulk += 1;
            }
            bytes += len;
        };
        for p in paths {
            let md = std::fs::symlink_metadata(p).ok();
            let c = self.class_of(p);
            let is_dir = md.as_ref().is_some_and(|m| m.is_dir());
            let len = md.as_ref().filter(|m| m.is_file()).map_or(0, |m| m.len());
            note(c, len, &mut worst, &mut action);
            if is_dir && recursive && c != Class::Protected && c != Class::OwnTmp {
                for e in walkdir::WalkDir::new(p).follow_links(false).min_depth(1) {
                    match e {
                        Ok(e) => {
                            let ec = self.class_of(e.path());
                            let len = e
                                .metadata()
                                .ok()
                                .filter(|m| m.is_file())
                                .map_or(0, |m| m.len());
                            note(ec, len, &mut worst, &mut action);
                            if ec == Class::Protected {
                                break;
                            }
                        }
                        // unreadable entry: assume the worst we'd otherwise confirm
                        Err(_) => note(Class::Existing, 0, &mut worst, &mut action),
                    }
                }
            }
        }
        if bulk > self.cfg.delete.bulk_threshold {
            action = action.escalate();
        }
        Scan {
            worst,
            action,
            count,
            bytes,
        }
    }

    pub fn display(&self, p: &Path) -> String {
        match p.strip_prefix(&self.project) {
            Ok(r) if !r.as_os_str().is_empty() => r.display().to_string(),
            _ => p.display().to_string(),
        }
    }
}
