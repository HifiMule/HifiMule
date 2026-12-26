fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // The program icon shown by Explorer, the taskbar and the shortcuts.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        const ICON: &str = "../hifimule-ui/src-tauri/icons/icon.ico";
        println!("cargo:rerun-if-changed={ICON}");
        let mut resources = winresource::WindowsResource::new();
        resources.set_icon(ICON);
        resources.set("ProductName", "HifiMule");
        resources.set("FileDescription", "HifiMule");
        resources
            .compile()
            .expect("Failed to compile Windows resources");
    }
}
