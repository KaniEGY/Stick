//! Compact active brush in the toolbar, full library on demand.
use crate::*;

impl StickApp {
    pub(crate) fn quick_colors(&mut self, ui:&mut egui::Ui, lang:AppLang){
        use studio_ui::{Icon,SKY,MINT};
        ui.horizontal_wrapped(|ui|{
            ui.strong(egui::RichText::new(tr(lang,"Color","اللون")).color(SKY));
            ui.color_edit_button_srgba_unmultiplied(&mut self.brush_color);
            if studio_ui::action(ui,Icon::Nib,tr(lang,"Brush library","الفرش"),SKY,true,self.extras.picker_open).clicked(){
                self.extras.picker_open=true;
            }
            if studio_ui::action(ui,Icon::Dropper,tr(lang,"Eyedropper","القطارة"),MINT,true,false).clicked(){
                self.active_tool_ui=ActiveToolUI::Eyedropper;
            }
        });
        let [r,g,b,_]=self.brush_color;
        let hex=format!("#{r:02X}{g:02X}{b:02X}");
        if ui.small_button(&hex).on_hover_text(tr(lang,"Copy hex","نسخ كود اللون")).clicked(){
            ui.ctx().copy_text(hex);
        }
        ui.add_space(3.);
        let palette=|ui:&mut egui::Ui, colors:&[[u8;4]], chosen:&mut [u8;4]|{
            let width=ui.available_width();
            let cols=if width>=164.{6}else{4};
            let dim=((width-4.*(cols-1) as f32)/cols as f32).floor().clamp(19.,34.);
            for row in colors.chunks(cols){
                ui.horizontal(|ui|{
                    ui.spacing_mut().item_spacing.x=4.;
                    for &rgba in row{
                        let (rect,response)=ui.allocate_exact_size(egui::vec2(dim,dim.min(27.)),egui::Sense::click());
                        let [r,g,b,_]=rgba;
                        ui.painter().rect_filled(rect.shrink(1.),5.,egui::Color32::from_rgb(r,g,b));
                        let selected=*chosen==rgba;
                        if selected||response.hovered(){
                            ui.painter().rect_stroke(rect,5.,egui::Stroke::new(1.5_f32,if selected{SKY}else{egui::Color32::WHITE}));
                        }
                        if response.on_hover_text(format!("#{r:02X}{g:02X}{b:02X}")).clicked(){*chosen=rgba;}
                    }
                });
            }
        };
        let colors=BASIC_COLORS.map(|([r,g,b],_)|[r,g,b,255]);
        palette(ui,&colors,&mut self.brush_color);
        let recent=&self.config.paint.recent;
        if !recent.is_empty(){
            ui.separator();
            ui.small(tr(lang,"Recent","آخر الألوان"));
            palette(ui,&recent[..recent.len().min(12)],&mut self.brush_color);
        }
        ui.separator();
        ui.small(format!("{} × {} px",self.project.width,self.project.height));
    }

