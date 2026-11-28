//! Gives the Windows program its icon and the details Explorer shows for it.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/imapbro.ico");
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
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
