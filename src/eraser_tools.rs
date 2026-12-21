//! Accurate eraser geometry for both complete-stroke and partial erasers.
//! The previous implementation tested only stored vertices, allowing a long
//! segment to pass straight through the eraser with no effect.
use crate::project::{Stroke, StrokePoint};
use crate::fill_tools::contour_contains;

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum EraserMode {
    Partial,
    WholeStroke,
}
impl Default for EraserMode {
    fn default()->Self{Self::Partial}
}


fn distance_sq_segment(a:&StrokePoint,b:&StrokePoint,c:(f32,f32)) -> f32 {
    let dx=b.x-a.x;
    let dy=b.y-a.y;
    let length_sq=dx*dx+dy*dy;
    let t=if length_sq>1e-8 {
        ((c.0-a.x)*dx+(c.1-a.y)*dy)/length_sq
    }else{0.0}.clamp(0.0,1.0);
    ((a.x+dx*t)-c.0).powi(2)+((a.y+dy*t)-c.1).powi(2)
}
fn lerp(a:&StrokePoint,b:&StrokePoint,t:f32)->StrokePoint {
    StrokePoint{x:a.x+(b.x-a.x)*t,y:a.y+(b.y-a.y)*t,
        pressure:a.pressure+(b.pressure-a.pressure)*t}
}
fn outside(p:&StrokePoint,c:(f32,f32),radius_sq:f32)->bool {
    (p.x-c.0).powi(2)+(p.y-c.1).powi(2)>radius_sq
}
fn stroke_touched(s:&Stroke,c:(f32,f32),radius:f32)->bool {
    if crate::raster_patch::is_patch(s) {return crate::raster_patch::touches_circle(s,c,radius);}
    if s.points.is_empty() { return false; }
    if s.fill_color.is_some() && contour_contains(s,c.0,c.1) {return true;}
    let hit=radius.max(0.0)+(s.base_width.abs()*0.5);
    let hit_sq=hit*hit;
    if s.points.len()==1 {
        return !outside(&s.points[0],c,hit_sq);
    }
    let (left,right,top,bottom)=(c.0-hit,c.0+hit,c.1-hit,c.1+hit);
    s.points.windows(2).any(|w| {
        let (a,b)=(&w[0],&w[1]);
        if (a.x<left && b.x<left) || (a.x>right && b.x>right)
            || (a.y<top && b.y<top) || (a.y>bottom && b.y>bottom) {return false;}
        distance_sq_segment(a,b,c)<=hit_sq
    })
}

/// Full eraser: remove an entire object when any part of its stroke passes
/// through the circular hit area.
pub fn erase_whole(strokes:&mut Vec<Stroke>,center:(f32,f32),radius:f32)->bool {
    if !center.0.is_finite() || !center.1.is_finite() || !radius.is_finite() || radius<=0.0{return false;}
    let old=strokes.len();
    strokes.retain(|s|!stroke_touched(s,center,radius));
    strokes.len()!=old
}

fn split_stroke(mut s:Stroke,c:(f32,f32),radius:f32)->Vec<Stroke> {
    // Callers already tested the visible footprint, including the width of a dab.
    if s.points.len()<2 { return Vec::new(); }
    // The fill-only element is a region, not a drawable path. Removing its
    // polygon corners would leave invalid fill geometry; erase it as a region.
    if s.fill_color.is_some() {
        if stroke_touched(&s,c,radius) {return Vec::new();}
        return vec![s];
    }
    let effective=(radius+s.base_width.abs()*0.5).max(0.01);
    let points = std::mem::take(&mut s.points);
    let radius_sq=effective*effective;
    let mut output=Vec::new();
    let mut part:Vec<StrokePoint>=Vec::new();
    let finish=|part:&mut Vec<StrokePoint>,output:&mut Vec<Stroke>|{
        if !part.is_empty() {
            let mut piece=s.clone();
            piece.ink_id=0; // Fragments cannot share the original online identity.
            piece.points=std::mem::take(part);
            piece.fill_color=None;
            output.push(piece);
        }
    };
    for pair in points.windows(2) {
        let (a,b)=(&pair[0],&pair[1]);
        // At most two roots in increasing order. The cross product avoids
        // subtracting near-equal large values on long, almost tangent strokes.
        let mut cuts=[0.0_f32,1.0,1.0,1.0];
        let mut next=1;
        let dx=f64::from(b.x)-f64::from(a.x);
        let dy=f64::from(b.y)-f64::from(a.y);
        let len_sq=dx*dx+dy*dy;
        if len_sq>1e-10 {
            let fx=f64::from(a.x)-f64::from(c.0);
            let fy=f64::from(a.y)-f64::from(c.1);
            let cross=fx*dy-fy*dx;
            let disc=f64::from(radius_sq)*len_sq-cross*cross;
            if disc>=0.0 && disc.is_finite() {
                let dot=fx*dx+fy*dy;
                let root=disc.sqrt();
                for t in [(-dot-root)/len_sq,(-dot+root)/len_sq] {
                    let t=t as f32;
                    if t>cuts[next-1] && t<1.0 {cuts[next]=t;next+=1;}
                }
            }
        }
        for window in cuts[..=next].windows(2) {
            let (t0,t1)=(window[0],window[1]);
            let mid=lerp(a,b,(t0+t1)*0.5);
            if outside(&mid,c,radius_sq) {
                let start=lerp(a,b,t0);
                let end=lerp(a,b,t1);
                if part.last().is_some_and(|p|
                    (p.x-start.x).hypot(p.y-start.y)>0.001) {
                    finish(&mut part,&mut output);
                }
                if part.is_empty(){part.push(start);}
                if part.last().is_none_or(|p|
                    (p.x-end.x).hypot(p.y-end.y)>0.001) {
                    part.push(end);
                }
            } else {
                finish(&mut part,&mut output);
            }
        }
    }
    finish(&mut part,&mut output);
    output
}

