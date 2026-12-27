//! Traductions : chaque langue a toutes les clés (sans doublon, avec les mêmes paramètres `{...}`), et toutes les clés utilisées par le code existent.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn entries(path: &Path) -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(path).unwrap();
    let mut map = BTreeMap::new();
    for (idx, line) in text.lines().enumerate() {
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim().to_string();
        assert!(map.insert(k.clone(), v.to_string()).is_none(), "{}:{} : clé en double « {k} »", path.display(), idx + 1);
    }
    map
}

fn placeholders(s: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        let after = &rest[i + 1..];
        let Some(j) = after.find('}') else { break };
        let name = &after[..j];
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            out.insert(name.to_string());
        }
        rest = &after[j + 1..];
    }
    out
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
    let en = entries(&root().join("assets/lang/en.txt"));
    let en_keys: BTreeSet<_> = en.keys().cloned().collect();
    for e in std::fs::read_dir(root().join("assets/lang")).unwrap().flatten() {
        let f = e.path();
        if f.extension().is_none_or(|x| x != "txt") {
            continue;
        }
        let lang = entries(&f);
        let k: BTreeSet<_> = lang.keys().cloned().collect();
        let missing: Vec<_> = en_keys.difference(&k).collect();
        let extra: Vec<_> = k.difference(&en_keys).collect();
        assert!(missing.is_empty() && extra.is_empty(), "{} : manque {missing:?}, en trop {extra:?}", f.display());
        for (key, en_val) in &en {
            let p_en = placeholders(en_val);
            let p_lang = placeholders(&lang[key]);
            assert_eq!(p_en, p_lang, "{} ({key}) : paramètres divergents", f.display());
        }
    }
}

#[test]
fn every_key_used_in_the_code_exists() {
    let en = entries(&root().join("assets/lang/en.txt"));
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
            let prefix = matches!(s.split('.').next(), Some("m" | "c" | "t" | "av" | "p" | "sec" | "a" | "s" | "x" | "b" | "about" | "assoc"));
            if shaped && prefix && !en.contains_key(s) {
                unknown.push(format!("{} : {s}", f.display()));
            }
            rest = &after[j + 1..];
        }
    }
    assert!(unknown.is_empty(), "clés inconnues : {unknown:#?}");
}
