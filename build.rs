fn main() {
    println!("cargo:rerun-if-changed=wl_bridge.c");
    println!("cargo:rerun-if-changed=proto");

    let gdk = pkg_config::Config::new()
        .probe("gdk-3.0")
        .expect("gdk-3.0 not found via pkg-config");
    let wl = pkg_config::Config::new()
        .probe("wayland-client")
        .expect("wayland-client not found via pkg-config");
    pkg_config::Config::new()
        .probe("gtk-layer-shell-0")
        .expect("gtk-layer-shell-0 not found via pkg-config");

    let mut build = cc::Build::new();
    build
        .file("wl_bridge.c")
        .file("proto/ext-background-effect-v1.c")
        .file("proto/ext-workspace-v1.c")
        .file("proto/ext-foreign-toplevel-list-v1.c")
        .file("proto/cosmic-workspace-unstable-v1.c")
        .file("proto/cosmic-toplevel-info-unstable-v1.c")
        .file("proto/cosmic-toplevel-management-unstable-v1.c")
        .flag_if_supported("-O2")
        .warnings(false);

    for p in gdk.include_paths.iter().chain(wl.include_paths.iter()) {
        build.include(p);
    }

    build.compile("wl_bridge");
    println!("cargo:rustc-link-lib=m");
}
