fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    // libwebrtc's xdg-desktop-portal screen capture (bundled by webrtc-sys) calls
    // GLib/GIO directly, but webrtc-sys only uses their headers and leaves the
    // linking to the final binary.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        for lib in ["gio-2.0", "gobject-2.0", "glib-2.0"] {
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
    }
}
