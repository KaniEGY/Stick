#[path = "src/app_mark.rs"]
mod app_mark;
use std::fs::File;
use std::io::Write;
use std::path::Path;

fn generate_stick_icon_ico() -> Vec<u8> {
    let size = 256u32;
    let rgba = app_mark::pixels(size);

    // تحويل RGBA إلى صيغة ICO القياسية لويندوز (BGRA مقلوب رأسياً)
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    ico.extend_from_slice(&[0, 0, 0, 0, 1, 0, 32, 0]);
    let bmp_size = 40 + (size * size * 4) + size * (size / 8);
    ico.extend_from_slice(&bmp_size.to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes());

    ico.extend_from_slice(&40u32.to_le_bytes());
    ico.extend_from_slice(&(size as i32).to_le_bytes());
    ico.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&32u16.to_le_bytes());
    ico.extend_from_slice(&0u32.to_le_bytes());
    ico.extend_from_slice(&(size * size * 4).to_le_bytes());
    ico.extend_from_slice(&[0u8; 16]);

    for y in (0..size).rev() {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            ico.push(rgba[idx + 2]);
            ico.push(rgba[idx + 1]);
            ico.push(rgba[idx]);
            ico.push(rgba[idx + 3]);
        }
    }
    // DWORD-aligned AND mask for legacy Windows shell icon readers.
    for row in rgba.chunks_exact(size as usize*4).rev() {
        for block in row.chunks_exact(32) {
            ico.push(block.chunks_exact(4).fold(0u8, |mask,p| (mask<<1) | u8::from(p[3]==0)));
        }
    }
    ico
}

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() == "windows" {
        let out_dir = std::env::var("OUT_DIR").unwrap();
        let ico_path = Path::new(&out_dir).join("stick_icon.ico");
        let mut f = File::create(&ico_path).unwrap();
        f.write_all(&generate_stick_icon_ico()).unwrap();

        let mut res = winres::WindowsResource::new();
        res.set_icon(ico_path.to_str().unwrap());
        res.set("ProductName", "Stick");
        res.set("FileDescription", "Stick 2D Animation & Drawing Studio");
        let _ = res.compile();
    }
}
