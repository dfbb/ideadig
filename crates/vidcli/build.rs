use std::fs;
use std::path::Path;

fn main() {
    let js_rs = Path::new("third_party/rdlp/src/js.rs");
    println!("cargo:rerun-if-changed=third_party/rdlp/src/js.rs");
    println!("cargo:rerun-if-changed=patches/rdlp/0001-vidcli-hooks.patch");

    let content = fs::read_to_string(js_rs).unwrap_or_else(|err| {
        panic!(
            "Failed to read {}: {err}\nRun `./scripts/setup-submodules.sh` to initialize submodules and apply the vidcli rdlp patch.",
            js_rs.display()
        )
    });

    if !content.contains("pub trait JsRunner") {
        panic!(
            "third_party/rdlp does not have the vidcli hooks patch applied.\nRun `./scripts/setup-submodules.sh` first."
        );
    }
}
