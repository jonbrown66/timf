fn main() {
    if std::env::var_os("CARGO_FEATURE_VULKAN").is_some() {
        // Keep the CPU path working where the Vulkan loader is absent.
        println!("cargo:rustc-link-arg=/DELAYLOAD:vulkan-1.dll");
        println!("cargo:rustc-link-lib=delayimp");
    }
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");
    embed_resource::compile("app.rc", embed_resource::NONE)
        .manifest_required()
        .expect("failed to compile and embed app.rc resources");
}
