use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // Canonical workbench UI is `src/kore/workbench/web`; its build output is committed
    // at `src/kore/workbench/index.html` (see docs/adr/0001-kore-084-baseline.md).
    // Embed the committed bundle by default for deterministic builds; allow an explicit
    // `KORE_V2_WEB_HTML` override (e.g. a fresh local build) and fail loudly otherwise.
    let override_ui = env::var("KORE_V2_WEB_HTML")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let committed_ui = manifest_dir.join("../../../src/kore/workbench/index.html");

    println!("cargo:rerun-if-env-changed=KORE_V2_WEB_HTML");
    println!("cargo:rerun-if-changed={}", committed_ui.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target = out_dir.join("embedded_workbench.html");

    let chosen = match override_ui {
        Some(p) => {
            if !p.is_file() {
                panic!(
                    "KORE_V2_WEB_HTML={} does not exist (set it to a built workbench index.html)",
                    p.display()
                );
            }
            p
        }
        None => {
            if !committed_ui.is_file() {
                panic!(
                    "missing committed workbench bundle at {}; build src/kore/workbench/web \
                     (npm run build) and copy dist/index.html to src/kore/workbench/index.html, \
                     or set KORE_V2_WEB_HTML",
                    committed_ui.display()
                );
            }
            committed_ui
        }
    };

    let bytes = fs::read(&chosen).unwrap_or_else(|e| {
        panic!("read embedded workbench HTML {}: {e}", chosen.display())
    });
    if bytes.is_empty() {
        panic!(
            "embedded workbench HTML {} is empty",
            chosen.display()
        );
    }
    fs::write(&target, bytes).expect("write embedded_workbench.html");
}
