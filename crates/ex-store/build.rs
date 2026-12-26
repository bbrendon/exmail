//! `sqlx::migrate!("./migrations")` reads the folder when the crate is compiled. Rustc learns of the files it
//! found, but not of the folder: a migration that is added (or removed, or renamed) with no other change to this
//! crate would not be compiled in until something else rebuilds the crate. Cargo scans a watched folder as a whole.

fn main() {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=build.rs");
}
