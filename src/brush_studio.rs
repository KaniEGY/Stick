//! Non-destructive editor for normalized imported stamp brushes.
use crate::{AppLang,tr,custom_brush::{self,CustomBrushMeta,CustomBrushRenderMode}};
use eframe::egui;

pub struct BrushStudio{
    original:CustomBrushMeta,
    pub edited:CustomBrushMeta,
    texture:Option<egui::TextureHandle>,
    last_preview:Option<CustomBrushMeta>,
    error:String,
}
impl BrushStudio{
    pub fn new(meta:&CustomBrushMeta)->Self{
        let mut edited=meta.clone();edited.name=format!("{} Copy",meta.name);
        Self{original:meta.clone(),edited,texture:None,last_preview:None,error:String::new()}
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
                        });
                    }
                    if let Some(d)=&mut self.edited.dual{
                        ui.collapsing(tr(lang,"Dual tip","الرأس المزدوج"),|ui|{
                            slider(ui,&mut d.scale,0.05..=4.0,tr(lang,"Scale","الحجم"));
                            slider(ui,&mut d.angle_deg,0.0..=360.0,tr(lang,"Angle","الدوران"));
                            slider(ui,&mut d.strength,0.0..=1.0,tr(lang,"Strength","القوة"));
                        });
                    }
                    ui.collapsing(tr(lang,"Color dynamics","تغير الألوان"),|ui|{
                        for (i,(en,ar)) in [("Hue","درجة اللون"),("Saturation","التشبع"),("Brightness","السطوع")].into_iter().enumerate(){
                            slider(ui,&mut self.edited.color_dynamics.stroke[i],0.0..=1.0,format!("{}: {}",tr(lang,"Stroke","ضربة"),tr(lang,en,ar)));
                            slider(ui,&mut self.edited.color_dynamics.dab[i],0.0..=1.0,format!("{}: {}",tr(lang,"Dab","ختم"),tr(lang,en,ar)));
                        }
                    });
                    slider(ui,&mut self.edited.wet_mix,0.0..=1.0,tr(lang,"Wet pickup (on release)","التقاط اللون بعد انتهاء الضربة"));
                    ui.small(tr(lang,"The sample is a dry pressure ramp, not a live wet-mix preview.","المعاينة تجربة ضغط جافة، مش خلط ألوان حي."));
                    if self.last_preview.as_ref()!=Some(&self.edited){
                        self.last_preview=Some(self.edited.clone());
                        match custom_brush::studio_sample(&self.edited){
                            Ok(image)=>{
                                if let Some(tex)=&mut self.texture{tex.set(image,egui::TextureOptions::LINEAR);}
                                else{self.texture=Some(ctx.load_texture("Brush Studio sample",image,egui::TextureOptions::LINEAR));}
                                self.error.clear();
                            }
                            Err(e)=>{self.texture=None;self.error=e;}
                        }
                    }
                    if let Some(tex)=&self.texture{
                        let width=ui.available_width().min(360.0).max(1.0);
                        ui.add(egui::Image::new((tex.id(),egui::vec2(width,width*168.0/360.0))));
                    }
                    if !self.error.is_empty(){ui.colored_label(egui::Color32::LIGHT_RED,&self.error);}
                    ui.separator();
                    ui.horizontal_wrapped(|ui|{
                        if ui.button(tr(lang,"Reset","إعادة ضبط")).clicked(){
                            let name=self.edited.name.clone();self.edited=self.original.clone();self.edited.name=name;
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
    // Existing arbitrary curves remain intact until a user deliberately
    // replaces them with the editable three-point response.
    let mut midpoint=0.5;
    if points.len()>=2{
        if let Some(p)=points.iter().min_by(|a,b|(a[0]-0.5).abs().total_cmp(&(b[0]-0.5).abs())){midpoint=p[1].clamp(0.0,1.0);}
    }
    ui.horizontal(|ui|{
        if ui.add(egui::Slider::new(&mut midpoint,0.0..=1.0).text(label)).changed(){
            *points=vec![[0.,0.],[0.5,midpoint],[1.,1.]];
        }
        if ui.small_button(tr(lang,"Linear","خطي")).clicked(){points.clear();}
    });
}
