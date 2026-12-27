use super::*;

#[test]
fn launcher_shows_hady_and_opens_the_original_channel_only_on_click() {
    for lang in [AppLang::Arabic, AppLang::English] {
        let ctx = egui::Context::default();
        let mut app = StickApp::new(&ctx);
        app.config.lang = lang;
        let mut render = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(960., 620.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| app.home(ctx),
            )
        };
        let out = render(vec![]);
        assert!(out.platform_output.open_url.is_none());
        let find_icon = |color| {
            out.shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Rect(rect) if rect.fill == color || rect.stroke.color == color => {
                        Some(rect.rect.center())
                    }
                    _ => None,
                })
                .unwrap()
        };
        let yt = find_icon(egui::Color32::from_rgb(244, 48, 57));
        let ig = find_icon(egui::Color32::from_rgb(251, 120, 178));
        let labels: Vec<_> = out
            .shapes
            .into_iter()
            .filter_map(|shape| {
                if let egui::Shape::Text(t) = shape.shape {
                    let point = t.pos + t.galley.size() * 0.5;
                    if shape.clip_rect.contains(point) {
                        return Some((t.galley.text().to_owned(), point));
                    }
                }
                None
            })
            .collect();
        let name = tr(lang, "Created by Hady", "من صنع هادي");
        assert!(labels.iter().any(|(label, _)| label == &name));
        for pos in [yt, ig] {
            let click = |pressed| {
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ]
            };
            render(click(true));
            let opened = render(click(false)).platform_output.open_url.unwrap();
            if pos == ig {
                assert_eq!(opened.url, crate::INSTAGRAM_URL);
                continue;
            }
            let handle = "ابلكاش-انميشن";
            let encoded: String = handle
                .bytes()
                .map(|b| {
                    if b.is_ascii() {
                        (b as char).to_string()
                    } else {
                        format!("%{b:02X}")
                    }
                })
                .collect();
            assert_eq!(opened.url, format!("https://www.youtube.com/@{encoded}"));
        }
        let handle = "ابلكاش-انميشن";
        assert!(crate::creator::SIGNATURE.contains("من صنع هادي"));
        assert!(crate::creator::SIGNATURE.ends_with(&format!("https://www.youtube.com/@{handle}")));
    }
}
