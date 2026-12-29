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
        std::fs::create_dir_all(root.join("userhome")).unwrap();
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
            .env("DEN_TMP_ROOT", self.root.join("tmproot"))
            .env("DEN_CLAUDE_TMP", self.root.join("claudetmp"))
            // `den init` writes into $HOME (~/.claude, ~/.zshenv, skills)
            .env("HOME", self.root.join("userhome"))
            .env_remove("ZDOTDIR")
            .env_remove("DEN_CONFIRM");
        // the suite may itself be running inside a den session
        for k in ["DEN_SESSION", "DEN_SESSION_DIR", "DEN_PROJECT", "DEN_START"] {
            c.env_remove(k);
        }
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
    let real = sd.join("tmp").canonicalize().unwrap();
    assert!(real.starts_with(e.root.join("tmproot")), "{real:?}");
    assert!(std::fs::symlink_metadata(sd.join("tmp")).unwrap().file_type().is_symlink());
    assert!(out.lines().all(|l| l.starts_with(&real.display().to_string())), "{out}");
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
fn git_clean_without_force_is_intercepted() {
    let e = Env::new();
    // requireForce off: git deletes without -f, so the shim must still judge it
    let o = e.run("git -c clean.requireForce=false clean -d; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=1"), "{} {}", s(&o.stdout), s(&o.stderr));
    assert!(e.proj.join("old.txt").exists() && e.proj.join("olddir/a.txt").exists());
    // same via the repo's own config
    git(&e.proj, &["config", "clean.requireForce", "false"]);
    let o = e.run("git clean; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=1"), "{} {}", s(&o.stdout), s(&o.stderr));
    assert!(e.proj.join("old.txt").exists());
    git(&e.proj, &["config", "--unset", "clean.requireForce"]);
    // an attached -e value containing 'n' is a pattern, not --dry-run
    let o = e.run("git clean -f -enothing; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=1"), "{} {}", s(&o.stdout), s(&o.stderr));
    assert!(e.proj.join("old.txt").exists());
    // default config, no -f: git refuses by itself, den stays out of the way
    let o = e.run("git clean 2>&1; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=128") && !s(&o.stdout).contains("den:"), "{}", s(&o.stdout));
    // dry run still passes through
    let o = e.run("git clean -n", "no");
    assert!(s(&o.stdout).contains("Would remove old.txt"), "{}", s(&o.stdout));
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
    // stage 1: idle past tmp.expire → scratch dir goes, trash/snapshot/logs stay
    std::fs::write(e.root.join("global.toml"), "[tmp]\nexpire = \"0s\"\n").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let sd = e.session_dir();
    let real_tmp = sd.join("tmp").canonicalize().unwrap();
    let o = e.den(&["gc"]);
    assert!(s(&o.stdout).contains("removed 0 session(s)") && s(&o.stdout).contains("tmp dir of 2"), "{}", s(&o.stdout));
    assert!(!real_tmp.exists() && sd.join("meta.json").exists() && sd.join("snapshot/index").exists());
    // stage 2: idle past session.expire → the whole folder
    std::fs::write(e.root.join("global.toml"), "[tmp]\nexpire = \"0s\"\n[session]\nexpire = \"0s\"\n").unwrap();
    let o = e.den(&["gc"]);
    assert!(s(&o.stdout).contains("removed 2"), "{}", s(&o.stdout));
    e.run("true", "no");
    std::fs::remove_file(e.root.join("global.toml")).unwrap();
    let o = e.den(&["clean", "--ended"]);
    assert!(s(&o.stdout).contains("removed 1"));
}

