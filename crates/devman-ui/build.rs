fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("slint compile");

    // Embed the application icon and version info into the Windows executable.
    println!("cargo:rerun-if-changed=assets/devman.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/devman.ico");
        res.set("ProductName", "devman");
        res.set(
            "FileDescription",
            "devman - Android device manager (unofficial)",
        );
        res.set("LegalCopyright", "Apache-2.0");
        res.compile().expect("embed Windows resources");
    }
}
