// Build an embedded Metal library when the optional Xcode component is installed.
// Command Line Tools alone can still build Termy using Metal's source compiler.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/render/shaders.metal");
    println!("cargo:rerun-if-env-changed=TERMY_METAL");
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    println!("cargo:rustc-check-cfg=cfg(termy_metallib)");
    let mode = env::var("TERMY_METAL").unwrap_or_default();
    if mode == "source" {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let air = out.join("termy.air");
    let library = out.join("termy.metallib");
    let tool = |name: &str| {
        let mut cmd = Command::new("xcrun");
        cmd.args(["--sdk", "macosx", name]);
        cmd
    };
    if !tool("metal")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        assert!(
            mode != "required",
            "Install the Metal Toolchain with xcodebuild -downloadComponent MetalToolchain"
        );
        println!("cargo:warning=Metal compiler unavailable, using runtime shaders");
        return;
    }
    assert!(
        tool("metal")
            .args([
                "-mmacosx-version-min=15.0",
                "-c",
                "src/render/shaders.metal",
                "-o"
            ])
            .arg(&air)
            .status()
            .unwrap()
            .success(),
        "compiling Metal shaders"
    );
    assert!(
        tool("metallib")
            .arg(&air)
            .arg("-o")
            .arg(library)
            .status()
            .unwrap()
            .success(),
        "linking Metal shaders"
    );
    println!("cargo:rustc-cfg=termy_metallib");
}
