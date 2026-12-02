// Gives the Windows .exe an icon and the version details Explorer shows
// under Properties > Details. Other platforms have nothing to embed.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/buildwhy.ico");
    #[cfg(windows)]
    windows_resources();
}

#[cfg(windows)]
fn windows_resources() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/buildwhy.ico")
        .set("ProductName", "buildwhy")
        .set(
            "FileDescription",
            "buildwhy: why a CMake build is slow and what to fix first",
        )
        .set("CompanyName", "jhtrace")
        .set(
            "LegalCopyright",
            "Copyright (c) 2026 buildwhy contributors. MIT License.",
        )
        .set("OriginalFilename", "buildwhy.exe")
        .set("InternalName", "buildwhy");
    // A missing resource compiler shouldn't stop `cargo install`; the
    // program works the same without an icon.
    if let Err(e) = res.compile() {
        println!("cargo:warning=could not embed the Windows icon: {e}");
    }
}
