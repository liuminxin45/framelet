fn main() {
    if let Err(e) = build() {
        eprintln!("Framelet resource build failed: {e}");
        std::process::exit(1);
    }
}

fn sdk_version_key(name: &str) -> Vec<u32> {
    name.split('.').map(|s| s.parse().unwrap_or(0)).collect()
}

fn build() -> Result<(), Box<dyn std::error::Error>> {
    use std::{path::PathBuf, process::Command};
    let root =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR missing")?);
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR missing")?);
    let output = out_dir.join("framelet.res");
    let sdk = if let Some(p) = std::env::var_os("WindowsSdkDir") {
        PathBuf::from(p)
    } else {
        PathBuf::from(std::env::var_os("ProgramFiles(x86)").ok_or("Windows SDK required")?)
            .join("Windows Kits/10")
    };
    let arch_dir = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };
    let mut candidates: Vec<(Vec<u32>, PathBuf)> = std::fs::read_dir(sdk.join("bin"))?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let arch_rc = e.path().join(arch_dir).join("rc.exe");
            let rc = if arch_rc.is_file() {
                arch_rc
            } else {
                e.path().join("x64/rc.exe")
            };
            rc.is_file().then(|| (sdk_version_key(&name), rc))
        })
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    let rc = &candidates
        .last()
        .ok_or("Install Windows SDK resource compiler (rc.exe)")?
        .1;

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let major = std::env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "0".into());
    let minor = std::env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "0".into());
    let patch = std::env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".into());
    let manifest_src = std::fs::read_to_string(root.join("assets/framelet.manifest"))?;
    let manifest_gen = manifest_src.replace(
        "version=\"0.5.3.0\"",
        &format!("version=\"{major}.{minor}.{patch}.0\""),
    );
    std::fs::write(out_dir.join("framelet.manifest"), manifest_gen)?;
    std::fs::copy(
        root.join("assets/framelet.ico"),
        out_dir.join("framelet.ico"),
    )?;
    let rc_content = format!(
        "1 24 \"framelet.manifest\"\n\
         FRAMELET ICON \"framelet.ico\"\n\
         1 VERSIONINFO\n\
         FILEVERSION {major},{minor},{patch},0\n\
         PRODUCTVERSION {major},{minor},{patch},0\n\
         FILEOS 0x40004L\n\
         FILETYPE 0x1L\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"040904B0\"\n\
             BEGIN\n\
               VALUE \"FileDescription\", \"Framelet native Windows screen recorder\"\n\
               VALUE \"FileVersion\", \"{version}\"\n\
               VALUE \"InternalName\", \"framelet\"\n\
               VALUE \"OriginalFilename\", \"framelet.exe\"\n\
               VALUE \"ProductName\", \"Framelet\"\n\
               VALUE \"ProductVersion\", \"{version}\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x409, 1200\n\
           END\n\
         END\n"
    );
    std::fs::write(out_dir.join("framelet.rc"), rc_content)?;

    let status = Command::new(rc)
        .current_dir(&out_dir)
        .arg("/nologo")
        .arg("/I")
        .arg(root.join("assets"))
        .arg("/fo")
        .arg(&output)
        .arg("framelet.rc")
        .status()?;
    if !status.success() {
        return Err("Windows resource compilation failed".into());
    }
    println!("cargo:rustc-link-arg={}", output.display());
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=assets/framelet.rc");
    println!("cargo:rerun-if-changed=assets/framelet.manifest");
    println!("cargo:rerun-if-changed=assets/framelet.ico");
    Ok(())
}
