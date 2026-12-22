//! Compiles the GLSL with glslangValidator from PATH.
use std::{env, path::PathBuf, process::Command};
fn main() {
    println!("cargo:rerun-if-changed=shaders");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let run = |src: &str, name: &str, define: &[&str]| {
        let status = Command::new("glslangValidator")
            .args(["--target-env", "vulkan1.3", "-Ishaders", "-o"])
            .arg(out.join(name))
            .args(define)
            .arg(format!("shaders/{src}"))
            .stdout(std::process::Stdio::null())
            .status()
            .expect("glslangValidator is missing");
        assert!(status.success(), "{src}");
    };
    for f in [
        "quad.vert",
        "layer.frag",
        "solid.frag",
        "handle_tex.frag",
        "handle_tile.frag",
        "pattern.frag",
        "down.frag",
        "gauss.frag",
        "blur.comp",
    ] {
        run(f, &format!("{f}.spv"), &[]);
    }
    run("plain.frag", "plain16.frag.spv", &["-DPREC=mediump"]);
    run("plain.frag", "plain32.frag.spv", &["-DPREC=highp"]);
}
