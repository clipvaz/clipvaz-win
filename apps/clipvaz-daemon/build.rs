include!("../../packaging/windows/embed_icon.rs");

fn main() {
    #[cfg(target_os = "windows")]
    embed_windows_icon();
}
