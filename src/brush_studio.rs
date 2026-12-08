//! Non-destructive editor for normalized imported stamp brushes.
use crate::{AppLang,tr,custom_brush::{self,CustomBrushMeta,CustomBrushRenderMode}};

const DUAL_BLEND_OPTIONS:[(&str,&str,&str);17]=[
    ("Nrml","Normal","عادي"),("Mltp","Multiply","ضرب"),("Drkn","Darken","تغميق"),
    ("Lghn","Lighten","تفتيح"),("Scrn","Screen","شاشة"),("Ovrl","Overlay","تراكب"),
    ("SftL","Soft Light","ضوء ناعم"),("HrdL","Hard Light","ضوء قوي"),
    ("CBrn","Color Burn","حرق لوني"),("CDdg","Color Dodge","تفتيح لوني"),
    ("linearBurn","Linear Burn","حرق خطي"),("hardMix","Hard Mix","مزج قوي"),
    ("Dfrn","Difference","اختلاف"),("Xclu","Exclusion","استثناء"),
    ("Sbtr","Subtract","طرح"),("Add ","Add","إضافة"),("Div ","Divide","قسمة"),
];
use eframe::egui;
use crate::project::StrokePoint;
const MAX_TEST_STROKES:usize=4;
const MAX_TEST_POINTS:usize=96;

