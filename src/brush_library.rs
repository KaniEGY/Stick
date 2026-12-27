//! Studio swatches use the same renderer, custom texture and pressure data as canvas strokes.
use crate::project::{BrushTipShape, KritaBrushPreset as Preset, Stroke, StrokePoint};
use egui::{Color32,Ui};

#[derive(Default)]
pub struct Library {
    pub pencil:Option<crate::hybrid::Pencil>,
    pub category: usize,
    pub query: String,
    pub engine: crate::brush_dynamics::Dynamics,
}

fn group(preset:Preset)->usize {
    use Preset::*;
    match preset {
        GPenInk | Fineliner | SmoothInk | TaperedPen | Calligraphy => 1,
        SketchPencil | GraphitePencil | SoftSketchPencil | SketchBrush => 2,
        ChiselMarker | Watercolor | SoftAirbrush | DryBrush | Velvet | Mist | SoftShade | Bristle => 3,
        Chalk | Charcoal | SoftPastel | Linen => 4,
    }
}

impl Library {
    pub fn matches(&self, preset:Option<Preset>, en:&str, ar:&str)->bool {
        let q=self.query.trim().to_lowercase();
        (self.category==0 || self.category==preset.map_or(5,group))
            && (q.is_empty() || en.to_lowercase().contains(&q) || ar.contains(&q))
    }

    pub fn sample(&self,ui:&mut Ui,mut stroke:Stroke){
        let (rect,_)=ui.allocate_exact_size(egui::vec2(ui.available_width(),58.),egui::Sense::hover());
        let painter=ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let [r,g,b,_]=stroke.color;
        let light=(r as usize+2*g as usize+b as usize)<490;
        painter.rect_filled(rect,9.,if light{Color32::from_rgb(255,244,222)}else{Color32::from_rgb(42,34,33)});
        let span=rect.width()-58.;
        stroke.points=(0..=48).map(|n|{
            let t=n as f32/48.;
            StrokePoint{x:t*span,y:(t*std::f32::consts::TAU).sin()*8.,pressure:0.2+0.8*(t*std::f32::consts::PI).sin()}
        }).collect();
        self.engine.finish(&mut stroke.points,stroke.base_width);
        if ui.is_rect_visible(rect) {
            if let Some(animated)=crate::wiggle::live(&stroke,ui.input(|i|i.time)){
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(40));
                stroke=animated;
            }
        }
        let zoom=(27./stroke.base_width).min(1.);
        let origin=rect.left_center()+egui::vec2(29.,0.);
        crate::brushes::draw_stroke_pro(&painter,&stroke,None,1.,zoom,0.,0.,&|p|origin+p.to_vec2());
    }

    pub fn swatch(&self, ui:&mut Ui, label:&str, preset:Preset, custom:Option<&str>,
                  selected:bool, unavailable:bool)->egui::Response {
        let (rect,response)=ui.allocate_exact_size(egui::vec2(ui.available_width(),55.0),egui::Sense::click());
        if !ui.is_rect_visible(rect) {return response;}
        let painter=ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let bg=if unavailable {Color32::from_rgb(85,45,53)}
            else if selected {Color32::from_rgb(142,81,39)}
            else if response.hovered(){Color32::from_rgb(55,61,72)}
            else {Color32::from_rgb(37,40,47)};
        painter.rect_filled(rect,7.0,bg);
        let ink=Color32::from_rgb(238,242,251);
        painter.text(rect.left_top()+egui::vec2(10.0,5.0),egui::Align2::LEFT_TOP,
            label,egui::FontId::proportional(12.5),ink);
        if let Some(id)=custom.filter(|v|!unavailable && !v.starts_with("sketch:")) {
            let icon=egui::Rect::from_min_size(rect.right_top()+egui::vec2(-25.,4.),egui::vec2(18.,18.));
            crate::custom_brush::draw_icon(&painter,icon,id);
        }
        if unavailable {
            painter.text(rect.right_bottom()-egui::vec2(10.0,6.0),egui::Align2::RIGHT_BOTTOM,
                "!",egui::FontId::proportional(15.0),Color32::LIGHT_RED);
            return response;
        }
        let origin=rect.left_top()+egui::vec2(12.0,36.0);
        let span=(rect.width()-24.0).max(1.0);
        let width=crate::hybrid::pencil(custom).map_or_else(||match preset {
            Preset::Fineliner=>2.0,
            Preset::Watercolor | Preset::SoftAirbrush | Preset::ChiselMarker | Preset::Velvet | Preset::SoftShade | Preset::Mist=>12.0,
            Preset::Bristle | Preset::Linen=>19.0,
            Preset::GraphitePencil | Preset::SketchPencil=>4.0,
            _=>7.0,
        },|v|v.size.min(16.));
        let mut points=Vec::with_capacity(49);
        for i in 0..=48 {
            let t=i as f32/48.0;
            let phase=t*std::f32::consts::PI;
            let mut point=StrokePoint{x:span*t,y:5.0*(2.0*phase).sin()+3.0*(1.0-2.0*t),
                pressure:0.18+0.82*phase.sin().max(0.0)};
            if let Some(prev)=points.last() {self.engine.filter(prev,&mut point,width);}
            points.push(point);
        }
        self.engine.finish(&mut points,width);
        let stroke=Stroke{ ink_id: 0,points,color:ink.to_array(),base_width:width,is_vector:false,
            brush_preset:preset,fill_color:None,opacity:preset.default_opacity(),
            brush_texture_id:custom.map(|id|if id.starts_with("sketch:"){id.to_owned()}else{format!("custom:{id}")}),tip_shape:BrushTipShape::Round};
        crate::brushes::draw_stroke_cached(&painter,&stroke,None,1.0,1.0,0.0,0.0,
            &|p|origin+p.to_vec2());
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_brush_has_one_group_and_a_bilingual_search_name() {
        let mut lib=Library::default();
        for (preset,en,ar) in Preset::MENU {
            let p=Some(preset);
            assert_eq!((1..=5).filter(|i|{lib.category=*i;lib.matches(p,en,ar)}).count(),1);
            lib.category=0;
            for key in [en.to_uppercase(),ar.into()] {
                lib.query=key;
                assert!(lib.matches(p,en,ar));
            }
            lib.query.clear();
        }
    }

    #[test]
    fn all_swatches_render_on_a_narrow_panel() {
        let lib=Library::default();
        let ctx=egui::Context::default();
        let output=ctx.run(egui::RawInput {
            screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(180.0,1200.0))),
            ..Default::default()
        },|ctx|{
            egui::CentralPanel::default().show(ctx,|ui|{
                for (preset,en,_) in Preset::MENU {
                    let r=lib.swatch(ui,en,preset,None,false,false);
                    assert!(ui.is_rect_visible(r.rect));
                }
            });
        });
        assert!(output.shapes.len()>2*Preset::MENU.len());
    }
}
