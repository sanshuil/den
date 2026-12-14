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
            .env("DEN_TMP_ROOT", self.root.join("tmproot"))
            .env("DEN_CLAUDE_TMP", self.root.join("claudetmp"))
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
fn hook_pre_tool_use_rewrites_and_asks() {
    let e = Env::new();
    let bash = |c: &str| ev(&e, "PreToolUse", serde_json::json!({"tool_name": "Bash", "tool_input": {"command": c, "description": "d"}}));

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
    assert!(fake_home.join(".claude/settings.json.den-bak").exists());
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
    // age the old one: 5 days
    let t = std::time::SystemTime::now() - Duration::from_secs(5 * 86400);
    for p in [old.join("tasks/x.output"), old.join("tasks"), old.clone()] {
        std::fs::File::options().read(true).open(&p).ok();
        let f = std::fs::File::open(&p).unwrap();
        f.set_modified(t).ok();
    }
    let r = s(&e.den(&["claude-tmp", "--dry-run"]).stdout);
    assert!(r.contains("session dirs: 2") && r.contains("would remove 1"), "{r}");
    assert!(r.contains("mr-desc.md"), "{r}");
    assert!(old.exists());
    let o = e.den(&["gc"]);
    assert!(s(&o.stdout).contains("1 idle Claude tmp"), "{}", s(&o.stdout));
    assert!(!old.exists() && fresh.exists());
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
