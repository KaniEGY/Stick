#[path = "src/app_mark.rs"]
mod app_mark;
#[path = "src/creator.rs"]
mod creator;

fn main() {
    println!("cargo:rerun-if-changed=src/app_mark.rs");
    println!("cargo:rerun-if-changed=src/creator.rs");
    println!("cargo:rerun-if-changed=assets/stick.png");
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "windows" {
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref()==Ok("msvc") {
            // Keep headroom for the editor, file chooser and nested rendering calls.
            println!("cargo:rustc-link-arg-bin=Stick=/STACK:8388608");
        }
        use image::codecs::ico::{IcoEncoder, IcoFrame};
        let path = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("stick.ico");
        let frames: Vec<_> = [16, 24, 32, 48, 64, 128, 256].into_iter().map(|n|
            IcoFrame::as_png(&app_mark::pixels(n), n, n, image::ExtendedColorType::Rgba8).unwrap()
        ).collect();
        IcoEncoder::new(std::fs::File::create(&path).unwrap()).encode_images(&frames).unwrap();
        let mut res = winres::WindowsResource::new();
        res.set_icon(path.to_str().unwrap());
        res.set("ProductName", "Stick");
        res.set("FileDescription", "Stick 2D Animation & Drawing Studio by Hady");
        res.set("CompanyName", env!("CARGO_PKG_AUTHORS"));
        res.set("LegalCopyright", "© Hady (هادي) | ابلكاش انميشن");
        res.set("Comments", creator::SIGNATURE);
        res.set("URL", creator::CHANNEL_URL);
        res.compile().expect("embed Stick Windows icon");
    }
}