#[test]
fn snapshot_brings_back_overwritten_files() {
    let e = Env::new();
    std::fs::write(e.proj.join(".gitignore"), ".env\nbuild/\n").unwrap();
    std::fs::write(e.proj.join(".env"), "SECRET=1").unwrap();
    std::fs::create_dir_all(e.proj.join("build")).unwrap();
    std::fs::write(e.proj.join("build/out.o"), "obj").unwrap();
    std::fs::write(e.proj.join("clean.txt"), "c").unwrap();
    git(&e.proj, &["add", "clean.txt", ".gitignore"]);
    git(&e.proj, &["-c", "user.email=a@b", "-c", "user.name=t", "commit", "-qm", "c"]);
    std::fs::write(e.proj.join("tracked.txt"), "uncommitted work").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    // none of these go through rm, so the delete guard never sees them
    let o = e.run("echo x > old.txt; echo x > tracked.txt; echo x > .env; mv olddir/a.txt gone; echo x > clean.txt", "no");
    assert!(o.status.success(), "{}", s(&o.stderr));
    assert!(s(&o.stderr).contains("3 file(s) with no git copy were modified and 1 deleted"), "{}", s(&o.stderr));
    let snap = e.session_dir().join("snapshot/files");
    assert_eq!(std::fs::read_to_string(snap.join("old.txt")).unwrap(), "old");
    // git has clean tracked files; ignored dirs are build output
    assert!(!snap.join("clean.txt").exists() && !snap.join("build").exists());
    let show = s(&e.den(&["show", "last"]).stdout);
    assert!(show.contains("modified  old.txt") && show.contains("deleted   olddir/a.txt"), "{show}");

    // an existing file is not overwritten without --force
    assert_ne!(e.den(&["restore", "--snapshot", "old.txt"]).status.code(), Some(0));
    for f in ["old.txt", "tracked.txt", ".env"] {
        let o = e.den(&["restore", "--snapshot", f, "--force"]);
        assert!(o.status.success(), "{}", s(&o.stderr));
    }
    assert!(e.den(&["restore", "--snapshot", "olddir/a.txt"]).status.success());
    assert_eq!(std::fs::read_to_string(e.proj.join("old.txt")).unwrap(), "old");
    assert_eq!(std::fs::read_to_string(e.proj.join("tracked.txt")).unwrap(), "uncommitted work");
    assert_eq!(std::fs::read_to_string(e.proj.join(".env")).unwrap(), "SECRET=1");
    assert_eq!(std::fs::read_to_string(e.proj.join("olddir/a.txt")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(e.proj.join("old.txt.den-replaced")).unwrap(), "x\n");
    // the snapshot keeps its copy
    assert!(snap.join("old.txt").exists());
    assert_ne!(e.den(&["restore", "--snapshot", "clean.txt", "--force"]).status.code(), Some(0));
}

#[test]
fn rewritten_file_still_counts_as_existing() {
    let e = Env::new();
    // write-then-rename (sed -i, most editors) gives old.txt a fresh
    // birthtime; the snapshot index still knows it predates the session
    let o = e.run("sed 's/old/new/' old.txt > t && mv t old.txt; rm old.txt; echo code=$?", "no");
    assert!(s(&o.stdout).contains("code=1"), "{} {}", s(&o.stdout), s(&o.stderr));
    assert!(s(&o.stderr).contains("[existing]"), "{}", s(&o.stderr));
    assert!(e.proj.join("old.txt").exists());
}

#[test]
fn snapshot_can_be_disabled() {
    let e = Env::new();
    std::fs::write(e.root.join("global.toml"), "[snapshot]\nenabled = false\n").unwrap();
    e.run("true", "no");
    assert!(!e.session_dir().join("snapshot/files/old.txt").exists());
    assert!(s(&e.den(&["show", "last"]).stdout).contains("snapshot: none"));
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
fn project_config_only_tightens() {
    let e = Env::new();
    // existing: confirm → deny is stricter, taken. created: trash → allow and
    // a higher bulk_threshold are looser, ignored.
    std::fs::write(
        e.proj.join(".den.toml"),
        "[delete]\nexisting = \"deny\"\ncreated = \"allow\"\noutside = \"allow\"\nbulk_threshold = 100000\n",
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let o = e.run("rm old.txt; echo a=$?; touch n; rm n; echo b=$?", "yes");
    let out = s(&o.stdout);
    assert!(out.contains("a=1") && out.contains("b=0"), "{out}");
    assert!(e.proj.join("old.txt").exists());
    // created stays "trash": the file went to the trash, not away for good
    assert!(e.session_dir().join("trash.jsonl").exists());
}

#[test]
fn file_born_while_another_session_runs_is_not_ours() {
    let e = Env::new();
    // another live session on the same project (pid = this test process)
    let other = e.home.join("sessions/00000000-000000-other-0000");
    std::fs::create_dir_all(&other).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let meta = serde_json::json!({
        "id": "00000000-000000-other-0000", "name": "other", "cmd": [], "cwd": e.proj.display().to_string(),
        "pid": std::process::id(), "start": now - 5.0, "end": null, "exit_code": null,
    });
    std::fs::write(other.join("meta.json"), meta.to_string()).unwrap();
    let o = e.run("touch n; rm n; echo b=$?", "no");
    assert!(s(&o.stdout).contains("b=1"), "{}", s(&o.stdout));
    assert!(e.proj.join("n").exists());
    // once that session has ended, files born after it are ours again
    let mut m = meta;
    m["end"] = serde_json::json!(now - 1.0);
    std::fs::write(other.join("meta.json"), m.to_string()).unwrap();
    let o = e.run("touch n2; rm n2; echo b=$?", "no");
    assert!(s(&o.stdout).contains("b=0"), "{}", s(&o.stdout));
}

#[test]
fn bad_config_fails_closed() {
    let e = Env::new();
    let o = e.run("touch n; echo 'delete = 5' > .den.toml; rm n; echo code=$?", "yes");
    assert!(s(&o.stdout).contains("code=1"), "{}", s(&o.stderr));
    assert!(e.proj.join("n").exists());
}

// ----------------------------------------------------------------- attach

fn attach(e: &Env, agent: &str, key: &str, cmd: &str, confirm: &str) -> String {
    let o = e
        .cmd(&["attach", "--agent", agent, "--key", key, "--cmd", cmd])
        .env("DEN_CONFIRM", confirm)
        .output()
        .unwrap();
    assert!(o.status.success());
    s(&o.stdout)
}

#[test]
fn attach_is_one_session_per_agent_session() {
    let e = Env::new();
    let a = attach(&e, "alma", "thread-1", "ls", "no");
    assert!(a.contains("export DEN_SESSION=") && a.contains("/shims"), "{a}");
    assert_eq!(a, attach(&e, "alma", "thread-1", "ls", "no"), "same thread, same session");
    assert_ne!(a, attach(&e, "alma", "thread-2", "ls", "no"));
    assert_ne!(a, attach(&e, "other", "thread-1", "ls", "no"));
    let ls = s(&e.den(&["ls"]).stdout);
    assert_eq!(ls.matches("[alma]").count(), 2, "{ls}");
    assert!(ls.contains("active"), "{ls}");
}

/// An agent running tool calls in parallel starts several shells at once.
#[test]
fn concurrent_attach_makes_one_session() {
    let e = Env::new();
    let kids: Vec<_> = (0..8)
        .map(|_| {
            e.cmd(&["attach", "--agent", "alma", "--key", "t"])
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let outs: Vec<String> = kids.into_iter().map(|k| s(&k.wait_with_output().unwrap().stdout)).collect();
    assert!(outs[0].contains("export DEN_SESSION="));
    assert!(outs.iter().all(|o| *o == outs[0]), "{outs:#?}");
    let n = std::fs::read_dir(e.home.join("sessions")).unwrap().filter(|d| d.as_ref().unwrap().path().is_dir()).count();
    assert_eq!(n, 1);
}

/// The hook and the shell snippet are two doors into the same room.
#[test]
fn attach_and_hook_share_the_claude_session() {
    let e = Env::new();
    hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "startup"})), None);
    let a = attach(&e, "claude", "11112222-aaaa-bbbb-cccc-0123456789ab", "find . -delete", "no");
    let id = e.session_dir().file_name().unwrap().to_string_lossy().into_owned();
    // and claude's commands are its hook's business, not checked twice
    assert!(a.contains(&format!("export DEN_SESSION='{id}'")), "{a}");
    assert_eq!(std::fs::read_dir(e.home.join("sessions")).unwrap().count(), 1);
}

#[test]
fn attach_checks_what_the_shim_cannot_see() {
    let e = Env::new();
    for c in ["find . -name '*.log' -delete", "/bin/rm old.txt", "git reset --hard"] {
        let out = attach(&e, "alma", "t", c, "no");
        assert!(out.contains("exit 126") && !out.contains("DEN_SESSION="), "{c}: {out}");
        let out = attach(&e, "alma", "t", c, "yes");
        assert!(out.contains("export DEN_SESSION=") && !out.contains("exit"), "{c}: {out}");
    }
    let log = std::fs::read_to_string(e.session_dir().join("deletes.log")).unwrap();
    assert!(log.contains("attach_blocked") && log.contains("attach_allowed"), "{log}");
}

/// A session with no process of its own lives by its idle clock: the host
/// app staying open for weeks must not keep every thread's files forever.
#[test]
fn attached_session_expires_by_idle_time() {
    let e = Env::new();
    attach(&e, "alma", "t", "ls", "no");
    let sd = e.session_dir();
    e.den(&["gc"]);
    assert!(sd.join("meta.json").exists(), "fresh session collected");
    std::fs::write(e.root.join("global.toml"), "[tmp]\nexpire = \"0s\"\n[session]\nexpire = \"0s\"\n").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    e.den(&["gc"]);
    assert!(!sd.exists(), "idle attached session kept");
}

/// End to end, the way an agent's Bash tool does it: a zsh that only knows
/// the agent's own variable.
#[test]
fn shell_init_guards_an_agent_shell() {
    let e = Env::new();
    let zdot = e.root.join("zdot");
    std::fs::create_dir_all(&zdot).unwrap();
    std::fs::write(zdot.join(".zshenv"), "export KEEP=1\n").unwrap();
    let o = e.cmd(&["init", "--shell"]).env("ZDOTDIR", &zdot).output().unwrap();
    assert!(o.status.success(), "{}", s(&o.stderr));
    let zshenv = std::fs::read_to_string(zdot.join(".zshenv")).unwrap();
    assert!(zshenv.starts_with("export KEEP=1\n") && zshenv.contains("shell-init.sh"), "{zshenv}");
    assert_eq!(std::fs::read_to_string(zdot.join(".zshenv.den-bak")).unwrap(), "export KEEP=1\n");

    let zsh = |script: &str, login: bool, thread: Option<&str>| {
        let mut c = Command::new("/bin/zsh");
        if login {
            c.arg("-l");
        }
        c.arg("-c").arg(script).current_dir(&e.proj).env_clear();
        c.env("HOME", &e.root).env("ZDOTDIR", &zdot).env("PATH", "/usr/bin:/bin");
        c.env("DEN_HOME", &e.home).env("DEN_CONFIG", e.root.join("global.toml"));
        c.env("DEN_TMP_ROOT", e.root.join("tmproot")).env("DEN_CONFIRM", "no");
        if let Some(t) = thread {
            c.env("ALMA_THREAD_ID", t);
        }
        c.output().unwrap()
    };
    // an ordinary shell is left alone
    let o = zsh("echo S=${DEN_SESSION:-none}; whence -p rm", false, None);
    assert_eq!(s(&o.stdout), "S=none\n/bin/rm\n", "{}", s(&o.stderr));
    // an agent's shell: session env, shim first even after path_helper
    for login in [false, true] {
        let o = zsh("echo S=$DEN_SESSION T=$TMPDIR; whence -p rm; rm old.txt; touch n.txt; rm n.txt", login, Some("t1"));
        let out = s(&o.stdout);
        assert!(out.contains("-alma-t1 T=") && out.contains("/shims/rm"), "login={login}: {out} {}", s(&o.stderr));
        assert!(e.proj.join("old.txt").exists(), "pre-existing file deleted (login={login})");
        assert!(!e.proj.join("n.txt").exists());
    }
    // Antigravity CLI: a subagent has its own conversation id, the root's session
    let agy = |conv: &str| {
        let script = format!("ANTIGRAVITY_CONVERSATION_ID={conv} ANTIGRAVITY_ROOT_CONVERSATION_ID=r1 /bin/zsh -c 'echo $DEN_SESSION'");
        s(&zsh(&script, false, None).stdout)
    };
    let id = agy("r1");
    assert!(id.trim().ends_with("-agy-r1"), "{id}");
    assert_eq!(id, agy("sub"));
    // a delete the shim can't see never starts
    let o = zsh("find . -name old.txt -delete; echo ran", true, Some("t1"));
    assert_eq!(o.status.code(), Some(126), "{}", s(&o.stdout));
    assert!(!s(&o.stdout).contains("ran") && e.proj.join("old.txt").exists());
    assert!(s(&o.stderr).contains("den ["), "{}", s(&o.stderr));

    let o = e.cmd(&["init", "--shell", "--uninstall"]).env("ZDOTDIR", &zdot).output().unwrap();
    assert!(o.status.success());
    assert_eq!(std::fs::read_to_string(zdot.join(".zshenv")).unwrap(), "export KEEP=1\n");
}

// ------------------------------------------------------------------ hooks

fn hook(e: &Env, input: serde_json::Value, env_file: Option<&Path>) -> Output {
    use std::io::Write;
    let mut c = e.cmd(&["hook", "claude"]);
    if let Some(f) = env_file {
        c.env("CLAUDE_ENV_FILE", f);
    }
    let mut ch = c
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    ch.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
    ch.wait_with_output().unwrap()
}

fn ev(e: &Env, event: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut v = serde_json::json!({
        "session_id": "11112222-aaaa-bbbb-cccc-0123456789ab",
        "cwd": e.proj,
        "hook_event_name": event,
    });
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    v
}

#[test]
fn hook_session_lifecycle() {
    let e = Env::new();
    let envf = e.root.join("claude-env.sh");
    let o = hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "startup"})), Some(&envf));
    assert!(o.status.success(), "{}", s(&o.stderr));
    let out: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("$TMPDIR"));
    let sd = e.session_dir();
    assert!(sd.file_name().unwrap().to_string_lossy().contains("-claude-11112222"));
    let envs = std::fs::read_to_string(&envf).unwrap();
    assert!(envs.contains("export DEN_SESSION=") && envs.contains("/shims"));

    // simulate Claude's Bash tool: source the env file, then act
    let script = format!(
        ". {}; echo t > $TMPDIR/scratch; echo n > notes_v2.md; rm notes_v2.md; echo a=$?; rm old.txt; echo b=$?; echo k > keep.md",
        envf.display()
    );
    let o = Command::new("bash")
        .args(["-c", &script])
        .current_dir(&e.proj)
        .env("DEN_HOME", &e.home)
        .env("DEN_CONFIG", e.root.join("global.toml"))
        .env("DEN_TMP_ROOT", e.root.join("tmproot"))
        .env("DEN_CONFIRM", "no")
        .output()
        .unwrap();
    let so = s(&o.stdout);
    assert!(so.contains("a=0") && so.contains("b=1"), "{so} {}", s(&o.stderr));
    assert!(sd.join("tmp/scratch").exists());
    assert!(e.proj.join("old.txt").exists());

    // resume reuses the same folder
    hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "resume"})), None);
    assert_eq!(std::fs::read_dir(e.home.join("sessions")).unwrap().count(), 1);

    let o = hook(&e, ev(&e, "SessionEnd", serde_json::json!({"reason": "exit"})), None);
    assert!(s(&o.stderr).contains("1 trashed · 1 blocked"), "{}", s(&o.stderr));
    let created = std::fs::read_to_string(sd.join("created.txt")).unwrap();
    assert_eq!(created.trim(), "keep.md");
    let ls = s(&e.den(&["ls"]).stdout);
    assert!(ls.contains("[claude]"), "{ls}");
}

