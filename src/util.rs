use anyhow::{Result, anyhow, bail};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn den_home() -> PathBuf {
    std::env::var_os("DEN_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".den"))
}

pub fn sessions_dir() -> PathBuf {
    den_home().join("sessions")
}

pub fn shims_dir() -> PathBuf {
    den_home().join("shims")
}

pub fn expand_tilde(s: &str) -> PathBuf {
    if s == "~" {
        home_dir()
    } else if let Some(r) = s.strip_prefix("~/") {
        home_dir().join(r)
    } else {
        PathBuf::from(s)
    }
}

pub fn canon(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Absolute, lexically normalized path; parent canonicalized, final component
/// left as-is (so symlinks themselves are targeted, not what they point to).
pub fn resolve(p: &Path, cwd: &Path) -> PathBuf {
    let joined = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    let mut a = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                a.pop();
            }
            Component::CurDir => {}
            other => a.push(other.as_os_str()),
        }
    }
    match (a.parent(), a.file_name()) {
        (Some(par), Some(name)) => match par.canonicalize() {
            Ok(c) => c.join(name),
            Err(_) => a.clone(),
        },
        _ => a,
    }
}

pub fn parse_duration(s: &str) -> Result<f64> {
    let s = s.trim();
    let idx = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(idx);
    let n: f64 = num.parse().map_err(|_| anyhow!("bad duration: {s:?}"))?;
    let m = match unit {
        "" | "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86400.0,
        "w" => 604800.0,
        _ => bail!("bad duration unit: {s:?} (use s/m/h/d/w)"),
    };
    Ok(n * m)
}

/// "200M", "1.5G", "512K", or plain bytes.
pub fn parse_size(s: &str) -> Result<u64> {
    let s = s.trim();
    let idx = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(idx);
    let n: f64 = num.parse().map_err(|_| anyhow!("bad size: {s:?}"))?;
    let m: f64 = match unit.trim().to_ascii_uppercase().as_str() {
        "" | "B" => 1.0,
        "K" | "KB" => 1024.0,
        "M" | "MB" => 1024.0 * 1024.0,
        "G" | "GB" => 1024.0 * 1024.0 * 1024.0,
        _ => bail!("bad size unit: {s:?} (use K/M/G)"),
    };
    Ok((n * m) as u64)
}

/// When a process was started, as `ps` prints it. Stored next to a pid so a
/// recycled pid isn't mistaken for the agent that owned a session.
pub fn proc_start(pid: u32) -> Option<String> {
    let o = std::process::Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !s.is_empty()).then_some(s)
}

/// File creation (birth) time. None if unsupported — callers treat that as
/// "pre-existing", which is the safe side.
pub fn birthtime(p: &Path) -> Option<f64> {
    let md = std::fs::symlink_metadata(p).ok()?;
    let t = md.created().ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_secs_f64())
}

pub fn dir_size(p: &Path) -> u64 {
    walkdir::WalkDir::new(p)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

pub fn human_size(b: u64) -> String {
    let units = ["B", "K", "M", "G", "T"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b}B")
    } else {
        format!("{v:.1}{}", units[i])
    }
}

pub fn human_dur(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        format!("{}h{}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d{}h", s / 86400, (s % 86400) / 3600)
    }
}

pub fn local_time(secs: f64, compact: bool) -> String {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    let (y, mo, d, h, mi, s) = (
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
    );
    if compact {
        format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
    }
}

/// Real binary for a shimmed command: first match on PATH that is neither the
/// shims dir nor this executable.
pub fn find_real(name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let shims = canon(&shims_dir());
    let me = std::env::current_exe().ok().map(|p| canon(&p));
    if let Some(path) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&path) {
            if d.as_os_str().is_empty() || canon(&d) == shims {
                continue;
            }
            let cand = d.join(name);
            if let Ok(md) = std::fs::metadata(&cand)
                && md.is_file()
                && md.permissions().mode() & 0o111 != 0
            {
                if me.as_ref().is_some_and(|m| canon(&cand) == *m) {
                    continue;
                }
                return cand;
            }
        }
    }
    PathBuf::from(match name {
        "rm" => "/bin/rm",
        "rmdir" => "/bin/rmdir",
        "unlink" => "/usr/bin/unlink",
        "git" => "/usr/bin/git",
        "mktemp" => "/usr/bin/mktemp",
        other => other,
    })
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn read_jsonl<T: for<'de> serde::Deserialize<'de>>(p: &Path) -> Vec<T> {
    std::fs::read_to_string(p)
        .map(|s| {
            s.lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default()
}

pub fn append_jsonl<T: serde::Serialize>(p: &Path, v: &T) -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
        .map_err(|e| anyhow!("open {}: {e}", p.display()))?;
    let mut line = serde_json::to_vec(v)?;
    line.push(b'\n');
    std::io::Write::write_all(&mut f, &line)?;
    Ok(())
}

/// A path with the home dir shown as ~.
pub fn tilde(p: &Path) -> String {
    let h = home_dir().display().to_string();
    let s = p.display().to_string();
    match s.strip_prefix(&h) {
        Some(rest) if !h.is_empty() => format!("~{rest}"),
        _ => s,
    }
}
