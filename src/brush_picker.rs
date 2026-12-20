//! Compact active brush in the toolbar, full library on demand.
use crate::*;

impl StickApp {
    fn brush_controls(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        ui.spacing_mut().slider_width = ui.available_width() * 0.54;
        ui.add(
            egui::Slider::new(&mut self.brush_size, 1.0..=120.)
                .logarithmic(true)
                .suffix(" px")
                .text(tr(lang, "Size", "الحجم")),
        );
        let mut pct = self.brush_opacity * 100.;
        if ui
            .add(
                egui::Slider::new(&mut pct, 0.0..=100.)
                    .suffix(" %")
                    .text(tr(lang, "Opacity", "الشفافية")),
            )
            .changed()
        {
            self.brush_opacity = pct * 0.01;
        }
        let stroke = Stroke {
            ink_id: 0,
            points: vec![],
            color: self.brush_color,
            fill_color: None,
            base_width: self.brush_size,
            is_vector: false,
            brush_preset: self.active_krita_brush,
            opacity: self.brush_opacity,
            tip_shape: self.brush_tip_shape,
            brush_texture_id: self
                .active_custom_brush
                .as_ref()
                .map(|id| format!("custom:{id}")),
        };
        self.brush_library.sample(ui, stroke);
    }

    pub(crate) fn brush_dropdown(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        let name = if self.motion.active {
            tr(lang, "Wiggle", "متحرّكة")
        } else if let Some(meta) = self
            .custom_brushes
            .iter()
            .find(|b| Some(&b.id) == self.active_custom_brush.as_ref())
        {
            fix_ar(&meta.name.chars().take(18).collect::<String>())
        } else {
            KritaBrushPreset::MENU
                .iter()
                .find(|(p, _, _)| *p == self.active_krita_brush)
                .map(|(_, en, ar)| tr(lang, en, ar))
                .unwrap_or_default()
        };
        ui.menu_button(
            egui::RichText::new(name).color(studio_ui::SKY).strong(),
            |ui| {
                ui.set_width((ui.ctx().screen_rect().width() - 42.).clamp(218., 365.));
                ui.spacing_mut().item_spacing = egui::vec2(6., 6.);
                egui::ScrollArea::vertical()
                    .id_salt("brush_popup")
                    .max_height((ui.ctx().screen_rect().height() - 85.).max(170.))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        self.brush_picker(ui, lang);
                    });
            },
        )
        .response
        .on_hover_text(tr(lang, "Brush library", "مكتبة الفرش"));
        ui.add(
            egui::DragValue::new(&mut self.brush_size)
                .range(1.0..=120.)
                .speed(0.25)
                .suffix(" px"),
        );
    }

    fn brush_picker(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        let mut add_brush_requested = false;
        let mut delete_custom_brush: Option<String> = None;
        let mut delete_selected_custom_brushes = false;
        ui.horizontal(|ui| {
            ui.strong(tr(lang, "Brush library", "مكتبة الفرش"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                add_brush_requested = ui.button(tr(lang, "+ Import", "+ استيراد")).clicked();
            });
        });
        self.brush_controls(ui, lang);
        if self.motion.active {
            egui::Frame::none()
                .fill(egui::Color32::from_rgb(29, 43, 54))
                .rounding(8.)
                .inner_margin(8.)
                .show(ui, |ui| {
                    ui.colored_label(
                        studio_ui::MINT,
                        tr(lang, "Wiggle • raster", "متحرّكة • راستر"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.motion.rate, 0.1..=5.)
                            .step_by(0.1)
                            .fixed_decimals(1)
                            .suffix(" Hz")
                            .text(tr(lang, "Speed", "السرعة")),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.motion.percent, 1..=10)
                            .suffix(" %")
                            .text(tr(lang, "Range", "مدى الحركة")),
                    );
                    ui.small(tr(
                        lang,
                        "Applies to new strokes only",
                        "الإعدادات للخطوط الجديدة بس",
                    ));
                    if self.timeline_length == 1
                        && self.workspace_mode == WorkspaceMode::AnimationStudio
                        && !self.view_only()
                        && ui
                            .button(tr(lang, "Extend to 2 seconds", "مدّ المشهد لثانيتين"))
                            .clicked()
                    {
                        self.save_undo_state();
                        self.commit_timeline_duration(
                            (self.project.fps.clamp(1, 240) * 2) as usize,
                        );
                        self.loop_end_frame = self.timeline_length;
                        self.has_unsaved_changes = true;
                    }
                });
        }
        if self.motion.active || self.motion.paused {
            ui.checkbox(
                &mut self.motion.paused,
                tr(lang, "Freeze canvas preview", "تثبيت الحركة أثناء الرسم"),
            );
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.brush_library.query)
                .desired_width(ui.available_width())
                .hint_text(tr(lang, "Search brushes", "بحث عن فرشة")),
        );
        egui::Frame::none()
            .fill(egui::Color32::from_rgb(37, 31, 32))
            .rounding(9.0)
            .inner_margin(6.0)
            .show(ui, |ui| {
                ui.visuals_mut().override_text_color = Some(egui::Color32::from_rgb(226, 230, 240));
                ui.visuals_mut().selection.bg_fill = egui::Color32::from_rgb(149, 80, 34);
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(75.0);
                        ui.spacing_mut().button_padding = egui::vec2(5.0, 7.0);
                        for (idx, (en, ar)) in [
                            ("All", "الكل"),
                            ("Inking", "حبر"),
                            ("Sketch", "اسكتش"),
                            ("Painting", "تلوين"),
                            ("Texture", "خامات"),
                            ("Imported", "مستوردة"),
                        ]
                        .iter()
                        .enumerate()
                        {
                            ui.selectable_value(
                                &mut self.brush_library.category,
                                idx,
                                tr(lang, en, ar),
                            );
                        }
                    });
                    let width = ui.available_width().max(106.0);
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        egui::ScrollArea::vertical()
                            .id_salt((
                                "brushes",
                                self.brush_library.category,
                                &self.brush_library.query,
                            ))
                            .max_height((ui.ctx().screen_rect().height() - 360.).clamp(120., 310.))
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let mut found = false;
                                if self.brush_library.matches(
                                    Some(KritaBrushPreset::GPenInk),
                                    "Wiggle animated",
                                    "متحركة متحرّكة",
                                ) {
                                    found = true;
                                    if self
                                        .motion
                                        .swatch(ui, &tr(lang, "Wiggle", "متحرّكة"))
                                        .clicked()
                                    {
                                        self.activate_wiggle();
                                        self.play_sfx(SfxType::UiClick);
                                        self.active_tool_ui = ActiveToolUI::Brush;
                                        ui.close_menu();
                                    }
                                }
                                for (preset, en, ar) in KritaBrushPreset::MENU {
                                    if !self.brush_library.matches(Some(preset), en, ar) {
                                        continue;
                                    }
                                    found = true;
                                    let short_name = tr(lang, en, ar);
                                    let is_sel = !self.motion.active
                                        && self.active_custom_brush.is_none()
                                        && self.active_krita_brush == preset;
                                    let resp = self.brush_library.swatch(
                                        ui,
                                        &short_name,
                                        preset,
                                        None,
                                        is_sel,
                                        false,
                                    );
                                    if resp.on_hover_text(fix_ar(preset.label())).clicked() {
                                        self.motion.active = false;
                                        self.active_custom_brush = None;
                                        self.active_krita_brush = preset;
                                        self.brush_opacity = preset.default_opacity();
                                        self.play_sfx(SfxType::UiClick);
                                        self.active_tool_ui = ActiveToolUI::Brush;
                                        ui.close_menu();
                                    }
                                }

                                for meta in &self.custom_brushes {
                                    if !self.brush_library.matches(None, &meta.name, &meta.name) {
                                        continue;
                                    }
                                    found = true;
                                    let disabled = !meta.disabled_reason.is_empty();
                                    let bulk_selected = self
                                        .custom_brush_delete_selection
                                        .iter()
                                        .any(|id| id == &meta.id);
                                    let is_sel = !disabled
                                        && !self.custom_brush_multi_delete_mode
                                        && self.active_custom_brush.as_deref()
                                            == Some(meta.id.as_str());
                                    let label = if bulk_selected {
                                        format!("✓ {}", fix_ar(&meta.name))
                                    } else {
                                        fix_ar(&meta.name)
                                    };
                                    let resp = self.brush_library.swatch(
                                        ui,
                                        &label,
                                        KritaBrushPreset::GPenInk,
                                        Some(&meta.id),
                                        is_sel || bulk_selected,
                                        disabled,
                                    );
                                    let hover = if disabled {
                                        format!(
                                            "{}\n{}\n{}",
                                            meta.name, meta.source_format, meta.disabled_reason
                                        )
                                    } else {
                                        format!("{}\n{}", meta.name, meta.source_format)
                                    };
                                    if resp.clone().on_hover_text(hover).clicked() {
                                        if self.custom_brush_multi_delete_mode {
                                            if let Some(pos) = self
                                                .custom_brush_delete_selection
                                                .iter()
                                                .position(|id| id == &meta.id)
                                            {
                                                self.custom_brush_delete_selection.remove(pos);
                                            } else {
                                                self.custom_brush_delete_selection
                                                    .push(meta.id.clone());
                                            }
                                        } else if disabled {
                                            self.brush_import_message =
                                                meta.disabled_reason.clone();
                                        } else {
                                            self.motion.active = false;
                                            self.active_custom_brush = Some(meta.id.clone());
                                            self.active_krita_brush = KritaBrushPreset::GPenInk;
                                            self.brush_size = meta.default_size.clamp(1.0, 120.0);
                                            self.brush_opacity = meta.opacity;
                                            self.play_sfx(SfxType::UiClick);
                                            self.active_tool_ui = ActiveToolUI::Brush;
                                            ui.close_menu();
                                        }
                                    }
                                    resp.context_menu(|ui| {
                                        ui.strong(&meta.name);
                                        ui.small(&meta.source_format);
                                        if disabled {
                                            ui.colored_label(
                                                egui::Color32::from_rgb(255, 120, 110),
                                                &meta.disabled_reason,
                                            );
                                        }
                                        if ui
                                            .button(tr(lang, "Delete brush", "حذف الفرشة"))
                                            .clicked()
                                        {
                                            delete_custom_brush = Some(meta.id.clone());
                                            ui.close_menu();
                                        }
                                        if ui
                                            .button(tr(
                                                lang,
                                                "Select multiple to delete",
                                                "تحديد حذف متعدد",
                                            ))
                                            .clicked()
                                        {
                                            self.custom_brush_multi_delete_mode = true;
                                            if !self
                                                .custom_brush_delete_selection
                                                .iter()
                                                .any(|id| id == &meta.id)
                                            {
                                                self.custom_brush_delete_selection
                                                    .push(meta.id.clone());
                                            }
                                            ui.close_menu();
                                        }
                                    });
                                }
                                if !found {
                                    ui.label(tr(lang, "No matching brushes", "مفيش فرش مطابقة"));
                                    if ui.button(tr(lang, "Show all", "عرض الكل")).clicked()
                                    {
                                        self.brush_library.query.clear();
                                        self.brush_library.category = 0;
                                    }
                                }
                            });
                    });
                });
            });

        if self.custom_brush_multi_delete_mode {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} {}",
                    tr(lang, "Selected:", "المحدد:"),
                    self.custom_brush_delete_selection.len()
                ));
                if ui
                    .add_enabled(
                        !self.custom_brush_delete_selection.is_empty(),
                        egui::Button::new(tr(lang, "Delete selected", "حذف المحدد")),
                    )
                    .clicked()
                {
                    delete_selected_custom_brushes = true;
                }
                if ui
                    .button(tr(lang, "Cancel selection", "إلغاء التحديد"))
                    .clicked()
                {
                    self.custom_brush_multi_delete_mode = false;
                    self.custom_brush_delete_selection.clear();
                }
            });
        }

        if let Some(id) = delete_custom_brush {
            custom_brush::delete_brush(&id);
            self.custom_brushes.retain(|b| b.id != id);
            if self.active_custom_brush.as_deref() == Some(id.as_str()) {
                self.motion.active = false;
                self.active_custom_brush = None;
                self.active_krita_brush = KritaBrushPreset::GPenInk;
                self.brush_opacity = KritaBrushPreset::GPenInk.default_opacity();
            }
            if let Err(err) = custom_brush::save_library(&self.custom_brushes) {
                self.brush_import_message = err;
            }
        }

        if delete_selected_custom_brushes {
            let selected = self.custom_brush_delete_selection.clone();
            for id in &selected {
                custom_brush::delete_brush(id);
            }
            self.custom_brushes
                .retain(|b| !selected.iter().any(|id| id == &b.id));
            if self
                .active_custom_brush
                .as_ref()
                .is_some_and(|id| selected.iter().any(|selected_id| selected_id == id))
            {
                self.motion.active = false;
                self.active_custom_brush = None;
                self.active_krita_brush = KritaBrushPreset::GPenInk;
                self.brush_opacity = KritaBrushPreset::GPenInk.default_opacity();
            }
            self.custom_brush_delete_selection.clear();
            self.custom_brush_multi_delete_mode = false;
            if let Err(err) = custom_brush::save_library(&self.custom_brushes) {
                self.brush_import_message = err;
            }
        }

        if add_brush_requested {
            if let Some(paths) = rfd::FileDialog::new()
                .add_filter("Brush files", custom_brush::accepted_extensions())
                .add_filter("All files", &["*"])
                .pick_files()
            {
                let mut imported = Vec::new();
                let mut failures = Vec::new();
                for path in &paths {
                    match custom_brush::import_file(path) {
                        Ok(mut drafts) if !drafts.is_empty() => imported.append(&mut drafts),
                        Ok(_) => failures.push(format!(
                            "{}: {}",
                            path.file_name().and_then(|s| s.to_str()).unwrap_or("?"),
                            tr(
                                lang,
                                "no usable brushes found",
                                "ملقيناش فرش قابلة للاستخدام"
                            )
                        )),
                        Err(err) => failures.push(format!(
                            "{}: {err}",
                            path.file_name().and_then(|s| s.to_str()).unwrap_or("?")
                        )),
                    }
                }

                ui.close_menu();
                if !imported.is_empty() {
                    self.pending_brush_imports = imported;
                    self.pending_brush_name = self.pending_brush_imports[0].suggested_name.clone();
                    self.pending_brush_icon_path = None;
                    self.brush_import_message = if failures.is_empty() {
                        format!(
                            "{} {}",
                            tr(lang, "Imported brush candidates:", "تم العثور على فرش:"),
                            self.pending_brush_imports.len()
                        )
                    } else {
                        format!(
                            "{} {} • {} {}",
                            tr(lang, "Imported brush candidates:", "تم العثور على فرش:"),
                            self.pending_brush_imports.len(),
                            tr(lang, "Files skipped:", "ملفات لم تُستورد:"),
                            failures.len()
                        )
                    };
                } else if paths.len() == 1 {
                    let path = &paths[0];
                    let err = failures.first().cloned().unwrap_or_else(|| {
                        tr(lang, "Brush import failed", "فشل استيراد الفرشة").to_owned()
                    });
                    if let Some(required) = custom_brush::required_krita_resource(path) {
                        let selected = rfd::FileDialog::new()
                            .set_title(tr(
                                lang,
                                "Choose the required Krita brush tip",
                                "اختار ملف سن فرشة Krita المطلوب",
                            ))
                            .set_file_name(&required)
                            .add_filter(
                                "Krita brush tip",
                                &[
                                    "gih", "gbr", "png", "jpg", "jpeg", "webp", "bmp", "tif",
                                    "tiff", "tga", "gif", "pbm", "pgm", "ppm", "pnm", "pam",
                                ],
                            )
                            .add_filter("All files", &["*"])
                            .pick_file();
                        if let Some(resource) = selected {
                            match custom_brush::import_file_with_resource(path, &resource) {
                                Ok(drafts) if !drafts.is_empty() => {
                                    self.pending_brush_imports = drafts;
                                    self.pending_brush_name =
                                        self.pending_brush_imports[0].suggested_name.clone();
                                    self.pending_brush_icon_path = None;
                                    self.brush_import_message = format!(
                                        "{} {}",
                                        tr(
                                            lang,
                                            "Loaded required resource:",
                                            "تم تحميل ملف السن المطلوب:"
                                        ),
                                        required
                                    );
                                }
                                Ok(_) => {
                                    self.brush_import_message = tr(
                                        lang,
                                        "The selected resource did not create a usable brush.",
                                        "ملف السن المحدد لم ينتج فرشة قابلة للاستخدام.",
                                    )
                                    .to_owned()
                                }
                                Err(resource_err) => {
                                    self.brush_import_message = format!(
                                        "{}: {resource_err}",
                                        tr(lang, "Brush resource failed", "فشل ملف سن الفرشة")
                                    )
                                }
                            }
                        } else {
                            self.brush_import_message = format!(
                                "{err}\n{}: {required}",
                                tr(lang, "Required file", "الملف المطلوب")
                            );
                        }
                    } else {
                        self.brush_import_message = err;
                    }
                } else {
                    self.brush_import_message = format!(
                        "{}\n{}",
                        tr(
                            lang,
                            "No selected brush files could be imported.",
                            "تعذر استيراد ملفات الفرش المحددة."
                        ),
                        failures.join("\n")
                    );
                }
            }
        }

        if let Some(id) = self.active_custom_brush.as_deref() {
            if let Some(meta) = self.custom_brushes.iter().find(|b| b.id == id) {
                ui.small(format!(
                    "{} • {} • {:.0}px",
                    meta.name, meta.source_format, meta.default_size
                ));
                if !meta.disabled_reason.is_empty() {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 120, 110),
                        &meta.disabled_reason,
                    );
                } else if !meta.compatibility_note.is_empty() {
                    ui.small(egui::RichText::new(&meta.compatibility_note).weak());
                }
            }
        }
        if !self.brush_import_message.is_empty() {
            ui.small(egui::RichText::new(&self.brush_import_message).weak());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(
        app: &mut StickApp,
        ctx: &egui::Context,
        lang: AppLang,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2)> {
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900., 650.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::TopBottomPanel::top("test_bar").show(ctx, |ui| {
                    egui::menu::bar(ui, |ui| app.brush_dropdown(ui, lang));
                });
            },
        );
        out.shapes
            .into_iter()
            .filter_map(|shape| {
                if let egui::Shape::Text(t) = shape.shape {
                    let at = t.pos + t.galley.size() * 0.5;
                    if shape.clip_rect.contains(at) {
                        return Some((t.galley.text().into(), at));
                    }
                }
                None
            })
            .collect()
    }
    fn click(app: &mut StickApp, ctx: &egui::Context, lang: AppLang, pos: egui::Pos2) {
        for pressed in [true, false] {
            frame(
                app,
                ctx,
                lang,
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        frame(app, ctx, lang, vec![]);
    }
    #[test]
    fn top_dropdown_opens_switches_and_collapses_in_both_languages() {
        for lang in [AppLang::English, AppLang::Arabic] {
            let ctx = egui::Context::default();
            ctx.style_mut(|s| s.animation_time = 0.);
            let mut app = StickApp::new(&ctx);
            app.config.sound_effects_enabled = false;
            app.motion.active = false;
            frame(&mut app, &ctx, lang, vec![]);
            let toolbar = frame(&mut app, &ctx, lang, vec![]);
            assert!(!toolbar.is_empty());
            click(&mut app, &ctx, lang, toolbar[0].1);
            let dropdown = frame(&mut app, &ctx, lang, vec![]);
            let name = tr(lang, "Wiggle", "متحرّكة");
            let header = tr(lang, "Brush library", "مكتبة الفرش");
            assert!(
                dropdown.iter().any(|(text, _)| text == &header),
                "{dropdown:?}"
            );
            let swatch = dropdown
                .iter()
                .find(|(text, _)| text == &name)
                .unwrap_or_else(|| panic!("{dropdown:?}"))
                .1;
            click(&mut app, &ctx, lang, swatch);
            assert!(app.motion.active);
            let closed = frame(&mut app, &ctx, lang, vec![]);
            assert!(!closed.iter().any(|(text, _)| text == &header));
            assert!(closed.iter().any(|(text, _)| text == &name));
        }
    }
}
