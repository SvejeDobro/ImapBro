//! Gives the Windows program its icon and the details Explorer shows for it.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/imapbro.ico");
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // The window is drawn by deeply nested calls, and building the web
        // view lets Windows run more of them on top. Windows gives the main
        // thread 1 MB, which an unoptimised build outgrows; ask for 8 MB.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        }
        let mut resource = winresource::WindowsResource::new();
        // Icon number 1 is also what the window and the taskbar show.
        resource.set_icon("assets/icon/imapbro.ico");
        resource.set("ProductName", "ImapBro");
        resource.set("FileDescription", "ImapBro");
        resource.set("CompanyName", "Sve je dobro j.d.o.o.");
        resource.set("LegalCopyright", "© 2026 Sve je dobro j.d.o.o.");
        resource.set("OriginalFilename", "imapbro-app.exe");
        resource.set("InternalName", "imapbro-app");
        resource
            .compile()
            .expect("the program's Windows resources could not be compiled");
    }
}