pub struct BrushStudio{
    original:CustomBrushMeta,
    pub edited:CustomBrushMeta,
    pub resources:custom_brush::StudioResources,
    selected_tip:usize,
    resource_error:String,
    texture:Option<egui::TextureHandle>,
    last_preview:Option<CustomBrushMeta>,
    error:String,
    freehand:bool,
    paths:Vec<Vec<StrokePoint>>,
    test_pressure:f32,
    test_color:egui::Color32,
    preview_dirty:bool,
    last_render:f64,
}
impl BrushStudio{
    pub fn new(meta:&CustomBrushMeta)->Self{
        let mut edited=meta.clone();edited.name=format!("{} Copy",meta.name);
        Self{original:meta.clone(),edited,resources:Default::default(),selected_tip:0,resource_error:String::new(),texture:None,last_preview:None,error:String::new(),
            freehand:false,paths:Vec::new(),test_pressure:0.7,test_color:egui::Color32::from_rgb(30,95,210),preview_dirty:true,last_render:-1.0}
    }
    fn choose_resource(&mut self,kind:custom_brush::StudioResourceKind)->bool{
        let Some(path)=rfd::FileDialog::new().add_filter("Brush image",&["png","jpg","jpeg","webp","bmp","tif","tiff","gif","tga","pgm","ppm","pbm"]).pick_file()
            else{return false;};
        match self.resources.import(&mut self.edited,kind,&path){
            Ok(())=>{self.resource_error.clear();self.preview_dirty=true;true}
            Err(e)=>{self.resource_error=e;false}
        }
    }
    pub fn show(&mut self,ctx:&egui::Context,lang:AppLang)->(bool,bool){
        let mut open=true;let mut save=false;let mut cancel=false;
        egui::Window::new(tr(lang,"Brush Studio","استوديو الفرش"))
            .id(egui::Id::new("stick_brush_studio"))
            .open(&mut open).resizable(true).default_width(470.0)
            .show(ctx,|ui|{
                egui::ScrollArea::vertical().max_height(650.0).show(ui,|ui|{
                    ui.label(tr(lang,"Save as a new brush. Existing drawings stay unchanged.","احفظ كفرشة جديدة. الرسومات القديمة مش هتتغير."));
                    ui.label(tr(lang,"Name","الاسم"));ui.text_edit_singleline(&mut self.edited.name);
                    ui.separator();
                    ui.collapsing(tr(lang,"Brush resources","موارد الفرشة"),|ui|{
                        use custom_brush::StudioResourceKind as K;
                        let count=self.edited.tip_paths.len();
                        self.selected_tip=self.selected_tip.min(count.saturating_sub(1));
                        ui.label(format!("{} {}/{}",tr(lang,"Primary tips","رؤوس الفرشة"),count,custom_brush::StudioResources::max_tips()));
                        egui::ComboBox::from_id_salt("studio_resource_tip")
                            .selected_text(self.edited.tip_paths.get(self.selected_tip).map(|p|self.resources.tip_name(p)).unwrap_or_default())
                            .show_ui(ui,|ui|{
                                for (i,path) in self.edited.tip_paths.iter().enumerate(){
                                    ui.selectable_value(&mut self.selected_tip,i,format!("{}: {}",i+1,self.resources.tip_name(path)));
                                }
                            });
                        ui.horizontal_wrapped(|ui|{
                            if ui.add_enabled(count<custom_brush::StudioResources::max_tips(),egui::Button::new(tr(lang,"Add image","إضافة صورة"))).clicked(){
                                if self.choose_resource(K::AddTip){self.selected_tip=self.edited.tip_paths.len()-1;}
                            }
                            if ui.add_enabled(count>0,egui::Button::new(tr(lang,"Replace","استبدال"))).clicked(){
                                self.choose_resource(K::ReplaceTip(self.selected_tip));
                            }
                            if ui.add_enabled(count>1,egui::Button::new(tr(lang,"Remove","حذف"))).clicked(){
                                self.resources.remove_tip(&mut self.edited,self.selected_tip);
                                self.selected_tip=self.selected_tip.min(self.edited.tip_paths.len().saturating_sub(1));
                            }
                            if ui.add_enabled(self.selected_tip>0,egui::Button::new("↑")).clicked(){
                                if self.resources.move_tip(&mut self.edited,self.selected_tip,self.selected_tip-1){self.selected_tip-=1;}
                            }
                            if ui.add_enabled(self.selected_tip+1<count,egui::Button::new("↓")).clicked(){
                                if self.resources.move_tip(&mut self.edited,self.selected_tip,self.selected_tip+1){self.selected_tip+=1;}
                            }
                        });
                        ui.horizontal_wrapped(|ui|{
                            ui.label(tr(lang,"Grain","الخامة"));
                            if ui.button(tr(lang,"Add / replace","إضافة / استبدال")).clicked(){self.choose_resource(K::Grain);}
                            if ui.add_enabled(self.edited.grain.is_some(),egui::Button::new(tr(lang,"Remove","حذف"))).clicked(){
                                self.resources.remove_grain(&mut self.edited);
                            }
                        });
                        ui.horizontal_wrapped(|ui|{
                            ui.label(tr(lang,"Secondary tip","الرأس الثاني"));
                            if ui.button(tr(lang,"Add / replace","إضافة / استبدال")).clicked(){self.choose_resource(K::Dual);}
                            if ui.add_enabled(self.edited.dual.is_some(),egui::Button::new(tr(lang,"Remove","حذف"))).clicked(){
                                self.resources.remove_dual(&mut self.edited);
                            }
                        });
                        ui.small(tr(lang,"Transparent images use alpha; opaque tip images use dark areas as ink. Grain uses grayscale brightness. Max normalized side: 512 px.",
                            "الصور الشفافة تستخدم الشفافية، والصور المعتمة تستخدم المناطق الداكنة كحبر. الخامة تستخدم السطوع الرمادي. أقصى ضلع بعد التحويل 512 بكسل."));
                        if !self.resource_error.is_empty(){ui.colored_label(egui::Color32::LIGHT_RED,&self.resource_error);}
                    });
                    ui.collapsing(tr(lang,"Stroke and shape","الضربة والشكل"),|ui|{
                        let m=&mut self.edited;
                        slider(ui,&mut m.default_size,1.0..=120.0,tr(lang,"Size","الحجم"));
                        slider(ui,&mut m.spacing,0.02..=2.0,tr(lang,"Spacing","التباعد"));
                        slider(ui,&mut m.opacity,0.05..=1.0,tr(lang,"Opacity","الشفافية"));
                        slider(ui,&mut m.flow,0.02..=1.0,tr(lang,"Flow","التدفق"));
                        slider(ui,&mut m.angle_deg,0.0..=360.0,tr(lang,"Rotation","الدوران"));
                        slider(ui,&mut m.scatter,0.0..=3.0,tr(lang,"Scatter","التشتت"));
                        slider(ui,&mut m.tip_scale,0.05..=8.0,tr(lang,"Tip scale","حجم الرأس"));
                        ui.checkbox(&mut m.follow_stroke,tr(lang,"Follow stroke direction","اتبع اتجاه الضربة"));
                        ui.checkbox(&mut m.random_tip,tr(lang,"Random tip","رأس عشوائي"));
                        ui.horizontal(|ui|{
                            ui.selectable_value(&mut m.render_mode,CustomBrushRenderMode::Stamp,tr(lang,"Stamp","ختم"));
                            ui.selectable_value(&mut m.render_mode,CustomBrushRenderMode::Continuous,tr(lang,"Continuous","مستمر"));
                        });
                    });
                    ui.collapsing(tr(lang,"Primary tip dynamics","ديناميكية الرأس الأساسي"),|ui|{
                        let d=&mut self.edited.primary_dynamics;
                        slider(ui,&mut d.size_jitter,0.0..=1.0,tr(lang,"Size jitter","عشوائية الحجم"));
                        slider(ui,&mut d.angle_jitter,0.0..=180.0,tr(lang,"Angle jitter","عشوائية الزاوية"));
                        ui.add(egui::Slider::new(&mut d.scatter_count,1..=16).text(tr(lang,"Count","العدد")));
                        slider(ui,&mut d.count_jitter,0.0..=1.0,tr(lang,"Count jitter","عشوائية العدد"));
                        ui.checkbox(&mut d.scatter_both_axes,tr(lang,"Scatter on both axes","تشتت في الاتجاهين"));
                        ui.checkbox(&mut d.scatter_pressure,tr(lang,"Scatter follows pressure","التشتت يتبع الضغط"));
                        ui.checkbox(&mut d.count_pressure,tr(lang,"Count follows pressure","العدد يتبع الضغط"));
                        ui.checkbox(&mut d.flip_x,tr(lang,"Random horizontal flip","قلب أفقي عشوائي"));
                        ui.checkbox(&mut d.flip_y,tr(lang,"Random vertical flip","قلب رأسي عشوائي"));
                    });
                    ui.collapsing(tr(lang,"Native pen dynamics","ديناميكية القلم الأصلية"),|ui|{
                        let d=&mut self.edited.primary_dynamics;
                        slider(ui,&mut d.tilt_size,0.0..=1.0,tr(lang,"Size growth with tilt","زيادة الحجم مع الميل"));
                        slider(ui,&mut d.tilt_roundness,0.0..=1.0,tr(lang,"Flatten tip with tilt","تسطيح الرأس مع الميل"));
                        ui.checkbox(&mut d.barrel_rotation,tr(lang,"Add barrel rotation","إضافة دوران القلم"));
                        ui.checkbox(&mut d.tilt_direction,tr(lang,"Follow pen tilt direction","اتبع اتجاه ميل القلم"));
                        ui.small(tr(lang,"Measured tilt direction overrides stroke direction when available.",
                            "اتجاه الميل المقاس يحل محل اتجاه الضربة عند توفره."));
                        ui.small(tr(lang,"Requires real Windows Ink pose. Mouse and missing channels remain neutral.",
                            "يتطلب بيانات ميل ودوران حقيقية من Windows Ink. الماوس والبيانات غير المتاحة بدون تأثير."));
                    });
                    ui.collapsing(tr(lang,"Velocity dynamics","ديناميكية سرعة الرسم"),|ui|{
                        let d=&mut self.edited.primary_dynamics;
                        slider(ui,&mut d.velocity_reference,1.0..=20_000.0,tr(lang,"Reference speed (px/s)","السرعة المرجعية (بكسل/ث)"));
                        slider(ui,&mut d.velocity_size,0.0..=1.0,tr(lang,"Reduce size at speed","تقليل الحجم مع السرعة"));
                        slider(ui,&mut d.velocity_flow,0.0..=1.0,tr(lang,"Reduce flow at speed","تقليل التدفق مع السرعة"));
                        ui.small(tr(lang,"Based on timed canvas input batches, not hardware packet timestamps. Missing speed is neutral.",
                            "تعتمد على توقيت دفعات الإدخال داخل اللوحة، وليس توقيت كل حزمة قلم. البيانات غير المتاحة بدون تأثير."));
                    });
                    ui.collapsing(tr(lang,"Stroke direction and distance","اتجاه الضربة والمسافة"),|ui|{
                        let d=&mut self.edited.primary_dynamics;
                        ui.checkbox(&mut d.initial_direction,tr(lang,"Lock to initial stroke direction","ثبّت اتجاه بداية الضربة"));
                        slider(ui,&mut d.direction_smoothing,0.0..=1000.0,tr(lang,"Direction smoothing (px)","تنعيم الاتجاه بالبكسل"));
                        slider(ui,&mut d.fade_distance,0.0..=100_000.0,tr(lang,"Fade distance (px)","مسافة التلاشي بالبكسل"));
                        slider(ui,&mut d.fade_size,0.0..=1.0,tr(lang,"Size fade amount","مقدار تلاشي الحجم"));
                        slider(ui,&mut d.fade_flow,0.0..=1.0,tr(lang,"Flow fade amount","مقدار تلاشي الحبر"));
                        ui.small(tr(lang,"Smoothing applies when Follow stroke is enabled. Zero fade distance disables fading.",
                            "التنعيم يعمل مع تتبع اتجاه الضربة. مسافة تلاشي صفر تعطل التلاشي."));
                    });
                    ui.collapsing(tr(lang,"Transfer and roundness","تدفق الحبر والاستدارة"),|ui|{
                        let d=&mut self.edited.primary_dynamics;
                        slider(ui,&mut d.opacity_jitter,0.0..=1.0,tr(lang,"Opacity jitter","عشوائية الشفافية"));
                        slider(ui,&mut d.opacity_min,0.0..=1.0,tr(lang,"Opacity jitter minimum","أدنى شفافية للعشوائية"));
                        slider(ui,&mut d.flow_jitter,0.0..=1.0,tr(lang,"Flow jitter","عشوائية التدفق"));
                        slider(ui,&mut d.flow_min,0.0..=1.0,tr(lang,"Minimum flow factor","أدنى معامل للتدفق"));
                        ui.checkbox(&mut d.flow_pressure,tr(lang,"Flow follows pressure","التدفق يتبع الضغط"));
                        slider(ui,&mut d.roundness_jitter,0.0..=1.0,tr(lang,"Roundness jitter","عشوائية الاستدارة"));
                        slider(ui,&mut d.roundness_min,0.05..=1.0,tr(lang,"Minimum relative roundness","أدنى استدارة نسبية"));
                        ui.checkbox(&mut d.roundness_pressure,tr(lang,"Roundness follows pressure","الاستدارة تتبع الضغط"));
                        ui.small(tr(lang,"Opacity and flow factors multiply per stamp; roundness scales the existing tip shape.",
                            "معاملات الشفافية والتدفق بتتضرب لكل ختم، والاستدارة بتغيّر شكل الرأس الموجود."));
                    });
                    ui.collapsing(tr(lang,"Pen pressure","ضغط القلم"),|ui|{
                        let m=&mut self.edited;
                        slider(ui,&mut m.size_pressure,0.0..=1.0,tr(lang,"Size response","استجابة الحجم"));
                        slider(ui,&mut m.opacity_pressure,0.0..=1.0,tr(lang,"Opacity response","استجابة الشفافية"));
                        curve(ui,&mut m.pressure_curves.overall,tr(lang,"Overall midpoint","منتصف الضغط العام"),lang);
                        curve(ui,&mut m.pressure_curves.size,tr(lang,"Size midpoint","منتصف الحجم"),lang);
                        curve(ui,&mut m.pressure_curves.opacity,tr(lang,"Opacity midpoint","منتصف الشفافية"),lang);
                    });
                    if let Some(g)=&mut self.edited.grain{
                        ui.collapsing(tr(lang,"Grain texture","ملمس الفرشة"),|ui|{
                            slider(ui,&mut g.scale,0.05..=4.0,tr(lang,"Scale","الحجم"));
                            slider(ui,&mut g.depth,0.0..=1.0,tr(lang,"Depth","القوة"));
                            ui.checkbox(&mut g.invert,tr(lang,"Invert grain","اعكس الخامة"));
                            use custom_brush::GrainBlendMode as G;
                            let modes=[(G::Multiply,"Multiply","ضرب"),(G::Darken,"Darken","تغميق"),
                                (G::Subtract,"Subtract","طرح"),(G::LinearBurn,"Linear Burn","حرق خطي"),
                                (G::Overlay,"Overlay","تراكب"),(G::SoftLight,"Soft Light","ضوء ناعم"),
                                (G::HardLight,"Hard Light","ضوء قوي"),(G::ColorBurn,"Color Burn","حرق لوني"),
                                (G::Difference,"Difference","اختلاف")];
                            let selected=modes.iter().find(|(mode,_,_)|*mode==g.dynamics.blend_mode)
                                .map(|(_,en,ar)|tr(lang,*en,*ar)).unwrap_or_else(||tr(lang,"Multiply","ضرب"));
                            egui::ComboBox::from_label(tr(lang,"Texture blend","دمج الخامة"))
                                .selected_text(selected).show_ui(ui,|ui|{
                                    for (mode,en,ar) in modes{
                                        ui.selectable_value(&mut g.dynamics.blend_mode,mode,tr(lang,en,ar));
                                    }
                                });
                            ui.small(tr(lang,"Coverage-only blend: texture cannot extend ink outside the tip.",
                                "دمج لقناع التغطية: الخامة لا تضيف حبرًا خارج حدود الرأس."));
                            ui.checkbox(&mut g.canvas_fixed,tr(lang,"Lock texture to canvas","ثبّت الخامة على اللوحة"));
                            ui.checkbox(&mut g.dynamics.depth_pressure,tr(lang,"Depth follows pressure","عمق الخامة يتبع الضغط"));
                            slider(ui,&mut g.dynamics.depth_min,0.0..=1.0,tr(lang,"Minimum depth","أدنى عمق للخامة"));
                            slider(ui,&mut g.dynamics.depth_jitter,0.0..=1.0,tr(lang,"Depth jitter","عشوائية العمق"));
                            slider(ui,&mut g.dynamics.brightness,-1.0..=1.0,tr(lang,"Texture brightness","سطوع الخامة"));
                            slider(ui,&mut g.dynamics.contrast,-0.5..=1.0,tr(lang,"Texture contrast","تباين الخامة"));
                            ui.small(tr(lang,"Canvas mode uses document-pixel scale; tip mode follows brush size.","وضع اللوحة يستخدم مقياس بكسلات المشروع؛ وضع الرأس يتبع حجم الفرشة."));
                        });
                    }
                    if let Some(d)=&mut self.edited.dual{
                        ui.collapsing(tr(lang,"Dual tip","الرأس المزدوج"),|ui|{
                            slider(ui,&mut d.scale,0.05..=4.0,tr(lang,"Scale","الحجم"));
                            slider(ui,&mut d.angle_deg,0.0..=360.0,tr(lang,"Angle","الدوران"));
                            slider(ui,&mut d.strength,0.0..=1.0,tr(lang,"Strength","القوة"));
                            ui.checkbox(&mut d.independent,tr(lang,"Independent secondary stamps","أختام مستقلة للرأس الثاني"));
                            if !d.independent{
                                let selected=DUAL_BLEND_OPTIONS.iter().find(|(key,_,_)|*key==d.source_mode.as_str()).map(|(_,en,ar)|tr(lang,*en,*ar))
                                    .unwrap_or_else(||tr(lang,"Multiply (fallback)","ضرب (افتراضي)"));
                                egui::ComboBox::from_label(tr(lang,"Dual mask blend mode","وضع دمج قناع الرأس الثاني"))
                                    .selected_text(selected).show_ui(ui,|ui|{
                                        for (key,en,ar) in DUAL_BLEND_OPTIONS{
                                            if ui.selectable_value(&mut d.source_mode,key.to_owned(),tr(lang,en,ar)).changed(){self.preview_dirty=true;}
                                        }
                                    });
                                ui.small(tr(lang,"The secondary mask is combined with the primary tip using this mode.","يتم دمج قناع الرأس الثاني مع الرأس الأساسي بهذا الوضع."));
                            }else{
                                slider(ui,&mut d.spacing,0.1..=4.0,tr(lang,"Secondary spacing","تباعد الرأس الثاني"));
                                slider(ui,&mut d.scatter,0.0..=3.0,tr(lang,"Secondary scatter","تشتت الرأس الثاني"));
                                ui.add(egui::Slider::new(&mut d.scatter_count,1..=16).text(tr(lang,"Count","العدد")));
                                slider(ui,&mut d.count_jitter,0.0..=1.0,tr(lang,"Count jitter","عشوائية العدد"));
                                slider(ui,&mut d.size_jitter,0.0..=1.0,tr(lang,"Size jitter","عشوائية الحجم"));
                                ui.checkbox(&mut d.scatter_both_axes,tr(lang,"Scatter on both axes","تشتت في الاتجاهين"));
                                ui.checkbox(&mut d.scatter_pressure,tr(lang,"Scatter follows pressure","التشتت يتبع الضغط"));
                                ui.checkbox(&mut d.count_pressure,tr(lang,"Count follows pressure","العدد يتبع الضغط"));
                                ui.checkbox(&mut d.flip_x,tr(lang,"Random horizontal flip","قلب أفقي عشوائي"));
                                ui.checkbox(&mut d.flip_y,tr(lang,"Random vertical flip","قلب رأسي عشوائي"));
                                ui.checkbox(&mut d.follow_stroke,tr(lang,"Follow stroke direction","اتبع اتجاه الضربة"));
                                slider(ui,&mut d.angle_jitter,0.0..=180.0,tr(lang,"Angle jitter","عشوائية الزاوية"));
                                ui.small(tr(lang,"The secondary inherits the primary pressure curves. Blend mode is available in mask mode.","الرأس الثاني يرث منحنيات ضغط الرأس الأساسي. وضع الدمج متاح في وضع القناع."));
                            }
                        });
                    }
                    ui.collapsing(tr(lang,"Color dynamics","تغير الألوان"),|ui|{
                        for (i,(en,ar)) in [("Hue","درجة اللون"),("Saturation","التشبع"),("Brightness","السطوع")].into_iter().enumerate(){
                            slider(ui,&mut self.edited.color_dynamics.stroke[i],0.0..=1.0,format!("{}: {}",tr(lang,"Stroke","ضربة"),tr(lang,en,ar)));
                            slider(ui,&mut self.edited.color_dynamics.dab[i],0.0..=1.0,format!("{}: {}",tr(lang,"Dab","ختم"),tr(lang,en,ar)));
                        }
                    });
                    ui.collapsing(tr(lang,"Wet paint / smudge","الخلط الرطب وسحب الألوان"),|ui|{
                        use custom_brush::WetColorModel as M;
                        ui.horizontal_wrapped(|ui|{
                            ui.label(tr(lang,"Color mixing","نموذج خلط الألوان"));
                            ui.selectable_value(&mut self.edited.wet_color_model,M::Rgb,tr(lang,"Legacy RGB","RGB القديم"));
                            ui.selectable_value(&mut self.edited.wet_color_model,M::RybArtistic,tr(lang,"Artistic pigment (RYB)","أصباغ فنية (RYB)"));
                        });
                        if self.edited.wet_color_model==M::RybArtistic{
                            ui.small(tr(lang,"Approximate artist's color wheel, not physical spectral pigments. Applies only to wet strokes.","تقريب فني لدائرة الألوان وليس محاكاة طيفية فيزيائية. يعمل مع الفرش الرطبة فقط."));
                        }
                        let mut media=self.edited.media.is_some();
                        if ui.checkbox(&mut media,tr(lang,"Artistic media controls","إعدادات الوسائط الفنية")).changed(){
                            self.edited.media=media.then(custom_brush::MediaSettings::default);
                        }
                        if let Some(m)=self.edited.media.as_mut(){
                            use custom_brush::{MediaKind as K,MediaSettings};
                            let mut kind=m.kind;
                            ui.horizontal_wrapped(|ui|{
                                ui.selectable_value(&mut kind,K::Oil,tr(lang,"Oil","زيتي"));
                                ui.selectable_value(&mut kind,K::Watercolor,tr(lang,"Watercolor","مائي"));
                                ui.selectable_value(&mut kind,K::Ink,tr(lang,"Ink","حبر"));
                            });
                            if kind!=m.kind{*m=MediaSettings::preset(kind);}
                            if ui.button(tr(lang,"Reset media preset","إعادة ضبط الوسيط")).clicked(){*m=MediaSettings::preset(m.kind);}
                            slider(ui,&mut m.viscosity,0.0..=1.0,tr(lang,"Viscosity","اللزوجة"));
                            slider(ui,&mut m.fluidity,0.0..=1.0,tr(lang,"Fluidity","السيولة"));
                            slider(ui,&mut m.paint_load,0.0..=1.0,tr(lang,"Paint load","تحميل اللون"));
                            slider(ui,&mut m.dilution,0.0..=1.0,tr(lang,"Dilution","التخفيف"));
                            slider(ui,&mut m.accumulation,0.0..=1.0,tr(lang,"Accumulation","التراكم"));
                            if m.kind==K::Oil{
                                let mut relief=m.impasto.is_some();
                                if ui.checkbox(&mut relief,tr(lang,"Oil impasto relief","تضاريس الطلاء الزيتي")).changed(){
                                    m.impasto=relief.then(custom_brush::ImpastoSettings::default);
                                }
                                if let Some(s)=m.impasto.as_mut(){
                                    slider(ui,&mut s.thickness,0.0..=1.0,tr(lang,"Paint thickness","سماكة الطلاء"));
                                    slider(ui,&mut s.bristle_ridges,0.0..=1.0,tr(lang,"Bristle ridges","خطوط شعيرات الفرشاة"));
                                    slider(ui,&mut s.lighting,0.0..=1.0,tr(lang,"Relief lighting","إضاءة التضاريس"));
                                    slider(ui,&mut s.gloss,0.0..=1.0,tr(lang,"Gloss","اللمعان"));
                                    slider(ui,&mut s.light_angle,0.0..=360.0,tr(lang,"Light angle (degrees)","زاوية الإضاءة بالدرجات"));
                                    ui.small(tr(lang,"Artistic per-dab relief baked into the paint. Changing light affects new strokes, not saved paint.",
                                        "تضاريس فنية لكل ختم تُدمج في اللون. تغيير الإضاءة يؤثر على الضربات الجديدة وليس الطلاء المحفوظ."));
                                }
                            }
                            if m.kind==K::Watercolor{
                                let mut transport=m.watercolor.is_some();
                                if ui.checkbox(&mut transport,tr(lang,"Watercolor diffusion and edge pooling","انتشار اللون المائي وتراكم الحواف")).changed(){
                                    m.watercolor=transport.then(custom_brush::WatercolorSettings::default);
                                }
                                if let Some(w)=m.watercolor.as_mut(){
                                    slider(ui,&mut w.diffusion,0.0..=1.0,tr(lang,"Pigment diffusion","انتشار الصبغة"));
                                    slider(ui,&mut w.edge_darkening,0.0..=1.0,tr(lang,"Edge darkening","تغميق الحواف"));
                                    ui.small(tr(lang,"Local per-dab diffusion; wet neighbors increase spread. Large dabs may exceed the safe preview or commit budget.",
                                        "انتشار موضعي لكل ختم يزداد مع رطوبة الجيران. الأختام الكبيرة قد تتجاوز ميزانية المعاينة أو الحفظ الآمنة."));
                                }
                            }
                            if matches!(m.kind,K::Watercolor|K::Ink){
                                let mut paper=m.paper.is_some();
                                if ui.checkbox(&mut paper,tr(lang,"Paper response and pigment buildup","استجابة الورق وتراكم الصبغة")).changed(){
                                    m.paper=paper.then(||{
                                        let mut settings=custom_brush::PaperSettings::default();
                                        if m.kind==K::Watercolor{settings.ink_bleed=0.;}
                                        settings
                                    });
                                }
                                if let Some(p)=m.paper.as_mut(){
                                    slider(ui,&mut p.absorption,0.0..=1.0,tr(lang,"Paper absorption","امتصاص الورق"));
                                    slider(ui,&mut p.grain,0.0..=1.0,tr(lang,"Paper tooth","ملمس الورق"));
                                    slider(ui,&mut p.pigment_buildup,0.0..=1.0,tr(lang,"Pigment buildup","تراكم الصبغة"));
                                    if m.kind==K::Ink{
                                        slider(ui,&mut p.ink_bleed,0.0..=1.0,tr(lang,"Ink bleeding","انتشار الحبر"));
                                    }
                                    ui.small(tr(lang,"Fixed paper texture in document coordinates. Absorption reduces retained surface water when local moisture is enabled; buildup responds to existing paint coverage.",
                                        "ملمس ورق ثابت بإحداثيات المستند. الامتصاص يقلل الماء المحتفظ به عند تفعيل الرطوبة الموضعية، والتراكم يستجيب لتغطية الطلاء الموجود."));
                                }
                            }
                            let mut wetness=m.wetness.is_some();
                            if ui.checkbox(&mut wetness,tr(lang,"Local moisture and drying","الرطوبة والجفاف الموضعي")).changed(){
                                m.wetness=wetness.then(custom_brush::WetnessSettings::default);
                            }
                            if let Some(w)=m.wetness.as_mut(){
                                slider(ui,&mut w.moisture,0.0..=1.0,tr(lang,"Moisture","الرطوبة"));
                                slider(ui,&mut w.drying,0.0..=1.0,tr(lang,"Drying per dab","الجفاف لكل ختم"));
                                slider(ui,&mut w.rewet,0.0..=1.0,tr(lang,"Rewet dry paint","إعادة ترطيب اللون الجاف"));
                                ui.checkbox(&mut w.persistent,tr(lang,"Keep moisture between strokes (session)","الاحتفاظ بالرطوبة بين الضربات (الجلسة)"));
                                ui.small(tr(lang,"Optional carryover on one authored layer/frame with no selection or symmetry. Undo/redo restores retained moisture snapshots within an 8 MiB history budget. Other edits and frame/layer changes reset moisture. Optional Project menu saving can retain one eligible wet raster keyframe across reopening. Drying follows dab order, not real time.",
                                    "احتفاظ اختياري بالرطوبة في فريم أصلي واحد دون تحديد أو تناظر. التراجع والإعادة يسترجعان الرطوبة المحفوظة ضمن ميزانية 8 ميبي بايت للتاريخ. التعديلات الأخرى وتغيير الفريم أو الطبقة تعيد الرطوبة للصفر. الحفظ الاختياري من قائمة المشروع يحفظ رطوبة فريم راستر واحد مؤهل عند إعادة الفتح. الجفاف حسب ترتيب الأختام وليس الوقت الحقيقي."));
                            }
                            ui.small(tr(lang,"Artistic per-dab approximation with optional oil relief, watercolor/ink transport and paper response; no continuous fluid simulation or persistent height geometry. Legacy smudge settings are preserved but inactive.","تقريب فني لكل ختم مع تضاريس زيتية وانتشار مائي وحبر واستجابة ورق اختيارية، دون محاكاة مستمرة للسوائل أو حقل ارتفاع دائم. إعدادات السحب القديمة محفوظة لكنها غير نشطة."));
                        }else{
                        let mut explicit=self.edited.smudge.is_some();
                        if ui.checkbox(&mut explicit,tr(lang,"Independent smudge controls","إعدادات مستقلة لسحب الألوان")).changed(){
                            self.edited.smudge=explicit.then(custom_brush::SmudgeSettings::default);
                        }
                        if let Some(s)=self.edited.smudge.as_mut(){
                            slider(ui,&mut s.pickup,0.0..=1.0,tr(lang,"Color pickup","التقاط اللون"));
                            slider(ui,&mut s.retention,0.0..=1.0,tr(lang,"Retention per dab","الاحتفاظ باللون لكل ختم"));
                            slider(ui,&mut s.mix,0.0..=1.0,tr(lang,"Smudge mix","نسبة اللون المسحوب"));
                            ui.checkbox(&mut s.footprint,tr(lang,"Sample the rotated brush footprint","التقاط اللون من مساحة رأس الفرشة"));
                            ui.checkbox(&mut s.pressure_pickup,tr(lang,"Pressure controls pickup","ضغط القلم يتحكم في التقاط اللون"));
                            ui.checkbox(&mut s.displacement,tr(lang,"Pixel displacement (bake raster frame)","إزاحة البكسلات (دمج فريم الراستر)"));
                            if s.displacement{
                                ui.small(tr(lang,"Moves premultiplied color and alpha using a round tip. Pickup and mix control strength; optional pressure. Other wet controls are inactive. Live preview on bounded single strokes up to 2 Mi-pixels; larger or mirrored strokes apply on release (sparse canvases up to 8192 per side, 4 Mi-pixels of allocated tile payload). Raster-only keyframes. Undo restores original patches.",
                                    "ينقل اللون والشفافية برأس دائري. الالتقاط والمزج يحددان القوة والضغط اختياري. باقي إعدادات الرطوبة غير نشطة. معاينة لحظية محدودة للضربة المفردة حتى 2 ميبي بكسل؛ الضربات الأكبر أو المتناظرة تظهر عند رفع القلم (لوحات متفرقة حتى 8192 لكل ضلع، و4 ميبي بكسل للبلاطات المخصصة). فريم راستر فقط. التراجع يعيد الضربات الأصلية."));
                            }else{
                                ui.small(tr(lang,"100% mix carries sampled color only; no foreground paint on a blank layer.","عند 100% يتم نقل اللون الملتقط فقط دون إضافة لون الفرشة إلى طبقة فارغة."));
                            }
                        }else{
                            slider(ui,&mut self.edited.wet_mix,0.0..=1.0,tr(lang,"Legacy wet pickup","التقاط اللون بالنظام القديم"));
                        }
                        }
                    });
                    ui.small(tr(lang,"Wet tests sample colored swatches, not the white display paper. Canvas wet preview is bounded; large strokes are resolved on release.","التجربة الرطبة تلتقط اللون من المساحات الملونة وليس ورق العرض الأبيض. معاينة اللوحة محدودة والضربات الكبيرة تُعالج عند رفع القلم."));
                    ui.horizontal_wrapped(|ui|{
                        if ui.selectable_value(&mut self.freehand,false,tr(lang,"Pressure ramp","تدرج الضغط")).changed(){self.preview_dirty=true;}
                        if ui.selectable_value(&mut self.freehand,true,tr(lang,"Freehand test","رسم تجريبي")).changed(){self.preview_dirty=true;}
                        if ui.color_edit_button_srgba(&mut self.test_color).changed(){self.preview_dirty=true;}
                    });
                    if self.freehand{
                        slider(ui,&mut self.test_pressure,0.05..=1.0,tr(lang,"Test pressure","ضغط التجربة"));
                        ui.horizontal(|ui|{
                            if ui.button(tr(lang,"Clear","مسح")).clicked(){self.paths.clear();self.preview_dirty=true;}
                            if ui.add_enabled(!self.paths.is_empty(),egui::Button::new(tr(lang,"Undo stroke","تراجع عن ضربة"))).clicked(){self.paths.pop();self.preview_dirty=true;}
                            ui.small(format!("{}/{}",self.paths.len(),MAX_TEST_STROKES));
                        });
                    }
                    let width=ui.available_width().min(360.0).max(1.0);
                    let sense=if self.freehand{egui::Sense::click_and_drag()}else{egui::Sense::hover()};
                    let (rect,response)=ui.allocate_exact_size(egui::vec2(width,width*168.0/360.0),sense);
                    if self.freehand{
                        if response.drag_started()||response.clicked(){
                            if self.paths.len()>=MAX_TEST_STROKES{self.paths.remove(0);}
                            self.paths.push(Vec::new());self.preview_dirty=true;
                        }
                        if response.drag_started()||response.dragged()||response.drag_stopped()||response.clicked(){
                            if let (Some(pos),Some(path))=(response.interact_pointer_pos(),self.paths.last_mut()){
                                let p=StrokePoint{pen:None,x:((pos.x-rect.left())/rect.width()*360.0).clamp(0.0,359.0),
                                    y:((pos.y-rect.top())/rect.height()*168.0).clamp(0.0,167.0),pressure:self.test_pressure};
                                if path.len()<MAX_TEST_POINTS && path.last().map_or(true,|last|{
                                    (last.x-p.x).hypot(last.y-p.y)>=1.5||(last.pressure-p.pressure).abs()>0.02
                                }){path.push(p);self.preview_dirty=true;}
                            }
                        }
                    }
                    let now=ctx.input(|i|i.time);
                    if self.last_preview.as_ref()!=Some(&self.edited){self.preview_dirty=true;}
                    if self.preview_dirty && (!response.dragged()||now-self.last_render>=0.05){
                        self.last_preview=Some(self.edited.clone());self.last_render=now;self.preview_dirty=false;
                        let rgb=[self.test_color.r(),self.test_color.g(),self.test_color.b()];
                        let result=if self.freehand{custom_brush::studio_freehand(&self.edited,&self.resources,&self.paths,rgb)}
                            else{custom_brush::studio_sample_color(&self.edited,&self.resources,rgb)};
                        match result{
                            Ok(image)=>{
                                if let Some(tex)=&mut self.texture{tex.set(image,egui::TextureOptions::LINEAR);}
                                else{self.texture=Some(ctx.load_texture("Brush Studio sample",image,egui::TextureOptions::LINEAR));}
                                self.error.clear();
                            }
                            Err(e)=>{self.texture=None;self.error=e;}
                        }
                    }else if self.preview_dirty{ctx.request_repaint_after(std::time::Duration::from_millis(50));}
                    ui.painter().rect_filled(rect,0.0,egui::Color32::from_gray(250));
                    if let Some(tex)=&self.texture{
                        ui.painter().image(tex.id(),rect,egui::Rect::from_min_max(egui::Pos2::ZERO,egui::pos2(1.0,1.0)),egui::Color32::WHITE);
                    }
                    if !self.error.is_empty(){ui.colored_label(egui::Color32::LIGHT_RED,&self.error);}
                    ui.separator();
                    ui.horizontal_wrapped(|ui|{
                        if ui.button(tr(lang,"Reset","إعادة ضبط")).clicked(){
                            let name=self.edited.name.clone();self.edited=self.original.clone();self.edited.name=name;
                            self.resources.retain_used(&self.edited);self.selected_tip=0;self.resource_error.clear();self.preview_dirty=true;
                        }
                        if ui.add_enabled(!self.edited.name.trim().is_empty()&&self.error.is_empty(),
                            egui::Button::new(tr(lang,"Save as new brush","احفظ فرشة جديدة"))).clicked(){save=true;}
                        if ui.button(tr(lang,"Cancel","إلغاء")).clicked(){cancel=true;}
                    });
                });
            });
        (save,!open||cancel)
    }
}
fn slider(ui:&mut egui::Ui,v:&mut f32,range:std::ops::RangeInclusive<f32>,label:String){
    ui.add(egui::Slider::new(v,range).text(label));
}
fn curve(ui:&mut egui::Ui,points:&mut Vec<[f32;2]>,label:String,lang:AppLang){
    ui.collapsing(label,|ui|{
        let linear=[[0.0,0.0],[1.0,1.0]];
        let view=if points.len()>=2{points.as_slice()}else{&linear[..]};
        let (rect,_)=ui.allocate_exact_size(egui::vec2(ui.available_width().min(260.0).max(1.0),90.0),egui::Sense::hover());
        ui.painter().rect_filled(rect,3.0,egui::Color32::from_gray(38));
        let pos=|p:[f32;2]|egui::pos2(rect.left()+p[0]*rect.width(),rect.bottom()-p[1]*rect.height());
        for i in 1..4{
            let t=i as f32/4.0;
            ui.painter().line_segment([pos([t,0.0]),pos([t,1.0])],egui::Stroke::new(0.5,egui::Color32::DARK_GRAY));
            ui.painter().line_segment([pos([0.0,t]),pos([1.0,t])],egui::Stroke::new(0.5,egui::Color32::DARK_GRAY));
        }
        for pair in view.windows(2){ui.painter().line_segment([pos(pair[0]),pos(pair[1])],egui::Stroke::new(2.0,egui::Color32::LIGHT_BLUE));}
        for p in view{ui.painter().circle_filled(pos(*p),3.0,egui::Color32::WHITE);}
        ui.horizontal(|ui|{
            if ui.small_button(tr(lang,"Add point","إضافة نقطة")).clicked(){
                if points.len()<2{*points=linear.to_vec();}
                if points.len()<16{
                    if let Some(i)=widest_interval(points){
                        let a=points[i];let b=points[i+1];
                        points.insert(i+1,[(a[0]+b[0])*0.5,(a[1]+b[1])*0.5]);
                    }
                }
            }
            if ui.small_button(tr(lang,"Linear","خطي")).clicked(){points.clear();}
        });
        let mut remove=None;
        // Curves imported from another app are preserved until explicitly
        // edited. Large imported curves remain valid without truncation.
        for i in 0..points.len().min(64){
            let lo=if i==0{0.0}else{(points[i-1][0]+0.0001).min(points[i][0])};
            let hi=if i+1==points.len(){1.0}else{(points[i+1][0]-0.0001).max(points[i][0])};
            ui.push_id(i,|ui|{
                ui.horizontal(|ui|{
                    ui.add(egui::DragValue::new(&mut points[i][0]).speed(0.005).range(lo..=hi).prefix("X "));
                    ui.add(egui::DragValue::new(&mut points[i][1]).speed(0.005).range(0.0..=1.0).prefix("Y "));
                    if ui.add_enabled(points.len()>2,egui::Button::new("×")).clicked(){remove=Some(i);}
                });
            });
        }
        if let Some(i)=remove{points.remove(i);}
    });
}
fn widest_interval(points:&[[f32;2]])->Option<usize>{
    points.windows(2).enumerate().filter(|(_,p)|p[1][0]-p[0][0]>0.0002)
        .max_by(|(_,a),(_,b)|(a[1][0]-a[0][0]).total_cmp(&(b[1][0]-b[0][0]))).map(|(i,_)|i)
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn added_point_splits_widest_valid_interval(){
        assert_eq!(widest_interval(&[[0.0,0.0],[0.25,0.8],[1.0,1.0]]),Some(1));
        assert_eq!(widest_interval(&[[0.0,0.0],[0.0001,1.0]]),None);
    }
}
