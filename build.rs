fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    // libav: las DLL de FFmpeg se cargan en diferido; si faltan, la app arranca igual y usa ffmpeg.exe
    if std::env::var_os("CARGO_FEATURE_LIBAV").is_some() {
        for dll in ["avcodec-63.dll", "avformat-63.dll", "avutil-61.dll", "swresample-7.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_optional().unwrap();
}