#[test]
fn hook_resume_after_crash_survives_gc() {
    let e = Env::new();
    hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "startup"})), None);
    let sd = e.session_dir();
    // crashed long ago: no SessionEnd (end unset), agent pid gone, past tmp.expire
    let meta = sd.join("meta.json");
    let mut m: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    m["pid"] = serde_json::json!(0);
    m["start"] = serde_json::json!(m["start"].as_f64().unwrap() - 10.0 * 86400.0);
    std::fs::write(&meta, m.to_string()).unwrap();
    let envf = e.root.join("claude-env.sh");
    let o = hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "resume"})), Some(&envf));
    assert!(o.status.success() && s(&o.stderr).is_empty(), "{}", s(&o.stderr));
    assert!(sd.join("tmp").exists(), "resumed session must not be collected");
    assert!(std::fs::read_to_string(&envf).unwrap().contains("export TMPDIR="));
    let m: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    assert_ne!(m["pid"], 0);
}

#[test]
fn hook_resume_recreates_missing_tmp() {
    let e = Env::new();
    hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "startup"})), None);
    let sd = e.session_dir();
    let real = sd.join("tmp").canonicalize().unwrap();
    hook(&e, ev(&e, "SessionEnd", serde_json::json!({"reason": "exit"})), None);
    // /tmp wiped at reboot, or gc dropped it after tmp.expire
    std::fs::remove_dir_all(&real).unwrap();
    let o = hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "resume"})), None);
    assert!(o.status.success() && s(&o.stderr).is_empty(), "{}", s(&o.stderr));
    assert!(real.is_dir(), "TMPDIR must exist again after resume");
}

