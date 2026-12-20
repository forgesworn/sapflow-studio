fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rerun-if-changed=native/v4l2.c");
        cc::Build::new()
            .file("native/v4l2.c")
            .compile("studio_v4l2");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    println!("cargo:rerun-if-changed=native");
    cc::Build::new()
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .file("native/camera.m")
        .file("native/remote.m")
        .file("native/movie.m")
        .file("native/lower-third.m")
        .file("native/relay.m")
        .file("native/readback.m")
        .file("native/pattern.m")
        .file("native/recover.m")
        .compile("studio_camera");
    for framework in [
        "AVFoundation",
        "CoreGraphics",
        "CoreMedia",
        "CoreMIDI",
        "CoreText",
        "CoreVideo",
        "AudioToolbox",
        "VideoToolbox",
        "Foundation",
        "Accelerate",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    println!("cargo:rustc-link-lib=objc");
}
