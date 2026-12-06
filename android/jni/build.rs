//! Compiles LAME 3.100 (libmp3lame, LGPL, sources in ./lame) for the Android build, so the
//! player can encode MP3 without an external `lame` program.

fn main() {
    println!("cargo:rerun-if-changed=lame");
    let target = std::env::var("TARGET").unwrap_or_default();
    if !target.contains("android") {
        return;
    }
    let mut build = cc::Build::new();
    for entry in std::fs::read_dir("lame").expect("lame sources") {
        let path = entry.expect("lame entry").path();
        if path.extension().is_some_and(|e| e == "c") {
            build.file(path);
        }
    }
    build
        .include("lame")
        .define("STDC_HEADERS", None)
        .define("HAVE_STDINT_H", None)
        .define("HAVE_LIMITS_H", None)
        .define("HAVE_ERRNO_H", None)
        .define("ieee754_float32_t", "float")
        .warnings(false)
        .opt_level(2)
        .compile("mp3lame");
}