#[test]
fn recycled_pid_is_not_a_running_session() {
    let e = Env::new();
    hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "startup"})), None);
    assert!(s(&e.den(&["ls"]).stdout).contains("running"));
    // same pid, but it now belongs to a process started at another time
    let meta = e.session_dir().join("meta.json");
    let mut m: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    assert!(m["pid_start"].is_string());
    m["pid_start"] = serde_json::json!("Thu Jan  1 00:00:00 1970");
    std::fs::write(&meta, m.to_string()).unwrap();
    let ls = s(&e.den(&["ls"]).stdout);
    assert!(ls.contains("crashed") && !ls.contains("running"), "{ls}");
}

#[test]
fn active_session_with_stale_pid_survives_gc() {
    let e = Env::new();
    hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "startup"})), None);
    let sd = e.session_dir();
    let meta = sd.join("meta.json");
    let mut m: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    m["pid"] = serde_json::json!(0);
    m["start"] = serde_json::json!(m["start"].as_f64().unwrap() - 30.0 * 86400.0);
    std::fs::write(&meta, m.to_string()).unwrap();
    // the agent is still working: each tool call is a heartbeat
    hook(&e, ev(&e, "PreToolUse", serde_json::json!({"tool_name": "Bash", "tool_input": {"command": "ls"}})), None);
    e.den(&["gc"]);
    assert!(sd.join("tmp").exists() && sd.join("meta.json").exists(), "in-use session collected");
}

/// Hooks installed while a session was already running (or a harness that
/// ignores CLAUDE_ENV_FILE): no shim on PATH, so the hook has to bring the
/// env along with each command.
#[test]
fn hook_guards_a_session_whose_env_was_never_injected() {
    let e = Env::new();
    std::fs::write(e.proj.join("old.txt"), "precious").unwrap();
    let o = hook(
        &e,
        ev(&e, "PreToolUse", serde_json::json!({"tool_name": "Bash", "tool_input": {"command": "rm old.txt; echo T=$TMPDIR"}})),
        None,
    );
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let cmd = v["hookSpecificOutput"]["updatedInput"]["command"].as_str().unwrap().to_string();
    assert!(cmd.ends_with("; rm old.txt; echo T=$TMPDIR"), "{cmd}");
    // run it the way the Bash tool would: a shell that knows nothing of den
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(&cmd)
        .current_dir(&e.proj)
        .env_remove("DEN_SESSION")
        .env_remove("TMPDIR")
        .env("PATH", "/usr/bin:/bin")
        .env("DEN_HOME", &e.home)
        .env("DEN_CONFIG", e.root.join("global.toml"))
        .env("DEN_CONFIRM", "no")
        .output()
        .unwrap();
    assert!(e.proj.join("old.txt").exists(), "pre-existing file deleted: {}", s(&out.stderr));
    assert!(s(&out.stdout).contains("T=") && s(&out.stdout).contains("/tmp"), "{}", s(&out.stdout));
}

#[test]
fn hook_pre_tool_use_rewrites_and_asks() {
    let e = Env::new();
    let bash = |c: &str| ev(&e, "PreToolUse", serde_json::json!({"tool_name": "Bash", "tool_input": {"command": c, "description": "d"}}));
    let envf = e.root.join("claude-env");
    hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "startup"})), Some(&envf));

    // env already injected at SessionStart: plain commands pass untouched
    let o = hook(&e, bash("ls"), None);
    assert!(o.stdout.is_empty(), "{}", s(&o.stdout));

    let o = hook(&e, bash("/bin/rm -f old.txt"), None);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let h = &v["hookSpecificOutput"];
    assert_eq!(h["updatedInput"]["command"], "rm -f old.txt");
    assert_eq!(h["updatedInput"]["description"], "d");
    assert!(h.get("permissionDecision").is_none());

    let o = hook(&e, bash("find . -name '*.log' -delete"), None);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "ask");

    let o = hook(&e, bash("ls -la && cargo test"), None);
    assert!(o.status.success() && o.stdout.is_empty());

    let o = hook(&e, ev(&e, "PreToolUse", serde_json::json!({"tool_name": "Write", "tool_input": {"file_path": "x"}})), None);
    assert!(o.stdout.is_empty());

    std::fs::write(e.proj.join(".den.toml"), "[hook]\nopaque = \"deny\"\n").unwrap();
    let o = hook(&e, bash("git reset --hard"), None);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn hook_never_breaks_agent_on_bad_input() {
    let e = Env::new();
    let o = hook(&e, serde_json::json!({"nope": 1}), None);
    assert!(o.status.success() && o.stdout.is_empty());
}