/// Partial eraser: clip segments against the eraser disc, even when no sampled
/// vertex is near the cursor. Retain legitimate one-point dabs.
pub fn erase_partial(strokes:&mut Vec<Stroke>,center:(f32,f32),radius:f32)->bool {
    if !center.0.is_finite()||!center.1.is_finite()||!radius.is_finite()||radius<=0.0{return false;}
    // Most moves miss every stroke. Leave that vector and its capacity alone.
    let Some(first)=strokes.iter().position(|s|crate::raster_patch::is_patch(s) || stroke_touched(s,center,radius)) else{return false};
    let mut changed=false;
    let mut output=Vec::with_capacity(strokes.len()-first);
    for s in strokes.drain(first..) {
        if crate::raster_patch::is_patch(&s) {
            let (piece,edited)=crate::raster_patch::erase_circle(s,center,radius);
            changed|=edited;
            if let Some(piece)=piece {output.push(piece);}
        } else if stroke_touched(&s,center,radius) {
            changed=true;
            output.extend(split_stroke(s,center,radius));
        } else {
            output.push(s);
        }
    }
    strokes.append(&mut output);
    changed
}

pub fn erase_with_mode(
    strokes:&mut Vec<Stroke>,center:(f32,f32),radius:f32,mode:EraserMode
)->bool{
    match mode {
        EraserMode::Partial=>erase_partial(strokes,center,radius),
        EraserMode::WholeStroke=>erase_whole(strokes,center,radius),
    }
}

