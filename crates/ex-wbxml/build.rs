//! Generates the ActiveSync WBXML code-page tables from `data/wbxml-codepages.tsv`
//! (a copy of `analysis/schemas/activesync/wbxml-codepages.tsv`, the source of truth).

use std::{collections::BTreeMap, env, fmt::Write as _, fs, path::PathBuf};

fn const_name(tag: &str) -> Option<String> {
    if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let chars: Vec<char> = tag.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '-' {
            out.push('_');
            continue;
        }
        if i > 0 && c.is_ascii_uppercase() && chars[i - 1] != '-' {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_lower) {
                out.push('_');
            }
        }
        out.push(c.to_ascii_uppercase());
    }
    if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    Some(out)
}

fn main() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let tsv = dir.join("data/wbxml-codepages.tsv");
    println!("cargo:rerun-if-changed={}", tsv.display());
    println!("cargo:rerun-if-changed=build.rs");
    let text = fs::read_to_string(&tsv).expect("read wbxml-codepages.tsv");

    // page -> (namespace, [(token, name)])
    let mut pages: BTreeMap<u8, (String, Vec<(u8, String)>)> = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        if n == 0 || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        assert!(cols.len() >= 5, "bad tsv line {}", n + 1);
        let page: u8 = cols[0].parse().expect("page");
        let token: u8 = cols[4].trim().parse().expect("token");
        assert!((5..=0x3f).contains(&token), "token out of range on line {}", n + 1);
        let entry = pages.entry(page).or_insert_with(|| (cols[1].to_owned(), Vec::new()));
        entry.1.push((token, cols[2].to_owned()));
    }

    let mut out = String::new();
    out.push_str("/// `(page, namespace, [(token, tag name)])`, sorted by page and token.\n");
    out.push_str("#[allow(clippy::type_complexity)]\npub(crate) static PAGES: &[(u8, &str, &[(u8, &str)])] = &[\n");
    for (page, (ns, tags)) in &pages {
        let mut tags = tags.clone();
        tags.sort();
        let _ = write!(out, "    ({page}, {ns:?}, &[");
        for (t, name) in &tags {
            let _ = write!(out, "({t}, {name:?}), ");
        }
        out.push_str("]),\n");
    }
    out.push_str("];\n\n");

    out.push_str("/// Typed constants for every tag, one module per code page.\npub mod tags {\n    use crate::Tag;\n");
    for (page, (ns, tags)) in &pages {
        let mut module = ns.trim_end_matches(':').to_ascii_lowercase();
        if module == "move" {
            module.push('_'); // `move` is a keyword
        }
        let _ = writeln!(out, "    /// Code page {page}, namespace `{ns}`.\n    pub mod {module} {{\n        use super::Tag;\n        pub const PAGE: u8 = {page};");
        let mut seen = std::collections::HashSet::new();
        let mut sorted = tags.clone();
        sorted.sort();
        for (t, name) in &sorted {
            if let Some(c) = const_name(name)
                && seen.insert(c.clone()) && c != "PAGE" {
                    let _ = writeln!(out, "        pub const {c}: Tag = Tag::new({page}, {t});");
                }
        }
        out.push_str("    }\n");
    }
    out.push_str("}\n");
    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("tables.rs"), out).unwrap();
}