#[test]
fn init_agent_claude_merges_settings() {
    let e = Env::new();
    let fake_home = e.root.join("fakehome");
    std::fs::create_dir_all(fake_home.join(".claude")).unwrap();
    let settings = fake_home.join(".claude/settings.json");
    std::fs::write(&settings, r#"{"model":"x","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"rtk hook claude"}]}]}}"#).unwrap();
    let run = |args: &[&str]| e.cmd(args).env("HOME", &fake_home).output().unwrap();
    assert!(run(&["init", "--agent", "claude"]).status.success());
    assert!(run(&["init", "--agent", "claude"]).status.success()); // idempotent
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(v["model"], "x");
    let pre = v["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(pre.len(), 2, "{pre:?}");
    assert_eq!(pre[0]["hooks"][0]["command"], "rtk hook claude");
    assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
    // the backup is the pre-den file, even after the second install
    let bak = std::fs::read_to_string(fake_home.join(".claude/settings.json.den-bak")).unwrap();
    assert!(!bak.contains("hook claude\"}]}],\"SessionStart") && !bak.contains("SessionStart"), "{bak}");
    assert!(run(&["init", "--agent", "claude", "--uninstall"]).status.success());
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(v["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
    assert!(v["hooks"].get("SessionStart").is_none());
}

#[test]
fn env_and_end() {
    let e = Env::new();
    let o = e.den(&["env", "--name", "alma"]);
    assert!(o.status.success());
    let script = format!("{}\necho n > made.txt; rm old.txt; echo b=$?", s(&o.stdout));
    let o2 = Command::new("bash").args(["-c", &script]).current_dir(&e.proj)
        .env("DEN_HOME", &e.home).env("DEN_CONFIG", e.root.join("global.toml")).env("DEN_TMP_ROOT", e.root.join("tmproot")).env("DEN_CONFIRM", "no")
        .output().unwrap();
    assert!(s(&o2.stdout).contains("b=1"));
    let id = e.session_dir().file_name().unwrap().to_string_lossy().into_owned();
    let o3 = e.den(&["end", &id]);
    assert!(s(&o3.stderr).contains("1 new file(s)"), "{}", s(&o3.stderr));
}

#[test]
fn tmp_dir_itself_protected_and_cleaned_with_session() {
    let e = Env::new();
    let o = e.run("touch $TMPDIR/x; rm -rf \"$TMPDIR\"; echo a=$?; rm -rf $TMPDIR/x; echo b=$?", "yes");
    let out = s(&o.stdout);
    assert!(out.contains("a=1") && out.contains("b=0"), "{out}");
    let real = e.session_dir().join("tmp").canonicalize().unwrap();
    std::fs::write(real.join("big"), vec![0u8; 4096]).unwrap();
    let o = e.den(&["clean", "--ended"]);
    assert!(o.status.success());
    assert!(!real.exists(), "external tmp should be removed with the session");
    assert!(e.root.join("tmproot").exists());
}

#[test]
fn tmp_root_empty_keeps_tmp_inside_session() {
    let e = Env::new();
    let o = e.cmd(&["run", "--", "bash", "-c", "echo $TMPDIR"]).env("DEN_TMP_ROOT", "").output().unwrap();
    let sd = e.session_dir();
    assert!(std::fs::symlink_metadata(sd.join("tmp")).unwrap().is_dir());
    assert!(s(&o.stdout).starts_with(&sd.canonicalize().unwrap().display().to_string()));
}

#[test]
fn claude_tmp_report_and_gc() {
    let e = Env::new();
    let ct = e.root.join("claudetmp");
    let old = ct.join("-Users-x-proj/11111111-2222-3333-4444-555555555555");
    let fresh = ct.join("-Users-x-proj/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    for d in [&old, &fresh] {
        std::fs::create_dir_all(d.join("tasks")).unwrap();
        std::fs::write(d.join("tasks/x.output"), "out").unwrap();
    }
    std::fs::write(ct.join("mr-desc.md"), "loose").unwrap();
    std::fs::create_dir_all(ct.join("bash-edit-diff")).unwrap();
    // Claude's per-session state at the root: old, fresh, and an old non-uuid one
    let st_old = ct.join("cache-break-state-11111111-2222-3333-4444-555555555555.json");
    let st_fresh = ct.join("cache-break-state-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.json");
    let st_odd = ct.join("cache-break-state-notes.json");
    for p in [&st_old, &st_fresh, &st_odd] {
        std::fs::write(p, "{}").unwrap();
    }
    // project dirs: empty and old, empty and fresh
    let (empty_old, empty_fresh) = (ct.join("-Users-x-gone"), ct.join("-Users-x-new"));
    std::fs::create_dir_all(&empty_old).unwrap();
    std::fs::create_dir_all(&empty_fresh).unwrap();
    // age the old ones: 5 days
    let t = std::time::SystemTime::now() - Duration::from_secs(5 * 86400);
    for p in [old.join("tasks/x.output"), old.join("tasks"), old.clone(), st_old.clone(), st_odd.clone(), empty_old.clone()] {
        std::fs::File::options().read(true).open(&p).ok();
        let f = std::fs::File::open(&p).unwrap();
        f.set_modified(t).ok();
    }
    let r = s(&e.den(&["claude-tmp", "--dry-run"]).stdout);
    assert!(r.contains("session dirs: 2"), "{r}");
    assert!(r.contains("would remove 1 idle session dir(s), 1 cache-break-state file(s), 1 empty project dir(s)"), "{r}");
    assert!(r.contains("mr-desc.md"), "{r}");
    assert!(old.exists() && st_old.exists() && empty_old.exists());
    let o = e.den(&["gc"]);
    assert!(s(&o.stdout).contains("removed 1 idle session dir(s), 1 cache-break-state"), "{}", s(&o.stdout));
    assert!(!old.exists() && fresh.exists());
    assert!(!st_old.exists() && st_fresh.exists() && st_odd.exists());
    assert!(!empty_old.exists() && empty_fresh.exists());
    assert!(ct.join("mr-desc.md").exists() && ct.join("bash-edit-diff").exists());
    // disabled via config
    std::fs::write(e.root.join("global.toml"), "[claude_tmp]\nclean = false\n").unwrap();
    std::fs::write(e.proj.join("dummy"), "").unwrap();
    let o = e.den(&["gc"]);
    assert!(!s(&o.stdout).contains("Claude tmp"), "{}", s(&o.stdout));
}

#[test]
fn claude_tmp_skips_running_session() {
    let e = Env::new();
    let sid = "99999999-8888-7777-6666-555555555555";
    let d = e.root.join("claudetmp/-p").join(sid);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("f"), "x").unwrap();
    let t = std::time::SystemTime::now() - Duration::from_secs(9 * 86400);
    for p in [d.join("f"), d.clone()] {
        std::fs::File::open(&p).unwrap().set_modified(t).ok();
    }
    // a live den session (this test process's pid) owns that Claude session
    let mut v = ev(&e, "SessionStart", serde_json::json!({}));
    v["session_id"] = serde_json::json!(sid);
    hook(&e, v, None);
    let meta = e.session_dir().join("meta.json");
    let mut m: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&meta).unwrap()).unwrap();
    m["pid"] = serde_json::json!(std::process::id());
    std::fs::write(&meta, m.to_string()).unwrap();
    e.den(&["gc"]);
    assert!(d.exists(), "dir of a running session must survive gc");
}

// ------------------------------------------------------------------ setup

/// `den init` on a machine with Claude Code and zsh sets every part up,
/// `den doctor` agrees, and `den init --uninstall` takes it all back out.
#[test]
fn init_sets_up_everything_and_doctor_checks_it() {
    let e = Env::new();
    let home = e.root.join("userhome");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".zshenv"), "export KEEP=1\n").unwrap();
    let bin_dir = Path::new(BIN).parent().unwrap();
    let run = |args: &[&str]| {
        e.cmd(args)
            .env("SHELL", "/bin/zsh")
            .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
            .output()
            .unwrap()
    };

    let o = run(&["doctor"]);
    assert_eq!(o.status.code(), Some(1), "{}", s(&o.stdout));

    let o = run(&["init"]);
    assert!(o.status.success(), "{}{}", s(&o.stdout), s(&o.stderr));
    let out = s(&o.stdout);
    for part in ["config", "shims", "claude", "shell", "skill"] {
        assert!(out.contains(&format!("  {part}")), "{part} in {out}");
    }
    assert!(home.join(".claude/settings.json").exists());
    assert!(std::fs::read_to_string(home.join(".zshenv")).unwrap().contains("shell-init.sh"));
    assert!(home.join(".claude/skills/den/SKILL.md").exists());
    assert!(home.join(".agents/skills/den/SKILL.md").exists());

    let o = run(&["doctor"]);
    let out = s(&o.stdout);
    assert_eq!(o.status.code(), Some(0), "{out}");
    assert!(!out.contains("!!") && !out.contains("--"), "{out}");

    // a config change the shell snippet hasn't picked up is reported
    std::fs::write(e.root.join("global.toml"), "[agents.foo]\nkey_env = \"FOO_ID\"\n").unwrap();
    let o = run(&["doctor"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(s(&o.stdout).contains("out of date"), "{}", s(&o.stdout));
    assert!(run(&["init", "shell"]).status.success());
    assert_eq!(run(&["doctor"]).status.code(), Some(0));

    let o = run(&["init", "--uninstall"]);
    assert!(o.status.success(), "{}", s(&o.stderr));
    assert_eq!(std::fs::read_to_string(home.join(".zshenv")).unwrap(), "export KEEP=1\n");
    assert!(!home.join(".claude/skills/den").exists());
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".claude/settings.json")).unwrap()).unwrap();
    assert!(v.get("hooks").is_none(), "{v}");
}

