fn main() {
    println!("cargo:rerun-if-changed=protocol/gamescope-pipewire.xml");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rerun-if-changed=src/capture/gamescope_pipewire.c");
        println!("cargo:rerun-if-changed=src/capture/gamescope_pipewire.h");
        let pipewire = pkg_config::Config::new()
            .probe("libpipewire-0.3")
            .expect("libpipewire-0.3 development files are required on Linux");
        let mut build = cc::Build::new();
        for include in &pipewire.include_paths {
            build.include(include);
        }
        build
            .file("src/capture/gamescope_pipewire.c")
            .warnings(false)
            .compile("gamescope_pipewire");
    }
}