// A drag may start outside the drawing. Record history on the first actual
// hit, once per gesture, so empty taps create no cels and preserve Redo.
impl crate::StickApp {
    pub(crate) fn erase_drag(&mut self, from:egui::Pos2, to:egui::Pos2, first:bool) {
        if first {self.erasing_cel=None;}
        if self.is_active_layer_locked() || !from.is_finite() || !to.is_finite() {return;}
        let target=(self.active_layer_idx,self.current_frame);
        let vector=self.active_tool_ui==crate::ActiveToolUI::VectorEraser;
        let r=if vector {self.vector_eraser_size} else {self.eraser_full_size}.max(2.);
        let steps=(from.distance(to)/(r*0.5).max(1.)).ceil().clamp(1.,256.) as usize;
        let start=if from==to || self.erasing_cel==Some(target){1}else{0};
        for step in start..=steps {
            let p=from.lerp(to,step as f32/steps as f32);
            let center=(p.x,p.y);
            if self.erasing_cel!=Some(target) {
                let Some(frame)=self.project.layers.get(target.0)
                    .and_then(|l|Self::get_effective_frame_data(l,target.1)) else{return;};
                let hit=frame.strokes.iter().any(|s|if vector{
                    s.is_vector && crate::drawing_power::nearest_segment(s,center,r).is_some()
                }else{stroke_touched(s,center,r)});
                if !hit {continue;}
                self.save_undo_state();
                self.ensure_editable_keyframe();
                self.erasing_cel=Some(target);
            }
            let Some(frame)=self.project.layers.get_mut(target.0)
                .and_then(|l|l.keyframes.get_mut(&target.1)) else{return;};
            let changed=if vector {
                crate::drawing_power::vector_erase_at(&mut frame.strokes,center,r,self.vector_eraser_mode)
            }else{
                erase_with_mode(&mut frame.strokes,center,r,self.eraser_mode)
            };
            self.has_unsaved_changes|=changed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{BrushTipShape,KritaBrushPreset};
    fn line(points:&[(f32,f32)])->Stroke{
        Stroke{ ink_id: 0,points:points.iter().map(|&(x,y)|StrokePoint{x,y,pressure:1.0}).collect(),
            color:[0,0,0,255],fill_color:None,base_width:4.0,is_vector:true,
            brush_preset:KritaBrushPreset::GPenInk,opacity:1.0,
            brush_texture_id:None,tip_shape:BrushTipShape::Round}
    }
    #[test]
    fn complete_eraser_hits_long_segment_without_nearby_vertices() {
        let mut strokes=vec![line(&[(0.,50.),(100.,50.)])];
        assert!(erase_whole(&mut strokes,(50.,50.),8.));
        assert!(strokes.is_empty());
    }
    #[test]
    fn partial_eraser_splits_line_at_disc_boundaries() {
        let mut strokes=vec![line(&[(0.,50.),(100.,50.)])];
        assert!(erase_partial(&mut strokes,(50.,50.),8.));
        assert_eq!(strokes.len(),2);
        assert!((strokes[0].points.last().unwrap().x-40.).abs()<0.1);
        assert!((strokes[1].points.first().unwrap().x-60.).abs()<0.1);
    }
    #[test]
    fn partial_eraser_keeps_the_pressure_and_position_of_a_thin_cut_on_a_long_line(){
        let far=line(&[(0.,100.),(16000.,100.)]);
        let mut path=line(&[(0.,0.),(16000.,0.)]);
        path.points[0].pressure=0.;
        let mut strokes=vec![far.clone(),path,far.clone()];
        assert!(erase_partial(&mut strokes,(12000.,2.99),1.));
        assert_eq!(strokes.len(),4);
        assert_eq!((&strokes[0],&strokes[3]),(&far,&far));
        let a=strokes[1].points.last().unwrap();
        let b=&strokes[2].points[0];
        assert!((a.x-11999.755).abs()<0.003 && (b.x-12000.245).abs()<0.003);
        assert!(a.pressure<0.75 && b.pressure>0.75);
    }
    #[test]
    fn erasers_leave_distant_stroke_unchanged() {
        let mut strokes=vec![line(&[(0.,50.),(100.,50.)])];
        assert!(!erase_partial(&mut strokes,(50.,200.),8.));
        assert!(!erase_whole(&mut strokes,(50.,200.),8.));
        assert_eq!(strokes.len(),1);
    }
    #[test]
    fn single_dab_is_erased_without_creating_invalid_fragments() {
        let mut strokes=vec![line(&[(12.,12.)])];
        // Brush and eraser rims overlap while the dab's center is outside.
        assert!(erase_partial(&mut strokes,(18.,12.),5.));
        assert!(strokes.is_empty());
    }

    #[test]
    fn drag_from_empty_space_is_one_undo_for_both_erasers() {
        use crate::ActiveToolUI;
        let ctx=egui::Context::default();
        for tool in [ActiveToolUI::EraserGreen,ActiveToolUI::VectorEraser] {
            let mut app=crate::StickApp::new(&ctx);
            app.config.sound_effects_enabled=false;
            app.active_tool_ui=tool;
            app.project.total_frames=2;
            app.timeline_length=2;
            app.project.layers[0].exposure_end=2;
            app.eraser_full_size=3.;
            app.vector_eraser_size=3.;
            let mut s=line(&[(10.,50.),(110.,50.)]);
            s.ink_id=23;
            app.project.layers[0].keyframes.get_mut(&1).unwrap().strokes.push(s);
            let original=app.project.clone();
            app.current_frame=2;
            let a=egui::pos2(60.,10.);
            let b=egui::pos2(60.,80.);
            app.erase_drag(a,a,true);
            assert_eq!(app.project,original);
            assert!(app.undo_stack.is_empty());
            app.erase_drag(a,b,false);
            app.erase_drag(b,a,false);
            assert_eq!(app.undo_stack.len(),1);
            assert_ne!(app.project.layers[0].keyframes[&2].strokes,original.layers[0].keyframes[&1].strokes);
            app.undo();
            assert_eq!(app.project,original);
            app.erase_drag(a,a,true);
            assert_eq!(app.redo_stack.len(),1);
        }
    }
}
