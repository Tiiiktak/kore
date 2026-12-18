use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let env_ui = env::var("KORE_V2_WEB_HTML").ok().map(PathBuf::from);
    let full_ui = manifest_dir.join("../../web/dist/index.html");
    let v1_ui = manifest_dir.join("../../../src/kore/workbench/web/dist/index.html");
    let dev_ui = manifest_dir.join("../../web-dev/index.html");

    println!("cargo:rerun-if-env-changed=KORE_V2_WEB_HTML");
    println!("cargo:rerun-if-changed={}", full_ui.display());
    println!("cargo:rerun-if-changed={}", dev_ui.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target = out_dir.join("embedded_workbench.html");

    let chosen = env_ui
        .filter(|p| p.is_file())
        .or_else(|| full_ui.is_file().then_some(full_ui))
        .or_else(|| v1_ui.is_file().then_some(v1_ui))
        .unwrap_or(dev_ui);
    let html = fs::read_to_string(&chosen).expect("read embedded workbench HTML");
    fs::write(&target, html).expect("write embedded_workbench.html");
}