/// Skill goes to magpie's Library once magpie has taken it over.
#[test]
fn init_updates_the_skill_magpie_took_over() {
    let e = Env::new();
    let lib = e.root.join("userhome/.config/magpie/library/skills/den");
    std::fs::create_dir_all(&lib).unwrap();
    std::fs::write(lib.join("SKILL.md"), "old").unwrap();
    let o = e.cmd(&["init", "skill"]).output().unwrap();
    assert!(o.status.success(), "{}", s(&o.stderr));
    assert!(s(&o.stdout).contains("magpie"), "{}", s(&o.stdout));
    assert!(std::fs::read_to_string(lib.join("SKILL.md")).unwrap().contains("name: den"));
    assert!(!e.root.join("userhome/.agents/skills/den").exists());
}

#[test]
fn worktree_clean_removes_only_safe_agent_worktrees() {
    let e = Env::new();
    let wt = |n: &str| e.root.join(n);
    // the user's own worktree, made before any den session
    git(&e.proj, &["worktree", "add", "-q", "../mine", "-b", "mine"]);
    std::thread::sleep(Duration::from_millis(1100));
    let o = e.run(
        "set -e
         echo .env >> .git/info/exclude; echo target/ >> .git/info/exclude
         git worktree add -q ../wt1 -b a1
         git worktree add -q ../wt2 -b a2; echo x > ../wt2/new.txt
         git worktree add -q ../wt3 -b a3; echo s > ../wt3/.env; mkdir ../wt3/target; echo o > ../wt3/target/o
         git worktree add -q ../gone -b a4",
        "no",
    );
    assert!(o.status.success(), "{}", s(&o.stderr));
    std::fs::remove_dir_all(wt("gone")).unwrap();

    let l = s(&e.den(&["worktree"]).stdout);
    assert!(l.contains("1 uncommitted"), "{l}");
    assert!(l.contains("ignored files (.env)"), "{l}");
    assert!(l.contains("missing"), "{l}");

    // fresh: nothing removed under the default 7d, but the missing one is pruned
    let o = e.den(&["worktree", "--clean"]);
    assert!(o.status.success(), "{}", s(&o.stderr));
    assert!(wt("wt1").exists());
    let list = |e: &Env| {
        let o = Command::new("git").args(["worktree", "list"]).current_dir(&e.proj).output().unwrap();
        s(&o.stdout)
    };
    assert!(!list(&e).contains("/gone"), "{}", list(&e));

    let o = e.den(&["worktree", "--clean", "--older", "0s"]);
    let out = s(&o.stdout);
    assert!(!wt("wt1").exists(), "{out}");
    assert!(wt("wt2/new.txt").exists() && wt("wt3/.env").exists() && wt("mine").exists(), "{out}");
    assert!(out.contains("not made by an agent"), "{out}");
    // branch kept without --branches
    git(&e.proj, &["rev-parse", "--verify", "-q", "a1"]);

    let o = e.den(&["worktree", "--clean", "--older", "0s", "--any", "--branches"]);
    let out = s(&o.stdout);
    assert!(!wt("mine").exists(), "{out}");
    assert!(out.contains("branch mine deleted"), "{out}");
    assert!(wt("wt2/new.txt").exists() && wt("wt3/.env").exists(), "{out}");
}

