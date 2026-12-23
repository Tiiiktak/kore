use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let env_ui = env::var("KORE_V2_WEB_HTML").ok().map(PathBuf::from);
    let full_ui = manifest_dir.join("../../web/dist/index.html");
    let v1_ui = manifest_dir.join("../../../src/kore/workbench/web/dist/index.html");

    println!("cargo:rerun-if-env-changed=KORE_V2_WEB_HTML");
    println!("cargo:rerun-if-changed={}", v1_ui.display());
    println!("cargo:rerun-if-changed={}", full_ui.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target = out_dir.join("embedded_workbench.html");

    // Default to the full 1:1 v0.8.2 workbench UI (`src/kore/workbench/web/dist/index.html`)
    // when built, with `KORE_V2_WEB_HTML` override and `v2/web/dist/index.html` fallback.
    let chosen = env_ui
        .filter(|p| p.is_file())
        .or_else(|| v1_ui.is_file().then_some(v1_ui))
        .or_else(|| full_ui.is_file().then_some(full_ui));
    let html = match chosen {
        Some(p) => fs::read_to_string(&p).expect("read embedded workbench HTML"),
        None => "<!doctype html><html><head><meta charset=\"utf-8\"><title>Kore v2.1</title></head><body><h1>Kore v2.1 Daemon</h1><p>Build <code>v2/web</code> for the full web workbench UI.</p></body></html>".to_string(),
    };
    fs::write(&target, html).expect("write embedded_workbench.html");
}
