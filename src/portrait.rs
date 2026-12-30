//! Decode photos once, away from the UI and the room transport. Only the
//! fixed-size thumbnail ever crosses the room boundary.
use crate::{collab::AVATAR_SIZE, tr, StickApp, WorkspaceMode};
use base64::{engine::general_purpose::STANDARD, Engine};
use egui::{Context, TextureHandle};
use image::{imageops::FilterType::Triangle, DynamicImage};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Profile,
    Cover,
}
struct Picture {
    path: String,
    pixels: egui::ColorImage,
    thumb: String,
}

fn prepare(path: &str) -> Option<Picture> {
    let img = crate::decode_bounded_avatar(path)?;
    Some(make_picture(path, &img))
}
fn make_picture(path: &str, img: &DynamicImage) -> Picture {
    // Cropping first prevents a 1 x 8192 image expanding to 128 x 1048576.
    let n = img.width().min(img.height());
    let square = img.crop_imm((img.width() - n) / 2, (img.height() - n) / 2, n, n);
    let mut rgba = square.resize_exact(128, 128, Triangle).to_rgba8();
    let thumb = STANDARD.encode(
        image::imageops::resize(&rgba, AVATAR_SIZE as u32, AVATAR_SIZE as u32, Triangle).as_raw(),
    );
    for (x, y, p) in rgba.enumerate_pixels_mut() {
        let (dx, dy) = (x as f32 - 63.5, y as f32 - 63.5);
        if dx * dx + dy * dy > 63.0 * 63.0 {
            p[3] = 0;
        }
    }
    Picture {
        path: path.into(),
        pixels: egui::ColorImage::from_rgba_unmultiplied([128, 128], rgba.as_raw()),
        thumb,
    }
}

type Selection = Result<Option<Picture>, ()>;
#[derive(Default)]
pub(crate) struct Pictures {
    pending: Option<(Kind, Receiver<Selection>)>,
    pub thumb: String,
    remove: bool,
}
impl Pictures {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn remove(&mut self) {
        // A profile decode that completes later cannot restore a removed photo.
        if matches!(self.pending, Some((Kind::Profile, _))) {
            self.pending = None;
        }
        self.remove = true;
    }
    fn install(&mut self, ctx: &Context, pic: Option<Picture>) -> Option<TextureHandle> {
        self.thumb.clear();
        let pic = pic?;
        self.thumb = pic.thumb;
        Some(ctx.load_texture(
            "stick_artist_avatar",
            pic.pixels,
            egui::TextureOptions::LINEAR,
        ))
    }
    pub fn load(&mut self, ctx: &Context, path: Option<&str>) -> Option<TextureHandle> {
        self.install(ctx, path.and_then(prepare))
    }
}
impl StickApp {
    pub(crate) fn choose_picture(&mut self, ctx: &Context, kind: Kind) {
        if self.pictures.busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pictures.pending = Some((kind, rx));
        let wake = ctx.clone();
        if std::thread::Builder::new()
            .name("Stick picture".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    let formats = [
                        "png", "jpg", "jpeg", "webp", "gif", "bmp", "tiff", "tif", "tga", "ico",
                        "pnm", "qoi", "dds", "hdr", "exr",
                    ];
                    let Some(path) = rfd::FileDialog::new()
                        .add_filter("Supported images", &formats)
                        .pick_file()
                    else {
                        return Ok(None);
                    };
                    path.to_str().and_then(prepare).map(Some).ok_or(())
                })
                .unwrap_or(Err(()));
                let _ = tx.send(result);
                wake.request_repaint();
            })
            .is_err()
        {
            ctx.request_repaint();
        }
    }
    pub(crate) fn poll_pictures(&mut self, ctx: &Context) {
        let selected = if std::mem::take(&mut self.pictures.remove) {
            None
        } else {
            let Some((kind, rx)) = self.pictures.pending.take() else {
                return;
            };
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => {
                    self.pictures.pending = Some((kind, rx));
                    return;
                }
                Err(TryRecvError::Disconnected) => Err(()),
            };
            match result {
                Ok(None) => return,
                Ok(Some(p)) if kind == Kind::Cover => {
                    if self.workspace_mode == WorkspaceMode::OnlineLobby
                        && self.online_session.is_none()
                    {
                        self.room_view.cover = p.thumb;
                    }
                    return;
                }
                Ok(pic) => pic,
                Err(()) => {
                    let msg = tr(
                        self.config.lang,
                        "Could not open this image. Try a smaller PNG or JPG.",
                        "تعذّر فتح الصورة. جرّب صورة أصغر بصيغة PNG أو JPG.",
                    );
                    if kind == Kind::Cover {
                        self.online_message = msg;
                    } else {
                        self.status_message = msg.clone();
                        self.project_notice_title =
                            tr(self.config.lang, "Profile picture", "الصورة الشخصية");
                        self.project_notice_body = msg;
                        self.show_project_notice = true;
                    }
                    return;
                }
            }
        };
        self.user_profile.avatar_path = selected.as_ref().map(|p| p.path.clone());
        if let Some(old) = self.artist_avatar.take() {
            crate::menu_motion::retire(ctx, old);
        }
        self.artist_avatar = self.pictures.install(ctx, selected);
        self.user_profile.save();
        self.profile_sync_pending = true;
        self.last_profile_cloud_sync_time = 0.;
        self.publish_avatar();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remove_cancels_only_the_outstanding_profile_picture() {
        let mut pictures = Pictures::default();
        for kind in [Kind::Profile, Kind::Cover] {
            let (tx, rx) = mpsc::channel();
            pictures.pending = Some((kind, rx));
            pictures.remove();
            assert_eq!(tx.send(Ok(None)).is_ok(), kind == Kind::Cover);
        }
    }

    #[test]
    fn narrow_images_have_a_bounded_thumbnail_and_round_portrait() {
        for (w, h) in [(8192, 1), (1, 8192), (320, 160)] {
            let img = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                w,
                h,
                image::Rgba([2, 8, 10, 255]),
            ));
            let pic = make_picture("test", &img);
            assert_eq!(pic.pixels.size, [128, 128]);
            assert_eq!(pic.pixels[(0, 0)].a(), 0);
            assert_eq!(pic.pixels[(64, 64)].a(), 255);
            assert_eq!(
                crate::collab::avatar_bytes(&pic.thumb).unwrap(),
                [2, 8, 10, 255].repeat(AVATAR_SIZE * AVATAR_SIZE)
            );
        }
    }
}