#[test]
fn gc_cleans_agent_worktrees() {
    let e = Env::new();
    std::fs::write(e.root.join("global.toml"), "[worktree]\nexpire = \"0s\"\n").unwrap();
    let o = e.run("git worktree add -q ../wt1 -b a1", "no");
    assert!(o.status.success(), "{}", s(&o.stderr));
    let o = e.den(&["gc"]);
    assert!(s(&o.stdout).contains("removed 1 agent worktree"), "{}{}", s(&o.stdout), s(&o.stderr));
    assert!(!e.root.join("wt1").exists());
}

#[test]
fn branch_clean_deletes_only_safe_agent_branches_and_restores() {
    let e = Env::new();
    // the user's own branch, made before any den session
    git(&e.proj, &["branch", "mine"]);
    std::thread::sleep(Duration::from_millis(1100));
    let o = e.run(
        "set -e
         c() { git -c user.email=a@b -c user.name=t commit -q --allow-empty -m \"$1\"; }
         git branch a-merged
         git checkout -q -b a-work; c work; git checkout -q -
         git worktree add -q ../wt -b a-wt",
        "no",
    );
    assert!(o.status.success(), "{}", s(&o.stderr));
    let sha = |b: &str| {
        let o = Command::new("git").args(["rev-parse", b]).current_dir(&e.proj).output().unwrap();
        o.status.success().then(|| s(&o.stdout).trim().to_string())
    };
    let merged_sha = sha("a-merged").unwrap();

    let l = s(&e.den(&["branch"]).stdout);
    assert!(l.contains("1 commit(s) only here"), "{l}");
    assert!(l.contains("checked out"), "{l}");

    // fresh: nothing under the default 14d
    let o = e.den(&["branch", "--clean"]);
    assert!(s(&o.stdout).contains("deleted 0"), "{}", s(&o.stdout));

    let o = e.den(&["branch", "--clean", "--older", "0s"]);
    let out = s(&o.stdout);
    assert!(out.contains("deleted 1"), "{out}");
    assert!(sha("a-merged").is_none(), "{out}");
    for b in ["mine", "a-work", "a-wt"] {
        assert!(sha(b).is_some(), "{b} deleted: {out}");
    }

    let o = e.den(&["branch", "--restore", "a-merged"]);
    assert!(o.status.success(), "{}", s(&o.stderr));
    assert_eq!(sha("a-merged").as_deref(), Some(merged_sha.as_str()));
    // a second restore refuses: the branch exists
    assert!(!e.den(&["branch", "--restore", "a-merged"]).status.success());
}

#[test]
fn gc_cleans_branches_only_when_enabled() {
    let e = Env::new();
    let o = e.run("git branch a1", "no");
    assert!(o.status.success(), "{}", s(&o.stderr));
    let has = |e: &Env| Command::new("git").args(["rev-parse", "-q", "--verify", "a1"]).current_dir(&e.proj).status().unwrap().success();
    std::fs::write(e.root.join("global.toml"), "[branch]\nexpire = \"0s\"\n").unwrap();
    e.den(&["gc"]);
    assert!(has(&e));
    std::fs::write(e.root.join("global.toml"), "[branch]\nclean = true\nexpire = \"0s\"\n").unwrap();
    let o = e.den(&["gc"]);
    assert!(s(&o.stdout).contains("deleted 1 agent branch"), "{}", s(&o.stdout));
    assert!(!has(&e));
}

#[test]
fn show_git_lists_what_the_session_did_in_git() {
    let e = Env::new();
    // b.txt is committed, then left changed before the session
    std::fs::write(e.proj.join("b.txt"), "b").unwrap();
    git(&e.proj, &["add", "b.txt"]);
    git(&e.proj, &["-c", "user.email=a@b", "-c", "user.name=t", "commit", "-qm", "b"]);
    std::fs::write(e.proj.join("b.txt"), "b2").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let o = e.run(
        "set -e
         c() { git -c user.email=a@b -c user.name=t commit -qam \"$1\"; }
         echo more >> tracked.txt; c work
         git checkout -q -b a-feat
         echo again >> tracked.txt; c second
         git reset -q --hard HEAD~1
         git worktree add -q ../wt -b a-wt
         git clean -fq old.txt || true",
        "no",
    );
    assert!(o.status.success(), "{}", s(&o.stderr));
    let summary = s(&e.den(&["show", "last"]).stdout);
    assert!(summary.contains("2 file(s) changed") && summary.contains("--git"), "{summary}");
    let g = s(&e.den(&["show", "last", "--git"]).stdout);
    for want in [
        "M  +1 −1        tracked.txt",
        "b.txt  (already changed before the session)",
        "commit: work",
        "commit: second",
        "reset: moving to HEAD~1",
        "a-feat             00000000",
        "a-wt               00000000",
        "(worktree added)",
        "/wt",
        "git clean -fq old.txt",
    ] {
        assert!(g.contains(want), "missing {want:?}:\n{g}");
    }
    // the commit before the session is not listed
    assert!(!g.contains("commit: b\n"), "{g}");
    assert!(!g.contains("tmp dir"), "{g}");
}

#[test]
fn remembered_answer_covers_only_created_files_in_that_dir() {
    let e = Env::new();
    // big DIR: a dir with 25 new files; DEN_CONFIRM is the user's answer
    let o = e.run(
        "big() { mkdir -p $1; for i in $(seq 25); do touch $1/f$i; done; }
         mkdir out other
         big out/a; DEN_CONFIRM=session rm -r out/a; echo first=$?
         big out/b; rm -r out/b; echo same=$?
         big other/c; rm -r other/c; echo elsewhere=$?
         big out/d; rm -r out/d old.txt; echo existing=$?
         den=$(readlink $(command -v rm)); $den show last; $den forget last
         rm -r out/d; echo forgotten=$?",
        "no",
    );
    let out = s(&o.stdout);
    for want in ["first=0", "same=0", "elsewhere=1", "existing=1", "forgotten=1", "(whole session)", "forgot 1 "] {
        assert!(out.contains(want), "missing {want}: {out} {}", s(&o.stderr));
    }
    assert!(e.proj.join("old.txt").exists());
    let log = std::fs::read_to_string(e.session_dir().join("deletes.log")).unwrap();
    assert_eq!(log.matches("\"result\":\"remembered\"").count(), 1, "{log}");
    // still restorable
    assert_eq!(std::fs::read_to_string(e.session_dir().join("trash.jsonl")).unwrap().lines().count(), 2);
}

#[test]
fn answer_for_this_reply_ends_with_the_next_prompt() {
    let e = Env::new();
    let envf = e.root.join("claude-env.sh");
    hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "startup"})), Some(&envf));
    let del = |confirm: &str| {
        let script = format!(". {}; mkdir -p out/a; for i in $(seq 25); do touch out/a/f$i; done; rm -r out/a", envf.display());
        let mut c = Command::new("bash");
        c.args(["-c", &script])
            .current_dir(&e.proj)
            .env("DEN_HOME", &e.home)
            .env("DEN_CONFIG", e.root.join("global.toml"))
            .env("DEN_TMP_ROOT", e.root.join("tmproot"))
            .env("DEN_CONFIRM", confirm);
        c.output().unwrap().status.success()
    };
    let prompt = || hook(&e, ev(&e, "UserPromptSubmit", serde_json::json!({"prompt": "hi"})), None);
    assert!(prompt().stdout.is_empty()); // stdout would go into the model's context
    assert!(!del("no"));
    assert!(del("reply"));
    assert!(del("no"));
    prompt();
    assert!(!del("no"));
    // a session answer outlives the prompt, not the session
    assert!(del("session"));
    prompt();
    assert!(del("no"));
    hook(&e, ev(&e, "SessionEnd", serde_json::json!({"reason": "exit"})), None);
    assert!(!e.session_dir().join("grants.jsonl").exists());
}

