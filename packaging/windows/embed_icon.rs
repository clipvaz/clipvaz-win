#[cfg(target_os = "windows")]
fn find_rc_exe() -> Option<std::path::PathBuf> {
    let direct = std::path::PathBuf::from("rc.exe");
    if std::process::Command::new(&direct)
        .arg("/?")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
    {
        return Some(direct);
    }
    let pf86 = std::env::var_os("ProgramFiles(x86)")?;
    let kits = std::path::PathBuf::from(pf86)
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut versions: Vec<_> = std::fs::read_dir(kits)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    versions.sort();
    for ver in versions.into_iter().rev() {
        let candidate = ver.join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn embed_windows_icon() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/windows");
    let rc_file = root.join("clipvaz.rc");
    let ico_file = root.join("clipvaz.ico");
    println!("cargo:rerun-if-changed={}", rc_file.display());
    println!("cargo:rerun-if-changed={}", ico_file.display());
    if !rc_file.is_file() || !ico_file.is_file() {
        println!("cargo:warning=clipvaz.ico or clipvaz.rc missing; skipping exe icon embed");
        return;
    }
    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=rc.exe not found; skipping exe icon embed");
        return;
    };
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("clipvaz.res");
    let status = std::process::Command::new(rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_file)
        .status()
        .expect("run rc.exe");
    assert!(status.success(), "rc.exe failed to compile clipvaz.rc");
    println!("cargo:rustc-link-arg={}", res_path.display());
}
