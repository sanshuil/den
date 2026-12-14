use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_den");

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    proj: PathBuf,
}

impl Env {
    /// Project with pre-existing old.txt, a git-tracked file and a dir.
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("denhome");
        let proj = root.join("proj");
        std::fs::create_dir_all(proj.join("olddir")).unwrap();
        std::fs::write(proj.join("old.txt"), "old").unwrap();
        std::fs::write(proj.join("olddir/a.txt"), "a").unwrap();
        git(&proj, &["init", "-q"]);
        std::fs::write(proj.join("tracked.txt"), "t").unwrap();
        git(&proj, &["add", "tracked.txt"]);
        git(&proj, &["-c", "user.email=a@b", "-c", "user.name=t", "commit", "-qm", "i"]);
        // birthtime has sub-second resolution, but stay clear of it
        std::thread::sleep(Duration::from_millis(1100));
        Env { _dir: dir, root, home, proj }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args)
            .current_dir(&self.proj)
            .env("DEN_HOME", &self.home)
            .env("DEN_CONFIG", self.root.join("global.toml"))
            .env_remove("DEN_SESSION")
            .env_remove("DEN_CONFIRM");
        c
    }

    /// `den run -- bash -c <script>`
    fn run(&self, script: &str, confirm: &str) -> Output {
        self.cmd(&["run", "--name", "t", "--", "bash", "-c", script])
            .env("DEN_CONFIRM", confirm)
            .output()
            .unwrap()
    }

    fn den(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn session_dir(&self) -> PathBuf {
        let mut v: Vec<_> = std::fs::read_dir(self.home.join("sessions"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        v.sort();
        v.pop().unwrap()
    }
}

fn git(dir: &Path, args: &[&str]) {
    assert!(Command::new("git").args(args).current_dir(dir).status().unwrap().success());
}

fn s(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn shim_transparent_outside_session() {
    let e = Env::new();
    e.den(&["init"]);
    let shim = e.home.join("shims/rm");
    let st = Command::new(&shim)
        .arg("old.txt")
        .current_dir(&e.proj)
        .env("DEN_HOME", &e.home)
        .env_remove("DEN_SESSION")
        .status()
        .unwrap();
    assert!(st.success());
    assert!(!e.proj.join("old.txt").exists());
    // git passes through too
    let o = Command::new(e.home.join("shims/git"))
        .args(["status", "--short"])
        .current_dir(&e.proj)
        .env("DEN_HOME", &e.home)
        .output()
        .unwrap();
    assert!(o.status.success());
}

#[test]
fn own_tmp_is_deleted_for_real() {
    let e = Env::new();
    let o = e.run("echo hi > $TMPDIR/a; rm $TMPDIR/a && test ! -e $TMPDIR/a && echo OK", "no");
    assert!(s(&o.stdout).contains("OK"), "{}", s(&o.stderr));
    assert_eq!(std::fs::read_dir(e.session_dir().join("trash")).ok().map(|d| d.count()), None);
}

#[test]
fn tmpdir_points_into_session_folder() {
    let e = Env::new();
    let o = e.run("echo $TMPDIR; mktemp; mktemp -d; mktemp -t foo", "no");
    let out = s(&o.stdout);
    let sd = e.session_dir();
    assert!(out.lines().all(|l| l.starts_with(&sd.join("tmp").display().to_string())), "{out}");
}

#[test]
fn created_file_goes_to_trash_and_restores() {
    let e = Env::new();
    let o = e.run("echo x > new.md; rm new.md; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=0"));
    assert!(!e.proj.join("new.md").exists());
    let r = e.den(&["restore", "new.md"]);
    assert!(r.status.success(), "{}", s(&r.stderr));
    assert_eq!(std::fs::read_to_string(e.proj.join("new.md")).unwrap(), "x\n");
}

#[test]
fn existing_file_confirm_no_blocks() {
    let e = Env::new();
    let o = e.run("rm old.txt; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=1"));
    assert!(s(&o.stderr).contains("blocked"));
    assert!(e.proj.join("old.txt").exists());
}

#[test]
fn existing_file_confirm_yes_trashes() {
    let e = Env::new();
    let o = e.run("rm old.txt tracked.txt; echo code=$?", "yes");
    assert!(s(&o.stdout).contains("code=0"), "{}", s(&o.stderr));
    assert!(!e.proj.join("old.txt").exists());
    let r = e.den(&["restore", "--session", "last", "--all"]);
    assert!(r.status.success());
    assert!(e.proj.join("old.txt").exists() && e.proj.join("tracked.txt").exists());
}

#[test]
fn outside_project_is_denied() {
    let e = Env::new();
    let outside = e.root.join("outside.txt");
    std::fs::write(&outside, "o").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let o = e.run(&format!("rm {}; echo code=$?", outside.display()), "yes");
    assert!(s(&o.stdout).contains("code=1"));
    assert!(outside.exists());
}

#[test]
fn protected_paths_always_denied() {
    let e = Env::new();
    let o = e.run("rm -rf .git; echo a=$?; rm -rf \"$PWD\"; echo b=$?; rm -rf ~; echo c=$?; rm -rf /; echo d=$?", "yes");
    let out = s(&o.stdout);
    for k in ["a=1", "b=1", "c=1", "d=1"] {
        assert!(out.contains(k), "{k} in {out}");
    }
    assert!(e.proj.join(".git").exists() && e.proj.join("old.txt").exists());
}

#[test]
fn recursive_dir_takes_strictest_class() {
    let e = Env::new();
    // olddir has a pre-existing file; adding a new one must not lower the class
    let o = e.run("echo n > olddir/new.txt; rm -rf olddir; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=1"));
    assert!(e.proj.join("olddir/a.txt").exists());
    // a dir made entirely in-session is just trashed
    let o = e.run("mkdir -p fresh/x && touch fresh/x/1 fresh/2; rm -r fresh; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=0"));
    assert!(!e.proj.join("fresh").exists());
}

