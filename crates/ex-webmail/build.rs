//! Picks the front-end bundle to embed: `webmail/dist` (built with `npm run build`) when it holds an `index.html`,
//! else the committed placeholder, so the crate builds in a checkout without npm (and in `verify-subset.sh`).

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let root = manifest.join("../../webmail");
    let dist = root.join("dist");
    let placeholder = root.join("placeholder");
    // Cargo scans a watched directory as a whole. A watched path that does not exist would rerun this script (and
    // rebuild the crate) on every build, so a missing `dist` is noticed through `webmail/` instead.
    println!("cargo:rerun-if-changed={}", placeholder.display());
    let chosen = if dist.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", dist.display());
        dist
    } else {
        println!("cargo:rerun-if-changed={}", root.display());
        placeholder
    };
    let chosen = chosen.canonicalize().unwrap_or(chosen);
    println!("cargo:rustc-env=EXMAIL_WEBMAIL_BUNDLE={}", chosen.display());
}
