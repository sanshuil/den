//! den's modules are layers; each may only use the ones below it:
//!   config, util  <  session  <  recovery  <  guard  <  agent
//! (see the doc comment in src/session/mod.rs)

use std::path::Path;

const ORDER: &[&str] = &["session", "recovery", "guard", "agent"];

fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push((p.display().to_string(), std::fs::read_to_string(&p).unwrap()));
        }
    }
}

#[test]
fn layers_only_use_the_ones_below() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = Vec::new();
    // config.rs and util.rs are the base: they use no layer at all
    let mut rules: Vec<(String, &[&str])> = vec![("config.rs".into(), ORDER), ("util.rs".into(), ORDER)];
    for (i, l) in ORDER.iter().enumerate() {
        rules.push((format!("{l}/"), &ORDER[i + 1..]));
    }
    let mut files = Vec::new();
    sources(&src, &mut files);
    for (path, text) in &files {
        let rel = path.strip_prefix(&format!("{}/", src.display())).unwrap();
        let Some((_, forbidden)) = rules.iter().find(|(p, _)| rel == p || rel.starts_with(p.as_str())) else {
            continue;
        };
        for layer in *forbidden {
            for (n, line) in text.lines().enumerate() {
                if line.contains(&format!("crate::{layer}::")) || line.contains(&format!("crate::{layer};")) {
                    bad.push(format!("{rel}:{}: uses {layer}: {}", n + 1, line.trim()));
                }
            }
        }
    }
    assert!(bad.is_empty(), "layer rule broken:\n{}", bad.join("\n"));
}
