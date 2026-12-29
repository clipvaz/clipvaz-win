include!("../../packaging/windows/embed_icon.rs");

fn main() {
    #[cfg(target_os = "windows")]
    {
        let manifest =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("clipvaz-ui.manifest");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
        embed_windows_icon();
    }
}
