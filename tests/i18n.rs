//! Traductions : chaque langue a toutes les clés, et toutes les clés utilisées par le code existent.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn keys(path: &Path) -> BTreeSet<String> {
    let text = std::fs::read_to_string(path).unwrap();
    text.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('=')).map(|(k, _)| k.trim().to_string()).collect()
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn every_language_has_every_key() {
    let en = keys(&root().join("assets/lang/en.txt"));
    for e in std::fs::read_dir(root().join("assets/lang")).unwrap().flatten() {
        let f = e.path();
        if f.extension().is_none_or(|x| x != "txt") {
            continue;
        }
        let k = keys(&f);
        let missing: Vec<_> = en.difference(&k).collect();
        let extra: Vec<_> = k.difference(&en).collect();
        assert!(missing.is_empty() && extra.is_empty(), "{} : manque {missing:?}, en trop {extra:?}", f.display());
    }
}

#[test]
fn every_key_used_in_the_code_exists() {
    let en = keys(&root().join("assets/lang/en.txt"));
    let mut files = Vec::new();
    rust_files(&root().join("src"), &mut files);
    let mut unknown = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        // Toute chaîne qui a la forme d'une clé (`m.fullscreen`, `c.t_wav16`…) doit exister.
        let mut rest = text.as_str();
        while let Some(i) = rest.find('"') {
            let after = &rest[i + 1..];
            let Some(j) = after.find('"') else { break };
            let s = &after[..j];
            let shaped = s.len() > 2 && s.len() < 40 && s.contains('.') && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.');
            let prefix = matches!(s.split('.').next(), Some("m" | "c" | "t" | "av" | "p" | "sec" | "a" | "s" | "x" | "b" | "about"));
            if shaped && prefix && !en.contains(s) {
                unknown.push(format!("{} : {s}", f.display()));
            }
            rest = &after[j + 1..];
        }
    }
    assert!(unknown.is_empty(), "clés inconnues : {unknown:#?}");
}
