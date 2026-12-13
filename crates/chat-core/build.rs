// Embed the ordered SQL files. Adding one migration must never renumber a
// production database because a file was missing or two branches used one ID.
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=migrations");
    let mut files: Vec<_> = fs::read_dir("migrations")
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".sql"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "missing chat-core migrations");
    let mut source = String::from("&[\n");
    for (i, name) in files.iter().enumerate() {
        let expected = format!("{:04}_", i + 1);
        assert!(
            name.starts_with(&expected),
            "expected migration {expected}*.sql, found {name}"
        );
        source.push_str(&format!(
            "include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/migrations/\", {name:?})),\n"
        ));
    }
    source.push(']');
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("migrations.rs"), source).unwrap();
}
