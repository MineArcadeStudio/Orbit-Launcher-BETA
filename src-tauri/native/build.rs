fn main() {
    // Tauri's build step adds this manifest for the web app; the native app needs its own.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("Orbit.Launcher.Native")).expect("manifest");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../icons/icon.ico");
        res.set("ProductName", "Orbit Launcher");
        res.set("FileDescription", "Orbit Launcher");
        res.set("CompanyName", "MineArcade");
        res.set("OriginalFilename", "orbit-launcher.exe");
        res.compile().expect("icon and version details");
        // The graphics requests in gpu.rs, exported so the NVIDIA and AMD drivers can find them.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/EXPORT:NvOptimusEnablement,DATA");
            println!("cargo:rustc-link-arg-bins=/EXPORT:AmdPowerXpressRequestHighPerformance,DATA");
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../icons/icon.ico");
    slint_build::compile("ui/app.slint").expect("Slint UI failed to compile");
}