#[test]
fn bulk_delete_escalates() {
    let e = Env::new();
    // 25 created files: trash -> confirm; confirm=no -> blocked
    let o = e.run("mkdir many; for i in $(seq 25); do touch many/f$i; done; rm -r many; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=1"), "{}", s(&o.stderr));
    assert!(e.proj.join("many/f1").exists());
}

#[test]
fn git_clean_is_intercepted() {
    let e = Env::new();
    // old.txt and olddir are untracked but pre-existing
    let o = e.run("git clean -fdq; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=1"), "{}", s(&o.stderr));
    assert!(e.proj.join("old.txt").exists());
    // only session-created untracked files -> trashed
    std::fs::remove_file(e.proj.join("old.txt")).unwrap();
    std::fs::remove_dir_all(e.proj.join("olddir")).unwrap();
    let o = e.run("touch junk1 junk2; git clean -f; echo code=$?; git status --short", "no");
    assert!(s(&o.stdout).contains("code=0"), "{}", s(&o.stderr));
    assert!(!e.proj.join("junk1").exists());
    assert_eq!(e.den(&["restore", "junk1"]).status.code(), Some(0));
}

#[test]
fn run_propagates_exit_and_records() {
    let e = Env::new();
    let o = e.run("echo a > report_v2.md; mkdir -p out && echo b > out/x.txt; exit 7", "no");
    assert_eq!(o.status.code(), Some(7));
    let err = s(&o.stderr);
    assert!(err.contains("2 new file(s)"), "{err}");
    let created = std::fs::read_to_string(e.session_dir().join("created.txt")).unwrap();
    assert!(created.contains("report_v2.md") && created.contains("out/x.txt"));
    assert!(!created.contains("old.txt"));
    let ls = s(&e.den(&["ls"]).stdout);
    assert!(ls.contains("exit 7"), "{ls}");
    let show = s(&e.den(&["show", "last"]).stdout);
    assert!(show.contains("report_v2.md"));
}

#[test]
fn clean_and_gc() {
    let e = Env::new();
    e.run("true", "no");
    e.run("true", "no");
    assert_eq!(std::fs::read_dir(e.home.join("sessions")).unwrap().count(), 2);
    std::fs::write(e.root.join("global.toml"), "[tmp]\nexpire = \"0s\"\n").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let o = e.den(&["gc"]);
    assert!(s(&o.stdout).contains("removed 2"), "{}", s(&o.stdout));
    e.run("true", "no");
    std::fs::remove_file(e.root.join("global.toml")).unwrap();
    let o = e.den(&["clean", "--ended"]);
    assert!(s(&o.stdout).contains("removed 1"));
}

#[test]
fn check_delete_json() {
    let e = Env::new();
    let o = e.den(&["check-delete", "tracked.txt"]);
    // no session: start = infinity, everything in project counts as existing
    assert_eq!(o.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["action"], "confirm");
    assert_eq!(v["class"], "existing");
    let o = e
        .cmd(&["run", "--", "bash", "-c", &format!("touch n; {BIN} check-delete n")])
        .output()
        .unwrap();
    let line = s(&o.stdout);
    let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(v["action"], "trash");
    assert_eq!(v["class"], "created");
}

#[test]
fn project_config_overrides() {
    let e = Env::new();
    std::fs::write(e.proj.join(".den.toml"), "[delete]\nexisting = \"deny\"\ncreated = \"allow\"\n").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let o = e.run("rm old.txt; echo a=$?; touch n; rm n; echo b=$?", "yes");
    let out = s(&o.stdout);
    assert!(out.contains("a=1") && out.contains("b=0"), "{out}");
    assert!(e.proj.join("old.txt").exists());
    // created=allow → really gone, not in trash
    assert!(!e.session_dir().join("trash.jsonl").exists());
}

#[test]
fn bad_config_fails_closed() {
    let e = Env::new();
    let o = e.run("touch n; echo 'delete = 5' > .den.toml; rm n; echo code=$?", "yes");
    assert!(s(&o.stdout).contains("code=1"), "{}", s(&o.stderr));
    assert!(e.proj.join("n").exists());
}