    pub fn color_and_symmetry(&mut self, ui: &mut egui::Ui, lang: AppLang, expanded: bool) {
        egui::CollapsingHeader::new(tr(lang, "Colors", "الألوان"))
            .default_open(expanded)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (rgb, en_name) in BASIC_COLORS {
                        let color = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                        let selected = self.brush_color[0..3] == rgb;
                        let button = egui::Button::new(" ")
                            .fill(color)
                            .stroke(if selected {
                                egui::Stroke::new(2.0_f32, egui::Color32::YELLOW)
                            } else {
                                egui::Stroke::new(1.0_f32, egui::Color32::GRAY)
                            })
                            .min_size(egui::vec2(27.0, 27.0));
                        if ui.add(button).on_hover_text(en_name).clicked() {
                            self.brush_color = [rgb[0], rgb[1], rgb[2], 255];
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(tr(lang, "Custom color:", "لون مخصص:"));
                    ui.color_edit_button_srgba_unmultiplied(&mut self.brush_color);
                });
                self.color_tools(ui,lang);
            });
        ui.add_space(8.0);
        ui.separator();
        egui::CollapsingHeader::new(tr(lang, "Symmetry Mirroring", "الرسم المتماثل"))
            .default_open(expanded)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (mode, en, ar) in [
                        (SymmetryMode::Off, "Symmetry off", "إيقاف التماثل"),
                        (
                            SymmetryMode::Horizontal,
                            "Mirror left / right",
                            "تماثل يمين / شمال",
                        ),
                        (
                            SymmetryMode::Vertical,
                            "Mirror top / bottom",
                            "تماثل فوق / تحت",
                        ),
                        (
                            SymmetryMode::Quad,
                            "Four-way quadrant symmetry",
                            "تماثل الأربع مربعات",
                        ),
                    ] {
                        let active = self.symmetry_mode == mode;
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(38.0, 32.0), egui::Sense::click());
                        ui.painter().rect_filled(
                            rect,
                            5.0,
                            if active {
                                egui::Color32::from_rgb(29, 105, 151)
                            } else if response.hovered() {
                                egui::Color32::from_rgb(59, 62, 70)
                            } else {
                                egui::Color32::from_rgb(43, 45, 52)
                            },
                        );
                        draw_symmetry_icon(ui.painter(), rect.shrink(4.0), mode, active);
                        if response.on_hover_text(tr(lang, en, ar)).clicked() {
                            self.symmetry_mode = mode;
                        }
                    }
                });
                if ui
                    .checkbox(
                        &mut self.config.symmetry_axis_guide,
                        tr(lang, "Show symmetry divider", "إظهار الخط الفاصل للتماثل"),
                    )
                    .changed()
                {
                    self.config.save();
                }
            });
    }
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
        ui.horizontal_wrapped(|ui| {
            ui.label(if self.extras.gradient.active {
                tr(lang, "Start", "البداية")
            } else {
                tr(lang, "Color", "اللون")
            });
            ui.color_edit_button_srgba_unmultiplied(&mut self.brush_color);
            if self.extras.gradient.active {
                if ui
                    .small_button("⇄")
                    .on_hover_text(tr(lang, "Swap", "بدّل اللونين"))
                    .clicked()
                {
                    std::mem::swap(&mut self.brush_color, &mut self.extras.gradient.end);
                }
                ui.label(tr(lang, "End", "النهاية"));
                ui.color_edit_button_srgba_unmultiplied(&mut self.extras.gradient.end);
            }
        });
        if self.extras.gradient.active {
            ui.add(
                egui::Slider::new(&mut self.extras.gradient.balance, 5..=95)
                    .suffix("%")
                    .text(tr(lang, "Start share", "نسبة البداية")),
            );
        }
        let mut stroke = self.brush_sample();
        if self.motion.active && self.active_tool_ui == ActiveToolUI::Brush {
            stroke.brush_texture_id = Some(self.motion.descriptor());
        }
        if self.extras.gradient.active {
            self.extras
                .gradient
                .sample(ui, self.brush_color, self.brush_opacity);
        } else {
            self.brush_library.sample(ui, stroke);
        }
    }
    fn advanced_controls(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        ui.collapsing(
            tr(
                lang,
                "Stabilizer, tip & dynamics",
                "الثبات وشكل السن",
            ),
            |ui| {
                if ui.checkbox(&mut self.config.paint.raw_pen,tr(lang,"Direct input","استجابة فورية"))
                    .on_hover_text(tr(lang,"Skip position smoothing. Pressure is preserved.","من غير تأخير المثبّت، مع حساسية الضغط")).changed(){self.config.save();}
                ui.add_enabled_ui(!self.config.paint.raw_pen,|ui|ui.horizontal(|ui| {
                    ui.label(tr(lang, "Stabilizer", "الثبات"));
                    ui.add(egui::Slider::new(&mut self.stabilizer_strength, 0.0..=0.75));
                }));
                ui.collapsing(
                    tr(lang, "Brush dynamics", "ديناميكية الفرشة"),
                    |ui| {
                        ui.add(
                            egui::Slider::new(&mut self.brush_library.engine.smoothing, 0.0..=1.0)
                                .text(tr(lang, "Pressure smoothing", "تنعيم الضغط")),
                        );
                        ui.add(
                            egui::Slider::new(&mut self.brush_library.engine.taper, 0.0..=1.0)
                                .text(tr(lang, "Taper ends", "ترقيق الأطراف")),
                        );
                        ui.small(tr(
                            lang,
                            "Taper is applied on release. It also works with a mouse.",
                            "ترقيق الطرفين بيظهر لما ترفع القلم، وبيشتغل مع الماوس كمان.",
                        ));
                        if ui
                            .small_button(tr(lang, "Reset dynamics", "استرجاع الافتراضي"))
                            .clicked()
                        {
                            self.brush_library.engine = Default::default();
                        }
                    },
                );
                if ui.checkbox(&mut self.config.gpu_brushes,
                    tr(lang, "GPU textured brushes", "تسريع فرش الخامات بكارت الشاشة")).changed() {
                    self.config.save();
                }
                let mut drawing_assist_changed = false;
                drawing_assist_changed |= ui
                    .checkbox(
                        &mut self.config.perspective_snap_enabled,
                        tr(lang, "Perspective Snap", "تثبيت على المنظور"),
                    )
                    .changed();
                drawing_assist_changed |= ui
                    .checkbox(
                        &mut self.config.smart_shape_enabled,
                        tr(lang, "Smart Shape", "شكل ذكي"),
                    )
                    .changed();
                drawing_assist_changed|=ui.add_enabled(!self.config.smart_shape_enabled,
                    egui::Checkbox::new(&mut self.config.paint.snap_on_hold,tr(lang,"Hold to snap (0.55 s)","ثبّت القلم لتحويل الخط لشكل (٠٫٥٥ ثانية)"))).changed();
                if drawing_assist_changed {
                    self.config.save();
                }
                ui.separator();
                ui.strong(tr(lang, "Brush Tip Shape", "شكل الفرشة"));
                ui.horizontal_wrapped(|ui| {
                    for (shape, en, ar) in [
                        (BrushTipShape::Round, "● Circle", "● دائري"),
                        (BrushTipShape::Square, "■ Square", "■ مربع"),
                        (BrushTipShape::Triangle, "▲ Triangle", "▲ مثلث"),
                        (BrushTipShape::Pentagon, "⬟ Pentagon", "⬟ خماسي"),
                        (BrushTipShape::TallRectangle, "▮ Tall", "▮ مستطيل طويل"),
                        (BrushTipShape::WideRectangle, "▬ Wide", "▬ مستطيل عريض"),
                    ] {
                        ui.selectable_value(&mut self.brush_tip_shape, shape, tr(lang, en, ar));
                    }
                });
            },
        );
    }

    fn brush_sample(&self) -> Stroke {
        Stroke {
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
                .map(|id| format!("custom:{id}")).or_else(||self.brush_library.pencil.map(|v|v.key.to_string())),
        }
    }

    pub fn centered_brush(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        let x = ui.ctx().screen_rect().center().x - 111.;
        if x < ui.next_widget_position().x {
            // In a narrow window give the brush its own centered row.
            let at = egui::pos2(x.max(0.), ui.min_rect().bottom() + 4.);
            let r = egui::Rect::from_min_size(at, egui::vec2(222., 28.));
            ui.expand_to_include_rect(r);
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(r)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            self.brush_dropdown(&mut child, lang);
        } else {
            ui.add_space(x - ui.next_widget_position().x);
            self.brush_dropdown(ui, lang);
        }
    }

    pub(crate) fn brush_dropdown(&mut self, ui: &mut egui::Ui, lang: AppLang) {
        let name = if self.extras.gradient.active {
            tr(lang, "Blend ink", "الدمج")
        } else if self.motion.active {
            tr(lang, "Wiggle", "متحرّكة")
        }else if let Some(p)=self.brush_library.pencil{tr(lang,p.en,p.ar)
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
        let (r, button) = ui.allocate_exact_size(egui::vec2(153., 26.), egui::Sense::click());
        let p = ui.painter().with_clip_rect(ui.clip_rect().intersect(r));
        let accent = if self.config.vip() {
            egui::Color32::from_rgb(255, 203, 86)
        } else {
            studio_ui::SKY
        };
        p.rect_filled(
            r,
            7.,
            if button.hovered() || self.extras.picker_open {
                egui::Color32::from_rgb(83, 57, 35)
            } else {
                egui::Color32::from_rgb(53, 44, 40)
            },
        );
        let sample =
            egui::Rect::from_min_size(r.left_top() + egui::vec2(4., 3.), egui::vec2(68., 20.));
        let [red, green, blue, _] = if self.motion.active {
            studio_ui::MINT.to_array()
        } else {
            self.brush_color
        };
        p.rect_filled(
            sample,
            5.,
            if red as usize + 2 * green as usize + blue as usize > 550 {
                egui::Color32::from_gray(38)
            } else {
                egui::Color32::from_rgb(255, 237, 204)
            },
        );
        let p2 = p.with_clip_rect(sample.intersect(p.clip_rect()));
        if self.extras.gradient.active {
            self.extras
                .gradient
                .paint_sample(&p2, sample, self.brush_color, 1.);
        } else {
            let mut stroke = self.brush_sample();
            stroke.base_width = 5.;
            stroke.opacity = stroke.opacity.max(0.45);
            stroke.points = (0..=24)
                .map(|n| {
                    let t = n as f32 / 24.;
                    StrokePoint {
                        x: 4. + t * 60.,
                        y: 10. + (t * std::f32::consts::TAU).sin() * 3.,
                        pressure: 0.25 + 0.75 * (t * std::f32::consts::PI).sin(),
                    }
                })
                .collect();
            if self.motion.active {
                stroke.brush_preset = KritaBrushPreset::GPenInk;
                stroke.color = studio_ui::MINT.to_array();
            }
            brushes::draw_stroke_pro(&p2, &stroke, None, 1., 1., 0., 0., &|pos| {
                sample.min + pos.to_vec2()
            });
        }
        p.with_clip_rect(p.clip_rect().intersect(egui::Rect::from_min_max(
            sample.right_top(),
            r.right_bottom() - egui::vec2(14., 0.),
        )))
        .text(
            r.left_center() + egui::vec2(77., 0.),
            egui::Align2::LEFT_CENTER,
            &name,
            egui::FontId::proportional(12.),
            accent,
        );
        let d = r.right_center() - egui::vec2(9., 1.);
        p.add(egui::Shape::line(
            vec![
                d - egui::vec2(3., 0.),
                d + egui::vec2(0., 3.),
                d + egui::vec2(3., 0.),
            ],
            egui::Stroke::new(1.5_f32, accent),
        ));
        if button
            .on_hover_text(format!(
                "{} · {}",
                tr(lang, "Brush library", "مكتبة الفرش"),
                name
            ))
            .clicked()
        {
            self.extras.picker_open = !self.extras.picker_open;
        }
        ui.add(
            egui::DragValue::new(&mut self.brush_size)
                .range(1.0..=120.)
                .speed(0.25)
                .suffix(" px"),
        );
        let ctx = ui.ctx().clone();
        let id = egui::Id::new("brush_library_dropdown");
        let open = ctx.animate_bool(id.with("slide"), self.extras.picker_open);
        if open <= 0. {
            return;
        }
        let width = (ctx.screen_rect().width() - 40.).clamp(205., 392.);
        let at = egui::pos2(
            (r.center().x + 28. - width * 0.5 - 6.).max(2.),
            r.bottom() + 5. - (1. - open) * 9.,
        );
        let area = egui::Area::new(id)
            .order(egui::Order::Foreground)
            .fixed_pos(at)
            .movable(false)
            .fade_in(false)
            .show(&ctx, |ui| {
                if !self.extras.picker_open {
                    ui.disable();
                }
                ui.multiply_opacity(open);
                egui::Frame::popup(ui.style())
                    .inner_margin(10.)
                    .rounding(10.)
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.spacing_mut().item_spacing = egui::vec2(6., 6.);
                        // Area remembers its previous minimum size. Grow the viewport
                        // explicitly or it can get stuck at the first animation frame.
                        let height = ((ctx.screen_rect().bottom() - r.bottom() - 40.)
                            .clamp(90., 690.)
                            * open)
                            .max(1.);
                        ui.set_max_height(height);
                        egui::ScrollArea::vertical()
                            .id_salt("brush_popup")
                            .max_height(height)
                            .min_scrolled_height(height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                self.brush_picker(ui, lang);
                            });
                    });
            });
        if !ctx.memory(|m| m.any_popup_open())
            && ctx.input(|i| {
                i.key_pressed(egui::Key::Escape)
                    || (i.pointer.any_pressed()
                        && i.pointer.interact_pos().is_some_and(|pos| {
                            !r.contains(pos) && !area.response.rect.contains(pos)
                        }))
            })
        {
            self.extras.picker_open = false;
        }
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
        if self.motion.active || self.motion.paused {
            ui.collapsing(
                tr(lang, "Wiggle settings", "إعدادات الحركة"),
                |ui| {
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
                                if self.project.layers.get(self.active_layer_idx).is_some_and(|l|l.end_frame()==1 && !l.is_guide)
                                    && self.workspace_mode == WorkspaceMode::AnimationStudio
                                    && !self.view_only()
                                    && ui
                                        .button(tr(
                                            lang,
                                            "Extend to 2 seconds",
                                            "مدّ اللير لثانيتين",
                                        ))
                                        .clicked()
                                {
                                    self.extend_layer_tail((self.project.fps.clamp(1,240)*2) as usize - 1);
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
                },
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
                                        .swatch(
                                            ui,
                                            &tr(lang, "Wiggle", "متحرّكة"),
                                            self.active_tool_ui == ActiveToolUI::Brush,
                                        )
                                        .clicked()
                                    {
                                        self.activate_wiggle();
                                        self.play_sfx(SfxType::UiClick);
                                        self.active_tool_ui = ActiveToolUI::Brush;
                                        self.extras.picker_open = false;
                                    }
                                }
                                if self.brush_library.matches(
                                    Some(KritaBrushPreset::GPenInk),
                                    "Blend ink gradient",
                                    "الدمج تدرج",
                                ) {
                                    found = true;
                                    let (r, hit) = ui.allocate_exact_size(
                                        egui::vec2(ui.available_width(), 55.),
                                        egui::Sense::click(),
                                    );
                                    let p = ui.painter();
                                    p.rect_filled(
                                        r,
                                        7.,
                                        if self.extras.gradient.active || hit.hovered() {
                                            egui::Color32::from_rgb(126, 76, 34)
                                        } else {
                                            egui::Color32::from_rgb(36, 40, 50)
                                        },
                                    );
                                    p.text(
                                        r.left_top() + egui::vec2(10., 5.),
                                        egui::Align2::LEFT_TOP,
                                        tr(lang, "Blend ink", "الدمج"),
                                        egui::FontId::proportional(13.),
                                        egui::Color32::WHITE,
                                    );
                                    let strip = egui::Rect::from_min_max(
                                        r.left_top() + egui::vec2(8., 22.),
                                        r.right_bottom() - egui::vec2(8., 3.),
                                    );
                                    self.extras.gradient.paint_sample(
                                        p,
                                        strip,
                                        [255, 194, 76, 255],
                                        1.,
                                    );
                                    if hit.clicked() {
                                        self.motion.active = false; self.brush_library.pencil=None;
                                        self.active_custom_brush = None;
                                        self.active_krita_brush = KritaBrushPreset::GPenInk;
                                        self.active_tool_ui = ActiveToolUI::Brush;
                                        self.extras.gradient.active = true;
                                        self.extras.picker_open = false;
                                        self.play_sfx(SfxType::UiClick);
                                    }
                                }
                                for (preset, en, ar) in KritaBrushPreset::MENU {
                                    if !self.brush_library.matches(Some(preset), en, ar) {
                                        continue;
                                    }
                                    found = true;
                                    let short_name = tr(lang, en, ar);
                                    let is_sel = !self.motion.active
                                        && !self.extras.gradient.active
                                        && self.active_custom_brush.is_none()
                                        && self.brush_library.pencil.is_none() && self.active_krita_brush == preset;
                                    let resp = self.brush_library.swatch(
                                        ui,
                                        &short_name,
                                        preset,
                                        None,
                                        is_sel,
                                        false,
                                    );
                                    if resp.on_hover_text(fix_ar(preset.label())).clicked() {
                                        self.extras.gradient.active = false;
                                        self.motion.active = false; self.brush_library.pencil=None;
                                        self.active_custom_brush = None;
                                        self.active_krita_brush = preset;
                                        self.brush_opacity = preset.default_opacity();
                                        self.play_sfx(SfxType::UiClick);
                                        self.active_tool_ui = ActiveToolUI::Brush;
                                        self.extras.picker_open = false;
                                    }
                                }

                                for v in hybrid::PENCILS{
                                    let preset=KritaBrushPreset::GraphitePencil;
                                    if !self.brush_library.matches(Some(preset),v.en,v.ar){continue}
                                    found=true;
                                    let selected=self.brush_library.pencil.is_some_and(|p|p.key==v.key);
                                    let resp=self.brush_library.swatch(ui,&tr(lang,v.en,v.ar),preset,Some(v.key),selected,false);
                                    if resp.on_hover_text(format!("{} px · {}%",v.size,(v.opacity*100.).round())).clicked(){
                                        self.extras.gradient.active=false;self.motion.active=false;
                                        self.active_custom_brush=None;
                                        self.active_krita_brush=preset;
                                        self.brush_library.pencil=Some(v);
                                        self.brush_opacity=v.opacity;
                                        self.brush_size=v.size;
                                        self.brush_tip_shape=BrushTipShape::Round;
                                        self.play_sfx(SfxType::UiClick);
                                        self.active_tool_ui=ActiveToolUI::Brush;
                                        self.extras.picker_open=false;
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
                                            self.extras.gradient.active = false;
                                            self.motion.active = false; self.brush_library.pencil=None;
                                            self.active_custom_brush = Some(meta.id.clone());
                                            self.active_krita_brush = KritaBrushPreset::GPenInk;
                                            self.brush_size = meta.default_size.clamp(1.0, 120.0);
                                            self.brush_opacity = meta.opacity;
                                            self.play_sfx(SfxType::UiClick);
                                            self.active_tool_ui = ActiveToolUI::Brush;
                                            self.extras.picker_open = false;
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

        egui::CollapsingHeader::new(tr(lang,"Paint inside","تلوين داخل الحدود")).show(ui,|ui|self.mask_controls(ui,lang));
        self.advanced_controls(ui, lang);
        self.color_and_symmetry(ui, lang, false);
        if let Some(id) = delete_custom_brush {
            custom_brush::delete_brush(&id);
            self.custom_brushes.retain(|b| b.id != id);
            if self.active_custom_brush.as_deref() == Some(id.as_str()) {
                self.extras.gradient.active = false;
                self.motion.active = false; self.brush_library.pencil=None;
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
                self.extras.gradient.active = false;
                self.motion.active = false; self.brush_library.pencil=None;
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
                    egui::menu::bar(ui, |ui| app.centered_brush(ui, lang));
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
            assert!(
                (toolbar[0].1.x - 450.).abs() < 45.,
                "Toolbar should be centered {toolbar:?}"
            );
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
            click(&mut app, &ctx, lang, closed[0].1);
            let blend = tr(lang, "Blend ink", "الدمج");
            let list = frame(&mut app, &ctx, lang, vec![]);
            let at = list
                .iter()
                .find(|(text, _)| text == &blend)
                .unwrap_or_else(|| panic!("{list:?}"))
                .1;
            click(&mut app, &ctx, lang, at);
            assert!(app.extras.gradient.active && !app.extras.picker_open && !app.motion.active);
            click(&mut app, &ctx, lang, toolbar[0].1);
            let reopened = frame(&mut app, &ctx, lang, vec![]);
            assert!(
                reopened
                    .iter()
                    .any(|(text, _)| text == &tr(lang, "Start share", "نسبة البداية")),
                "{reopened:?}"
            );
        }
    }
}
#[test]
fn responsive_popup_grows_beyond_first_frame_and_stays_centered() {
    let ctx = egui::Context::default();
    let mut app = StickApp::new(&ctx);
    let mut time = 0.;
    for width in [1920., 1366., 820., 600.] {
        let mut render = |app: &mut StickApp| {
            time += 0.04;
            ctx.run(
                egui::RawInput {
                    time: Some(time),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 690.),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    apply_user_theme(ctx, &app.config);
                    egui::TopBottomPanel::top("qa_top").show(ctx, |ui| {
                        egui::menu::bar(ui, |ui| {
                            ui.allocate_exact_size(egui::vec2(332., 24.), egui::Sense::hover());
                            app.centered_brush(ui, AppLang::English);
                        });
                    });
                },
            )
        };
        app.extras.picker_open = false;
        for _ in 0..8 {
            render(&mut app);
        }
        let button = render(&mut app);
        let (center, clip) = button
            .shapes
            .iter()
            .find_map(|s| {
                if let egui::Shape::Text(t) = &s.shape {
                    if !t.galley.text().contains("px") {
                        Some((t.pos + t.galley.size() / 2., s.clip_rect))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .unwrap();
        assert!(
            (center.x - width * 0.5).abs() < 45. && clip.contains(center),
            "{center:?} clip {clip:?} width {width}"
        );
        app.extras.picker_open = true;
        let mut sizes = vec![];
        for _ in 0..12 {
            render(&mut app);
            if let Some(r) = ctx.memory(|m| m.area_rect(egui::Id::new("brush_library_dropdown"))) {
                sizes.push(r.height().round() as i32);
            }
        }
        assert!(sizes.iter().any(|h| *h > 20 && *h < 400));
        assert!(sizes.last().unwrap() > &400);
    }
}

#[cfg(test)]
#[test]
fn compact_palette_fits_narrow_properties_and_shows_local_history(){
    for lang in [AppLang::Arabic,AppLang::English] {
        for width in [148.,180.,260.]{
            let ctx=egui::Context::default();
            let mut app=StickApp::new(&ctx);
            app.brush_color=[20,70,120,255];
            app.config.paint.recent=vec![[11,121,240,255];12];
            let mut used=0.;
            let out=ctx.run(Default::default(),|ctx|{
                egui::CentralPanel::default().show(ctx,|ui|{
                    ui.allocate_ui_with_layout(egui::vec2(width,600.),egui::Layout::top_down(egui::Align::Min),|ui|{
                        app.quick_colors(ui,lang);
                        used=ui.min_rect().width();
                    });
                });
            });
            assert!(used<=width+0.5,"palette used {used} of {width}");
            assert!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()=="#144678")));
            assert_eq!(app.brush_color,[20,70,120,255]);
        }
    }
}
