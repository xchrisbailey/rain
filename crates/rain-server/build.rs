use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=helper/eventkit_helper.swift");
    println!("cargo:rerun-if-changed=helper/Info.plist");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let swift_src = manifest_dir.join("helper").join("eventkit_helper.swift");
    let info_plist = manifest_dir.join("helper").join("Info.plist");
    let helper_bin = out_dir.join("rain-eventkit-helper");

    let status = Command::new("swiftc")
        .args([
            "-swift-version",
            "5",
            "-O",
            "-framework",
            "EventKit",
            "-framework",
            "Foundation",
            "-framework",
            "CoreGraphics",
            "-Xlinker",
            "-sectcreate",
            "-Xlinker",
            "__TEXT",
            "-Xlinker",
            "__info_plist",
            "-Xlinker",
        ])
        .arg(&info_plist)
        .arg(&swift_src)
        .arg("-o")
        .arg(&helper_bin)
        .status()
        .expect("failed to invoke swiftc to compile rain-eventkit-helper");

    if !status.success() {
        panic!("swiftc failed compiling rain-eventkit-helper with status {status}");
    }
}
