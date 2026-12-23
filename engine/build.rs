use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/screen_macos.m");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    println!("cargo:rerun-if-env-changed=SDKROOT");
    println!("cargo:rerun-if-env-changed=CC");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let obj = out_dir.join("screen_macos.o");
    let lib = out_dir.join("libduodeck_screen.a");

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        other => panic!("unsupported macOS arch: {other:?}"),
    };
    // The packaged desktop app targets macOS 14.0 (Info.plist LSMinimumSystemVersion = 14.0),
    // but respect MACOSX_DEPLOYMENT_TARGET when set and weak-link ScreenCaptureKit.
    let deployment_target =
        env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "14.0".to_owned());
    let cc = env::var("CC").unwrap_or_else(|_| "clang".to_owned());

    let mut cmd = Command::new(&cc);
    cmd.args([
        "-c",
        "-fobjc-arc",
        "-O2",
        "-Wall",
        "-Wextra",
        "-Wno-unused-parameter",
        &format!("-mmacosx-version-min={deployment_target}"),
        "-arch",
        arch,
    ]);
    if let Ok(sdk) = env::var("SDKROOT")
        && !sdk.is_empty()
    {
        cmd.args(["-isysroot", &sdk]);
    }
    let status = cmd
        .arg("src/screen_macos.m")
        .arg("-o")
        .arg(&obj)
        .status()
        .expect("failed to invoke C/ObjC compiler");
    assert!(
        status.success(),
        "{cc} failed to compile src/screen_macos.m"
    );

    let status = Command::new("ar")
        .args(["rcs"])
        .arg(&lib)
        .arg(&obj)
        .status()
        .expect("failed to invoke ar");
    assert!(status.success(), "ar failed to archive libduodeck_screen.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=duodeck_screen");
    // Weak-link ScreenCaptureKit so loading on older macOS versions degrades cleanly.
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
    for framework in [
        "VideoToolbox",
        "CoreMedia",
        "CoreVideo",
        "CoreGraphics",
        "Foundation",
        "AVFoundation",
        "AppKit",
        "CoreImage",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
