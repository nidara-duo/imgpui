fn main() {
    #[cfg(target_os = "windows")]
    windows::compile_resources();
}

#[cfg(target_os = "windows")]
mod windows {
    use std::path::PathBuf;

    pub fn compile_resources() {
        let manifest_dir = PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR should be set"),
        );
        let icon_path = manifest_dir.join("resources/windows/app-icon.ico");
        println!("cargo:rerun-if-changed={}", icon_path.display());

        let pkg_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
        let pkg_name = std::env::var("CARGO_PKG_NAME").unwrap_or_else(|_| "imgpui".to_string());
        let mut version_parts = pkg_version
            .split('.')
            .map(|part| {
                part.split('-')
                    .next()
                    .unwrap_or("0")
                    .parse::<u16>()
                    .unwrap_or(0)
            })
            .chain(std::iter::repeat(0));
        let file_version = format!(
            "{},{},{},{}",
            version_parts.next().unwrap_or(0),
            version_parts.next().unwrap_or(0),
            version_parts.next().unwrap_or(0),
            version_parts.next().unwrap_or(0),
        );

        let icon_escaped = icon_path.to_string_lossy().replace('\\', "\\\\");
        let rc_content = format!(
            r#"1 ICON "{icon_escaped}"

1 VERSIONINFO
FILEVERSION {file_version}
PRODUCTVERSION {file_version}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "FileDescription", "Minimalist GPU-accelerated desktop image viewer\0"
            VALUE "FileVersion", "{pkg_version}\0"
            VALUE "ProductName", "{pkg_name}\0"
            VALUE "ProductVersion", "{pkg_version}\0"
            VALUE "LegalCopyright", "GPL-3.0-or-later\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
        );

        let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR should be set"));
        let rc_path = out_dir.join("imgpui_resources.rc");
        std::fs::write(&rc_path, rc_content).expect("failed to write Windows .rc file");

        embed_resource::compile(&rc_path, embed_resource::NONE)
            .manifest_optional()
            .expect("failed to compile Windows resources");
    }
}
