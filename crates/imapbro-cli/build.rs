//! Gives the Windows program its icon and the details Explorer shows for it.

fn main() {
    println!("cargo:rerun-if-changed=../imapbro-app/assets/icon/imapbro.ico");
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("../imapbro-app/assets/icon/imapbro.ico");
        resource.set("ProductName", "ImapBro");
        resource.set("FileDescription", "ImapBro command line");
        resource.set("CompanyName", "Sve je dobro j.d.o.o.");
        resource.set("LegalCopyright", "© 2026 Sve je dobro j.d.o.o.");
        resource.set("OriginalFilename", "imapbro.exe");
        resource.set("InternalName", "imapbro");
        resource
            .compile()
            .expect("the program's Windows resources could not be compiled");
    }
}
