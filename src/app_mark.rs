//! One source for Windows resources, the taskbar, the installer and the studio.
pub fn pixels(size: u32) -> Vec<u8> {
    use image::imageops::FilterType;
    static ORIGINAL: std::sync::OnceLock<image::DynamicImage> = std::sync::OnceLock::new();
    ORIGINAL
        .get_or_init(|| image::load_from_memory(include_bytes!("../assets/stick.png")).expect("Stick icon"))
        .resize_exact(size, size, FilterType::Lanczos3)
        .into_rgba8()
        .into_raw()
}

#[cfg(test)]
mod tests {
    #[test]
    fn icon_has_all_sizes() {
        for size in [16, 32, 48, 64, 128, 256] {
            let pixels = super::pixels(size);
            assert!(pixels[3] < 16 && pixels[pixels.len()-1] < 16);
            assert_eq!(pixels.len(), (size * size * 4) as usize);
            assert!(pixels.chunks_exact(4).any(|p| p[3] > 240 && p[0] > p[2]));
        }
    }
}