#[test]
fn resume_after_gc_drops_the_old_sessions_env() {
    let e = Env::new();
    let dir = e.root.join("session-env");
    std::fs::create_dir_all(&dir).unwrap();
    let (f1, f2) = (dir.join("sessionstart-hook-1.sh"), dir.join("sessionstart-hook-2.sh"));
    let start = |f: &Path| hook(&e, ev(&e, "SessionStart", serde_json::json!({"source": "resume"})), Some(f));

    // first run: den was hook 2, and another hook's line is in that file too
    start(&f2);
    let old = e.session_dir();
    let other = "export OTHER='1'\n";
    std::fs::write(&f2, std::fs::read_to_string(&f2).unwrap() + other).unwrap();
    // a second start of the same session adds nothing
    let before = std::fs::read_to_string(&f2).unwrap();
    start(&f2);
    assert_eq!(std::fs::read_to_string(&f2).unwrap(), before);

    // the session is collected; den is hook 1 now
    std::fs::remove_dir_all(&old).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    start(&f1);
    let new = e.session_dir();
    assert_ne!(old, new);
    let o = Command::new("bash")
        .args(["-c", &format!(". {}; . {}; echo $DEN_SESSION_DIR; echo x > $TMPDIR/f && echo wrote=$OTHER", f1.display(), f2.display())])
        .output()
        .unwrap();
    let out = s(&o.stdout);
    assert!(out.contains(new.to_str().unwrap()) && out.contains("wrote=1"), "{out} {}", s(&o.stderr));
}

#[test]
fn clean_blocked_carries_out_stopped_deletes() {
    let e = Env::new();
    let out = e.root.join("outside");
    for d in ["junk", "changed", "repo/.git", "empty"] {
        std::fs::create_dir_all(out.join(d)).unwrap();
    }
    for f in ["junk/a", "changed/a", "repo/a"] {
        std::fs::write(out.join(f), "x").unwrap();
    }
    std::thread::sleep(Duration::from_millis(1100));
    // outside = deny; old.txt = asked, refused
    e.run("for d in junk changed repo; do rm -r ../outside/$d; done; rm ../outside/junk/a; rmdir ../outside/empty; rm old.txt", "no");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(out.join("changed/a"), "new").unwrap();
    std::fs::write(out.join("empty/now-used"), "x").unwrap();
    let id = e.session_dir().file_name().unwrap().to_string_lossy().into_owned();
    let clean = |args: &[&str], confirm: &str| {
        let mut c = e.cmd(&["clean", "--blocked"]);
        c.args(args).env("DEN_CONFIRM", confirm).output().unwrap()
    };

    let o = clean(&["--ended", "--dry-run"], "yes");
    let t = s(&o.stdout);
    assert!(t.contains("1 blocked delete(s)") && t.contains("changed since") && t.contains(".git inside"), "{t}");
    assert!(t.contains("no longer empty") && t.contains("--refused"), "{t}");
    // started less than 7d ago: not selected
    assert!(s(&clean(&["--older", "7d"], "yes").stdout).contains("from 0 session(s)"));
    // the user says no
    assert_eq!(clean(&[&id], "no").status.code(), Some(1));
    assert!(out.join("junk/a").exists());

    let o = clean(&["--older", "0s"], "yes");
    assert!(o.status.success(), "{}{}", s(&o.stdout), s(&o.stderr));
    assert!(!out.join("junk").exists());
    for keep in ["changed/a", "repo/a", "empty/now-used"] {
        assert!(out.join(keep).exists(), "{keep}");
    }
    assert!(e.proj.join("old.txt").exists());
    assert!(e.home.join("sessions").join(&id).exists());

    let o = clean(&[&id, "--refused"], "yes");
    assert!(!e.proj.join("old.txt").exists(), "{}{}", s(&o.stdout), s(&o.stderr));

    // both are restorable, also after the blocked session itself is gone
    assert!(e.den(&["clean", &id]).status.success());
    for p in [e.proj.join("old.txt"), out.join("junk")] {
        assert!(e.den(&["restore", p.to_str().unwrap()]).status.success());
        assert!(p.exists());
    }
    assert!(!e.den(&["clean", &id, "--dry-run"]).status.success()); // needs --blocked
}
