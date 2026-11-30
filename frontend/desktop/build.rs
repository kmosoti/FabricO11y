use std::{fs, path::Path};

fn main() {
    let entry = Path::new("../evidence-desk/dist-desktop/index.html");
    println!("cargo:rerun-if-changed={}", entry.display());
    let html =
        fs::read_to_string(entry).expect("build the Evidence desk with npm run build:desktop");
    assert!(
        html.contains(r#"<meta name="fabric-profile" content="desktop""#),
        "the desktop shell requires desktop-mode Evidence desk assets"
    );
    let manifest = tauri_build::AppManifest::new().commands(&["query"]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("desktop manifest");
}
