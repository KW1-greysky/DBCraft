//! Windows builds: embed the app icon (`assets/dbcraft.ico`) into dbcraft.exe, so Explorer,
//! the taskbar and shortcuts show it. Other targets: nothing to do.

fn main() {
    println!("cargo:rerun-if-changed=assets/dbcraft.rc");
    println!("cargo:rerun-if-changed=assets/dbcraft.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let result = embed_resource::compile(
        assets.join("dbcraft.rc"),
        embed_resource::ParamsIncludeDirs([assets.as_os_str()]),
    );
    // A release without its icon would look broken: fail the build instead.
    if let Err(e) = result.manifest_required() {
        eprintln!("Could not embed the Windows icon: {e}");
        std::process::exit(1);
    }
}
