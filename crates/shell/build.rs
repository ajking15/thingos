fn main() {
    // Embed icons and the bundled font into the binary so the device needs no
    // asset files next to it (the shell runs from /usr/bin on a read-only rootfs).
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config).expect("failed to compile ui/main.slint");
    println!("cargo:rerun-if-changed=ui");
}
