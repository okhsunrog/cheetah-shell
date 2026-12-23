use std::{env, path::PathBuf, process::Command};

fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("slint-project.json", config).expect("compile shell UI");
    if env::var_os("CARGO_FEATURE_PHONE").is_some() {
        shaders();
    }
}

/// GLSL to SPIR-V with glslangValidator from PATH (`nix develop` has it).
fn shaders() {
    const DIR: &str = "src/vulkan/shaders";
    println!("cargo:rerun-if-changed={DIR}");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    for name in [
        "quad.vert",
        "texture.frag",
        "video.frag",
        "solid.frag",
        "card.frag",
        "opening.frag",
        "handle.frag",
        "blur.frag",
        "shrink.frag",
        "grow.frag",
        "glass.frag",
        "frost.frag",
        "frost_edge.frag",
    ] {
        let status = Command::new("glslangValidator")
            .args(["--quiet", "--target-env", "vulkan1.3"])
            .arg(format!("-I{DIR}"))
            .arg("-o")
            .arg(out.join(format!("{name}.spv")))
            .arg(format!("{DIR}/{name}"))
            .status()
            .expect("glslangValidator is missing");
        assert!(status.success(), "{name} does not compile");
    }
}
