//! Decode only visible timeline thumbnails, with one bounded, lazy worker.
use egui::{pos2, vec2, Color32, ColorImage, Context, Rect, TextureHandle, TextureOptions};
use std::{
    collections::{HashMap, HashSet},
    sync::mpsc,
    time::Duration,
};

type ResultImage = (String, Option<ColorImage>);
#[derive(Default)]
pub(crate) struct Cache {
    queue: Option<(mpsc::SyncSender<String>, mpsc::Receiver<ResultImage>)>,
    waiting: HashSet<String>,
    ready: HashMap<String, (Option<TextureHandle>, u64)>,
    tick: u64,
}

// Canvas and export use the same decoder and limits. Inspect the dimensions
// before allocating pixels, even when a file is replaced after import.
pub(crate) fn read_media(path: &std::path::Path) -> Option<image::DynamicImage> {
    use image::ImageDecoder;
    std::panic::catch_unwind(|| {
        if path.as_os_str().is_empty() || !path.is_file() {
            return None;
        }
        let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(32768);
        limits.max_image_height = Some(32768);
        limits.max_alloc = Some(256 * 1024 * 1024);
        reader.limits(limits);
        let decoder = reader.into_decoder().ok()?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 64 * 1024 * 1024
            || decoder.total_bytes() > 256 * 1024 * 1024 {
            return None;
        }
        image::DynamicImage::from_decoder(decoder).ok()
    }).ok().flatten()
}

fn decode(path: &str) -> Option<ColorImage> {
    if path.starts_with("//") || path.starts_with(r"\\") || path.len() > 4096 {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 64 * 1024 * 1024 {
        return None;
    }
    let mut input = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12000);
    limits.max_image_height = Some(12000);
    limits.max_alloc = Some(128 * 1024 * 1024);
    input.limits(limits);
    let img = input.decode().ok()?.thumbnail(96, 64).to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied(
        [img.width() as usize, img.height() as usize],
        img.as_raw(),
    ))
}
impl Cache {
    fn poll(&mut self, ctx: &Context) {
        if let Some((_, rx)) = &self.queue {
            loop {
                match rx.try_recv() {
                    Ok((name, image)) => {
                        self.waiting.remove(&name);
                        if self.ready.len() >= 384 {
                            if let Some(key) = self
                                .ready
                                .iter()
                                .min_by_key(|(_, (_, t))| *t)
                                .map(|(k, _)| k.clone())
                            {
                                self.ready.remove(&key);
                            }
                        }
                        let tex = image.map(|img| {
                            ctx.load_texture("clip thumbnail", img, TextureOptions::LINEAR)
                        });
                        self.ready.insert(name, (tex, self.tick));
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.queue = None;
                        self.waiting.clear();
                        break;
                    }
                    _ => break,
                }
            }
        }
    }
    fn get(&mut self, ctx: &Context, path: &str) -> Option<&TextureHandle> {
        self.tick = self.tick.wrapping_add(1);
        self.poll(ctx);
        if let Some((tex, tick)) = self.ready.get_mut(path) {
            *tick = self.tick;
            return tex.as_ref();
        }
        if self.waiting.contains(path) {
            return None;
        }
        if self.queue.is_none() {
            let (tx, rx) = mpsc::sync_channel::<String>(16);
            let (send, receive) = mpsc::channel();
            let repaint = ctx.clone();
            std::thread::Builder::new()
                .name("clip previews".into())
                .spawn(move || {
                    while let Ok(name) = rx.recv_timeout(Duration::from_secs(2)) {
                        let image = decode(&name);
                        if send.send((name, image)).is_err() {
                            break;
                        }
                        repaint.request_repaint();
                    }
                })
                .ok()?;
            self.queue = Some((tx, receive));
        }
        if self.waiting.len() < 16 && self.queue.as_ref()?.0.try_send(path.to_owned()).is_ok() {
            self.waiting.insert(path.to_owned());
        } else {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
        None
    }
    pub(crate) fn draw(
        &mut self,
        p: &egui::Painter,
        rect: Rect,
        path: &str,
        video: bool,
        loaded: Option<&TextureHandle>,
        local: bool,
    ) {
        let body = rect.shrink(4.);
        if !body.is_positive() || !body.intersects(p.clip_rect()) {
            return;
        }
        let tex = loaded.or_else(|| if local { self.get(p.ctx(), path) } else { None });
        let center = body.center();
        if let Some(tex) = tex {
            crate::menu_motion::pin(p.ctx(), tex);
            let size = tex.size_vec2();
            let scale = (body.width() / size.x).min(body.height() / size.y);
            p.image(
                tex.id(),
                Rect::from_center_size(center, size * scale),
                Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                Color32::WHITE,
            );
        } else {
            p.rect_filled(body, 2., Color32::from_rgb(50, 84, 112));
            let v = body.size() * 0.29;
            let shape = if video {
                vec![center - v, center + vec2(v.x, 0.), center + vec2(-v.x, v.y)]
            } else {
                vec![center + vec2(-v.x, v.y), center - vec2(0., v.y), center + v]
            };
            p.add(egui::Shape::convex_polygon(
                shape,
                Color32::WHITE,
                egui::Stroke::NONE,
            ));
        }
        if video && body.width() > 18. {
            let a = body.left_bottom() + vec2(1., -1.);
            p.add(egui::Shape::convex_polygon(
                vec![a, a - vec2(0., 7.), a + vec2(6., -3.5)],
                Color32::from_rgb(254, 178, 62),
                egui::Stroke::NONE,
            ));
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn thumbnail_survives_cache_eviction_until_paint() {
        use super::*;
        let ctx = Context::default();
        crate::menu_motion::install(&ctx);
        let mut cache = Cache::default();
        let mut tex = Some(ctx.load_texture("clip", ColorImage::new([8, 8], Color32::RED), TextureOptions::LINEAR));
        let id = tex.as_ref().unwrap().id();
        let out = ctx.run(Default::default(), |ctx| {
            cache.draw(&ctx.layer_painter(egui::LayerId::background()),
                Rect::from_min_size(pos2(10., 10.), vec2(50., 50.)), "clip", true, tex.as_ref(), false);
            tex.take();
        });
        assert!(!out.shapes.is_empty());
        assert!(!out.textures_delta.free.contains(&id));
        assert!((0..4).any(|_| ctx.run(Default::default(), |_| {}).textures_delta.free.contains(&id)));
    }

    #[test]
    fn small_preview_preserves_aspect_and_pixels() {
        let f = std::env::temp_dir().join(format!("stick-test-thumb-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(192, 80, image::Rgba([12, 34, 56, 255]))
            .save(&f)
            .unwrap();
        let img = super::decode(f.to_str().unwrap()).unwrap();
        std::fs::remove_file(f).unwrap();
        assert_eq!(img.size, [96, 40]);
        assert_eq!(img.pixels[5].to_array(), [12, 34, 56, 255]);
        assert!(super::decode("//server/share/path").is_none());
    }
}
