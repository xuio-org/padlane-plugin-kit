//! The broken plugin as a bundle, and how to ask for one of its classes.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use padlane_plugin_test::{Host, Render};

/// The built tool.
pub const TOOL: &str = env!("CARGO_BIN_EXE_plugin-test");

/// `Broken.vst3`, made from the example that `cargo test` has built.
pub fn broken() -> &'static Path {
    static BUNDLE: OnceLock<PathBuf> = OnceLock::new();
    BUNDLE.get_or_init(|| {
        let library = Path::new(TOOL).with_file_name("examples").join("libbroken.dylib");
        assert!(library.exists(), "{} is missing: run the whole crate with `cargo test -p padlane-plugin-test`", library.display());
        // One folder per test program, since they may run at the same time.
        let program = std::env::current_exe().unwrap();
        let bundle = Path::new(env!("CARGO_TARGET_TMPDIR")).join(program.file_name().unwrap()).join("Broken.vst3");
        let code = bundle.join("Contents/MacOS");
        std::fs::create_dir_all(&code).unwrap();
        // A new file instead of new content in the old one: macOS remembers the signature of loaded files.
        std::fs::copy(library, code.join("new")).unwrap();
        std::fs::rename(code.join("new"), code.join("broken")).unwrap();
        let info = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>broken</string>\
                    <key>CFBundleIdentifier</key><string>org.example.broken</string><key>CFBundlePackageType</key><string>BNDL</string></dict></plist>\n";
        std::fs::write(bundle.join("Contents/Info.plist"), info).unwrap();
        bundle
    })
}

pub fn host() -> Host {
    Host::load(broken()).unwrap()
}

/// The usual render, with this class.
pub fn with(class: &str) -> Render {
    Render { class: Some(class.into()), ..Render::default() }
}

/// The library of the demo plugin, without a bundle.
pub fn demo() -> PathBuf {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).parent().unwrap();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo/Cargo.toml");
    let done = Command::new(env!("CARGO")).args(["build", "--offline", "--manifest-path"]).arg(manifest).arg("--target-dir").arg(target).output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    target.join("debug/libdemo.dylib")
}
