//! Persistent imported raster brush library for Stick.
//!
//! Imported vendor brushes are normalized into Stick's raster stamp model.
//! The original file is kept beside the normalized tip(s) so future versions
//! can improve the mapping without making users re-import their libraries.

use crate::brush_engine::{visit_pressure_dabs_spaced_dense, visit_pressure_dabs_spaced_dense_bounded,visit_pressure_dabs_with_pose};
use crate::project::Stroke;
use base64::Engine;
use eframe::egui;
use flate2::read::ZlibDecoder;
use image::{DynamicImage, GrayImage, ImageFormat, RgbaImage};
use rusqlite::{types::Value, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};
use tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};

const MAX_TIPS: usize = 32;
const MAX_IMPORT_BRUSHES: usize = 128;
const MAX_TIP_SIDE: u32 = 512;
const CUSTOM_BRUSH_ENGINE_VERSION: u32 = 6;

fn default_tip_scale() -> f32 { 1.0 }
fn default_brush_size() -> f32 { 30.0 }
fn default_engine_version() -> u32 { 0 }
fn default_dual_spacing() -> f32 { 1.0 }
fn default_dual_count() -> u8 { 1 }

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CustomBrushRenderMode {
    #[default]
    Stamp,
    Continuous,
}


/// Deterministic HSV variations. Separate stroke and dab amplitudes, normalized
/// to [0,1]; an empty/legacy preset is exactly the original RGB.
#[derive(Serialize,Deserialize,Clone,Debug,PartialEq,Default)]
#[serde(default)]
pub struct ColorDynamics{
    pub stroke:[f32;3],
    pub dab:[f32;3],
}
impl ColorDynamics{
    fn normalized(mut self)->Self{
        for v in self.stroke.iter_mut().chain(self.dab.iter_mut()){
            *v=if v.is_finite(){v.clamp(0.0,1.0)}else{0.0};
        }
        self
    }
    fn active(&self)->bool{self.stroke.iter().chain(self.dab.iter()).any(|v|v.is_finite()&&*v>0.0)}
    fn rgb(&self,base:[u8;3],seed:u32,ordinal:u32)->[u8;3]{
        if !self.active(){return base;}
        let [r,g,b]=base.map(|v|v as f32/255.0);
        let max=r.max(g).max(b);let min=r.min(g).min(b);let delta=max-min;
        let hue=if delta<=1e-6{0.0}else if max==r{((g-b)/delta).rem_euclid(6.0)/6.0}
            else if max==g{((b-r)/delta+2.0)/6.0}else{((r-g)/delta+4.0)/6.0};
        let sat=if max>0.0{delta/max}else{0.0};
        let offset=|i:usize| {
            let key=seed.wrapping_add((i as u32+1).wrapping_mul(0x9e3779b9));
            let stroke=(unit_noise(key)*2.0-1.0)*self.stroke[i];
            let dab=(unit_noise(key.wrapping_add(ordinal.wrapping_add(1).wrapping_mul(0x85ebca6b)))*2.0-1.0)*self.dab[i];
            stroke+dab
        };
        let h=(hue+offset(0)*0.5).rem_euclid(1.0)*6.0;
        let s=(sat+offset(1)).clamp(0.0,1.0);let v=(max+offset(2)).clamp(0.0,1.0);
        let chroma=v*s;let x=chroma*(1.0-((h%2.0)-1.0).abs());let m=v-chroma;
        let rgb=match h.floor() as i32{0=>[chroma,x,0.],1=>[x,chroma,0.],2=>[0.,chroma,x],
            3=>[0.,x,chroma],4=>[x,0.,chroma],_=>[chroma,0.,x]};
        rgb.map(|c|((c+m)*255.0).round().clamp(0.0,255.0) as u8)
    }
}

/// Secondary tip supports a legacy coverage mask or an independent stamp stream.
#[derive(Serialize,Deserialize,Clone,Debug,PartialEq)]
pub struct DualMeta{
    #[serde(default)]
    pub independent:bool,
    #[serde(default="default_dual_spacing")]
    pub spacing:f32,
    #[serde(default)]
    pub scatter:f32,
    #[serde(default="default_dual_count")]
    pub scatter_count:u8,
    #[serde(default)]
    pub count_jitter:f32,
    #[serde(default)]
    pub scatter_both_axes:bool,
    #[serde(default)]
    pub scatter_pressure:bool,
    #[serde(default)]
    pub count_pressure:bool,
    #[serde(default)]
    pub size_jitter:f32,
    #[serde(default)]
    pub flip_x:bool,
    #[serde(default)]
    pub flip_y:bool,
    #[serde(default)]
    pub follow_stroke:bool,
    #[serde(default)]
    pub angle_jitter:f32,
    pub path:String,
    pub scale:f32,
    pub angle_deg:f32,
    pub strength:f32,
    pub source_mode:String,
}
#[derive(Clone,Debug)]
pub struct DualDraft{
    pub independent:bool,
    pub spacing:f32,
    pub scatter:f32,
    pub scatter_count:u8,
    pub count_jitter:f32,
    pub scatter_both_axes:bool,
    pub scatter_pressure:bool,
    pub count_pressure:bool,
    pub size_jitter:f32,
    pub flip_x:bool,
    pub flip_y:bool,
    pub follow_stroke:bool,
    pub angle_jitter:f32,
    pub mask:TipMask,
    pub scale:f32,
    pub angle_deg:f32,
    pub strength:f32,
    pub source_mode:String,
}
fn dual_from_mask(mask:TipMask,scale:f32,angle_deg:f32,strength:f32,source_mode:String)->Option<DualDraft>{
    if !grain_mask_valid(&mask)||!scale.is_finite()||!angle_deg.is_finite()||!strength.is_finite(){return None;}
    Some(DualDraft{independent:false,spacing:1.0,scatter:0.0,scatter_count:1,count_jitter:0.0,
        scatter_both_axes:false,scatter_pressure:false,count_pressure:false,size_jitter:0.0,flip_x:false,flip_y:false,
        follow_stroke:false,angle_jitter:0.0,mask,scale:scale.clamp(0.05,4.0),angle_deg:angle_deg.rem_euclid(360.0),
        strength:strength.clamp(0.0,1.0),source_mode})
}
fn save_dual(dual:Option<&DualDraft>,dir:&Path)->Result<Option<DualMeta>,String>{
    let Some(d)=dual else{return Ok(None);};
    if !grain_mask_valid(&d.mask){return Err("Invalid secondary brush tip".into());}
    let path=store_shared_mask(dir.parent().ok_or("Invalid brush directory")?,&d.mask)?;
    Ok(Some(DualMeta{independent:d.independent,spacing:d.spacing.clamp(0.1,4.0),scatter:d.scatter.clamp(0.0,3.0),
        scatter_count:d.scatter_count.clamp(1,16),count_jitter:d.count_jitter.clamp(0.0,1.0),
        scatter_both_axes:d.scatter_both_axes,scatter_pressure:d.scatter_pressure,count_pressure:d.count_pressure,
        size_jitter:d.size_jitter.clamp(0.0,1.0),flip_x:d.flip_x,flip_y:d.flip_y,
        follow_stroke:d.follow_stroke,angle_jitter:d.angle_jitter.clamp(0.0,180.0),
        path:path.to_string_lossy().to_string(),scale:d.scale,angle_deg:d.angle_deg,
        strength:d.strength,source_mode:d.source_mode.clone()}))
}
fn sample_mask(mask:&TipMask,x:f32,y:f32)->f32{
    // Pixel-center coordinates. Outside the finite secondary tip is transparent.
    if !x.is_finite()||!y.is_finite()||x< -1.0||y< -1.0||x>mask.width as f32||y>mask.height as f32{return 0.0;}
    let (x0,y0)=(x.floor() as i32,y.floor() as i32);
    let (fx,fy)=(x-x.floor(),y-y.floor());
    let at=|x:i32,y:i32|->f32{
        if x<0||y<0||x>=mask.width as i32||y>=mask.height as i32{return 0.0;}
        mask.data[y as usize*mask.width as usize+x as usize] as f32/255.0
    };
    let a=at(x0,y0)*(1.0-fx)+at(x0+1,y0)*fx;
    let b=at(x0,y0+1)*(1.0-fx)+at(x0+1,y0+1)*fx;
    a*(1.0-fy)+b*fy
}
fn dual_blend_mode_supported(mode:&str)->bool{
    matches!(mode,"unspecified"|"Nrml"|"normal"|"Mltp"|"multiply"|"Drkn"|"darken"|"Lghn"|"lighten"|
        "Scrn"|"screen"|"Ovrl"|"overlay"|"SftL"|"softLight"|"HrdL"|"hardLight"|
        "CBrn"|"colorBurn"|"CDdg"|"colorDodge"|"linearBurn"|"hardMix"|"Dfrn"|"difference"|
        "Xclu"|"exclusion"|"Sbtr"|"subtract"|"Add "|"Add"|"linearDodge"|"Div "|"divide")
}
fn dual_blend_alpha(backdrop:f32,source:f32,mode:&str)->f32{
    let (a,b)=(backdrop.clamp(0.0,1.0),source.clamp(0.0,1.0));
    let burn=|x:f32,y:f32|if y<=1e-6{0.0}else{(1.0-((1.0-x)/y).min(1.0)).clamp(0.0,1.0)};
    let dodge=|x:f32,y:f32|if y>=1.0-1e-6{1.0}else{(x/(1.0-y)).min(1.0).clamp(0.0,1.0)};
    let vivid=if b<0.5{burn(a,2.0*b)}else{dodge(a,2.0*b-1.0)};
    let value=match mode{
        "Nrml"|"normal"=>b+a*(1.0-b),
        "Mltp"|"multiply"=>a*b,
        "Drkn"|"darken"=>a.min(b),
        "Lghn"|"lighten"=>a.max(b),
        "Scrn"|"screen"=>1.0-(1.0-a)*(1.0-b),
        "Ovrl"|"overlay"=>if a<=0.5{2.0*a*b}else{1.0-2.0*(1.0-a)*(1.0-b)},
        "SftL"|"softLight"=>if b<=0.5{a-(1.0-2.0*b)*a*(1.0-a)}else{
            let d=if a<=0.25{((16.0*a-12.0)*a+4.0)*a}else{a.sqrt()};
            a+(2.0*b-1.0)*(d-a)
        },
        "HrdL"|"hardLight"=>if b<=0.5{2.0*a*b}else{1.0-2.0*(1.0-a)*(1.0-b)},
        "CBrn"|"colorBurn"=>burn(a,b),
        "CDdg"|"colorDodge"=>dodge(a,b),
        "linearBurn"=>(a+b-1.0).max(0.0),
        "hardMix"=>if vivid>=0.5{1.0}else{0.0},
        "Dfrn"|"difference"=>(a-b).abs(),
        "Xclu"|"exclusion"=>a+b-2.0*a*b,
        "Sbtr"|"subtract"=>(a-b).max(0.0),
        "Add "|"Add"|"linearDodge"=>(a+b).min(1.0),
        "Div "|"divide"=>if b<=1e-6{1.0}else{(a/b).min(1.0)},
        _=>a*b,
    };
    value.clamp(0.0,1.0)
}
fn apply_dual(tip:&mut TipMask,secondary:&TipMask,scale:f32,angle_deg:f32,strength:f32,source_mode:&str){
    if !grain_mask_valid(tip)||!grain_mask_valid(secondary)||!scale.is_finite()||!angle_deg.is_finite()||!strength.is_finite(){return;}
    let strength=strength.clamp(0.0,1.0);
    if strength==0.0{return;}
    let span=tip.width.max(tip.height) as f32*scale.clamp(0.05,4.0);
    let ratio=secondary.width.max(secondary.height) as f32/span;
    let (sin,cos)=angle_deg.rem_euclid(360.0).to_radians().sin_cos();
    for y in 0..tip.height as usize{
        for x in 0..tip.width as usize{
            let dx=x as f32+0.5-tip.width as f32*0.5;
            let dy=y as f32+0.5-tip.height as f32*0.5;
            let u=(dx*cos+dy*sin)*ratio+secondary.width as f32*0.5-0.5;
            let v=(-dx*sin+dy*cos)*ratio+secondary.height as f32*0.5-0.5;
            let coverage=sample_mask(secondary,u,v);
            let i=y*tip.width as usize+x;
            let original=tip.data[i] as f32/255.0;
            let combined=dual_blend_alpha(original,coverage,source_mode);
            tip.data[i]=((original+(combined-original)*strength)*255.0).round().clamp(0.0,255.0) as u8;
        }
    }
}

/// Coverage-only texture blend modes. Never introduce ink outside the
/// primary tip envelope, even for contrast and difference modes.
#[derive(Serialize,Deserialize,Clone,Copy,Debug,PartialEq,Eq,Default)]
pub enum GrainBlendMode{
    #[default]
    Multiply,
    Darken,
    Subtract,
    LinearBurn,
    Overlay,
    SoftLight,
    HardLight,
    ColorBurn,
    Difference,
}
impl GrainBlendMode{
    fn from_abr(mode:&str)->Option<Self>{
        Some(match mode{
            "Mltp"|"multiply"|"Nrml"|"normal"=>Self::Multiply,
            "Drkn"|"darken"=>Self::Darken,
            "Sbtr"|"subtract"=>Self::Subtract,
            "LBrn"|"linearBurn"=>Self::LinearBurn,
            "Ovrl"|"overlay"=>Self::Overlay,
            "SftL"|"softLight"=>Self::SoftLight,
            "HrdL"|"hardLight"=>Self::HardLight,
            "CBrn"|"colorBurn"=>Self::ColorBurn,
            "Dfrn"|"difference"=>Self::Difference,
            _=>return None,
        })
    }
    fn apply(self,base:f32,grain:f32,depth:f32)->f32{
        let a=base.clamp(0.0,1.0);
        let b=grain.clamp(0.0,1.0);
        let depth=depth.clamp(0.0,1.0);
        if depth==0.0||a==0.0{return a;}
        // Preserve the original multiply arithmetic for legacy presets.
        if self==Self::Multiply{return a*(1.0-depth+depth*b);}
        let key=match self{
            Self::Multiply=>"Mltp",Self::Darken=>"Drkn",Self::Subtract=>"Sbtr",
            Self::LinearBurn=>"linearBurn",Self::Overlay=>"Ovrl",Self::SoftLight=>"SftL",
            Self::HardLight=>"HrdL",Self::ColorBurn=>"CBrn",Self::Difference=>"Dfrn",
        };
        let blended=dual_blend_alpha(a,b,key).min(a);
        a+(blended-a)*depth
    }
}
/// Texture depth modulation and tonal corrections; neutral defaults retain
/// the old mask-baking path for ordinary tip-local grain.
#[derive(Serialize,Deserialize,Clone,Debug,PartialEq,Default)]
#[serde(default)]
pub struct GrainDynamics{
    pub blend_mode:GrainBlendMode,
    pub depth_pressure:bool,
    pub depth_min:f32,
    pub depth_jitter:f32,
    pub brightness:f32,
    pub contrast:f32,
}
impl GrainDynamics{
    fn normalized(mut self)->Self{
        let finite=|v:f32,lo:f32,hi:f32|if v.is_finite(){v.clamp(lo,hi)}else{0.0};
        self.depth_min=finite(self.depth_min,0.0,1.0);
        self.depth_jitter=finite(self.depth_jitter,0.0,1.0);
        self.brightness=finite(self.brightness,-1.0,1.0);
        self.contrast=finite(self.contrast,-0.5,1.0);
        self
    }
    fn varies_depth(&self)->bool{self.depth_pressure||self.depth_jitter>0.0}
    fn depth_for(&self,base:f32,pressure:f32,noise:f32)->f32{
        let floor=self.depth_min.min(base);
        let level=if self.depth_pressure{floor+(base-floor)*pressure.clamp(0.0,1.0)}else{base};
        (level-(level-floor)*self.depth_jitter*noise.clamp(0.0,1.0)).clamp(0.0,1.0)
    }
    fn adjust_tone(&self,mask:&mut TipMask){
        if self.brightness==0.0&&self.contrast==0.0{return;}
        let gain=1.0+self.contrast;
        for v in &mut mask.data{
            *v=(((f32::from(*v)/255.0-0.5)*gain+0.5+self.brightness).clamp(0.0,1.0)*255.0).round() as u8;
        }
    }
}
/// Independent repeating texture resource, with either tip-local or
/// document-fixed coordinates.
#[derive(Serialize,Deserialize,Clone,Debug,PartialEq)]
pub struct GrainMeta {
    #[serde(default)]
    pub dynamics:GrainDynamics,
    #[serde(default)]
    pub canvas_fixed:bool,
    pub path:String,
    pub scale:f32,
    pub depth:f32,
    pub invert:bool,
}
#[derive(Clone,Debug)]
pub struct GrainDraft{
    pub dynamics:GrainDynamics,
    pub canvas_fixed:bool,
    pub mask:TipMask,
    pub scale:f32,
    pub depth:f32,
    pub invert:bool,
}
fn grain_mask_valid(mask:&TipMask)->bool{
    mask.width>0 && mask.height>0 && mask.width<=MAX_TIP_SIDE && mask.height<=MAX_TIP_SIDE &&
        (mask.width as usize).checked_mul(mask.height as usize)==Some(mask.data.len())
}
fn grain_from_mask(mask:TipMask,scale:f32,depth:f32,invert:bool)->Option<GrainDraft>{
    if mask.width==0 || mask.height==0 ||
        (mask.width as usize).checked_mul(mask.height as usize)!=Some(mask.data.len()){return None;}
    if !scale.is_finite() || !depth.is_finite(){return None;}
    let mask=downsample_tip(mask);
    grain_mask_valid(&mask).then_some(GrainDraft{dynamics:GrainDynamics::default(),canvas_fixed:false,mask,scale:scale.clamp(0.05,4.0),depth:depth.clamp(0.0,1.0),invert})
}
fn save_grain(grain:Option<&GrainDraft>,dir:&Path)->Result<Option<GrainMeta>,String>{
    let Some(g)=grain else{return Ok(None);};
    if !grain_mask_valid(&g.mask){return Err("Invalid grain mask".into());}
    let path=store_shared_mask(dir.parent().ok_or("Invalid brush directory")?,&g.mask)?;
    Ok(Some(GrainMeta{dynamics:g.dynamics.clone().normalized(),canvas_fixed:g.canvas_fixed,path:path.to_string_lossy().to_string(),scale:g.scale,depth:g.depth,invert:g.invert}))
}

// Tone adjustments apply to the runtime copy only. Original grain.png
// remains unchanged across Studio saves and registry rebuilds.
fn prepare_grain(mut grain:GrainDraft,tips:&mut [TipMask])->Option<GrainDraft>{
    grain.dynamics=grain.dynamics.normalized();
    grain.dynamics.adjust_tone(&mut grain.mask);
    if grain.canvas_fixed||grain.dynamics.varies_depth(){
        Some(grain)
    }else{
        for tip in tips{apply_grain(tip,&grain.mask,grain.scale,grain.depth,grain.invert,grain.dynamics.blend_mode);}
        None
    }
}
fn grain_from_meta(mask:TipMask,g:&GrainMeta)->Option<GrainDraft>{
    grain_from_mask(mask,g.scale,g.depth,g.invert).map(|mut grain|{
        grain.canvas_fixed=g.canvas_fixed;
        grain.dynamics=g.dynamics.clone().normalized();
        grain
    })
}

// Repeating, bilinear texture sample in native texture pixel coordinates.
fn grain_sample(g:&GrainDraft,gx:f32,gy:f32,depth:f32,base:f32)->f32{
    if depth<=0.0{return base;}
    let (w,h)=(g.mask.width as usize,g.mask.height as usize);
    if w==0||h==0||w.checked_mul(h)!=Some(g.mask.data.len())||!gx.is_finite()||!gy.is_finite(){return base;}
    let gx=gx.rem_euclid(w as f32);
    let gy=gy.rem_euclid(h as f32);
    let (x0,y0)=(gx.floor() as usize%w,gy.floor() as usize%h);
    let (x1,y1)=((x0+1)%w,(y0+1)%h);
    let (fx,fy)=(gx.fract(),gy.fract());
    let a=g.mask.data[y0*w+x0] as f32*(1.0-fx)+g.mask.data[y0*w+x1] as f32*fx;
    let b=g.mask.data[y1*w+x0] as f32*(1.0-fx)+g.mask.data[y1*w+x1] as f32*fx;
    let light=(a*(1.0-fy)+b*fy)/255.0;
    let coverage=if g.invert{1.0-light}else{light};
    g.dynamics.blend_mode.apply(base,coverage,depth)
}
#[cfg(test)]
fn fixed_grain_coverage(grain:Option<&GrainDraft>,x:f32,y:f32)->f32{
    let Some(g)=grain else{return 1.0;};
    let scale=g.scale.clamp(0.05,4.0);
    grain_sample(g,x/scale-0.5,y/scale-0.5,g.depth.clamp(0.0,1.0),1.0)
}
// Compute depth once per dab, not per pixel. The same seed and stamp ordinal
// are used by dry preview/export and wet pickup.
fn grain_stamp_depth(grain:Option<&GrainDraft>,pressure:f32,seed:u32,ordinal:u32)->f32{
    let Some(g)=grain else{return 0.0;};
    let noise=unit_noise(seed.wrapping_add(ordinal.wrapping_mul(0x85ebca6b)).wrapping_add(211));
    g.dynamics.depth_for(g.depth,pressure,noise)
}
fn stamp_grain_coverage(grain:Option<&GrainDraft>,tip:&TipMask,is_dual:bool,
    position:[f32;2],uv:[f32;2],depth:f32,base:f32)->f32{
    let Some(g)=grain else{return base;};
    let scale=g.scale.clamp(0.05,4.0);
    if g.canvas_fixed{
        grain_sample(g,position[0]/scale-0.5,position[1]/scale-0.5,depth,base)
    }else if is_dual{
        // Preserve the existing rule: local primary grain does not texture
        // an independent secondary tip.
        base
    }else{
        let span=tip.width.max(tip.height) as f32*scale;
        let gmax=g.mask.width.max(g.mask.height).max(1) as f32;
        let tw=(span*g.mask.width as f32/gmax).max(1.0);
        let th=(span*g.mask.height as f32/gmax).max(1.0);
        let gx=(uv[0]+1.0)*0.5*tip.width as f32/tw*g.mask.width as f32-0.5;
        let gy=(uv[1]+1.0)*0.5*tip.height as f32/th*g.mask.height as f32-0.5;
        grain_sample(g,gx,gy,depth,base)
    }
}

fn apply_grain(tip:&mut TipMask,grain:&TipMask,scale:f32,depth:f32,invert:bool,mode:GrainBlendMode){
    if !grain_mask_valid(tip) || !grain_mask_valid(grain) || !scale.is_finite() || !depth.is_finite(){return;}
    let depth=depth.clamp(0.0,1.0);
    if depth==0.0{return;}
    let scale=scale.clamp(0.05,4.0);
    // Repeat a texture tile over the tip, maintaining its aspect ratio.
    // One tile at scale 1 spans the tip's longer side.
    let span=tip.width.max(tip.height) as f32 * scale;
    let gmax=grain.width.max(grain.height) as f32;
    let tile_w=(span*grain.width as f32/gmax).max(1.0);
    let tile_h=(span*grain.height as f32/gmax).max(1.0);
    let (gw,gh)=(grain.width as usize,grain.height as usize);
    for y in 0..tip.height as usize{
        for x in 0..tip.width as usize{
            let gx=((x as f32+0.5)/tile_w*gw as f32-0.5).rem_euclid(gw as f32);
            let gy=((y as f32+0.5)/tile_h*gh as f32-0.5).rem_euclid(gh as f32);
            let (x0,y0)=(gx.floor() as usize%gw,gy.floor() as usize%gh);
            let (x1,y1)=((x0+1)%gw,(y0+1)%gh);
            let (fx,fy)=(gx.fract(),gy.fract());
            let a=grain.data[y0*gw+x0] as f32*(1.0-fx)+grain.data[y0*gw+x1] as f32*fx;
            let b=grain.data[y1*gw+x0] as f32*(1.0-fx)+grain.data[y1*gw+x1] as f32*fx;
            let light=(a*(1.0-fy)+b*fy)/255.0;
            let coverage=if invert{1.0-light}else{light};
            let idx=y*tip.width as usize+x;
            tip.data[idx]=(mode.apply(tip.data[idx] as f32/255.0,coverage,depth)*255.0).round() as u8;
        }
    }
}

/// Per-preset response curves, normalized to [0,1]. Empty means legacy linear.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct PressureCurves {
    #[serde(default)]
    pub overall: Vec<[f32;2]>,
    #[serde(default)]
    pub size: Vec<[f32;2]>,
    #[serde(default)]
    pub opacity: Vec<[f32;2]>,
}
const MAX_CURVE_POINTS:usize=64;
fn valid_curve(points:&[[f32;2]])->bool{
    (2..=MAX_CURVE_POINTS).contains(&points.len())
        && points.iter().all(|p|p.iter().all(|v|v.is_finite()&&(0.0..=1.0).contains(v)))
        && points.windows(2).all(|p|p[0][0]<p[1][0])
}
fn curve_value(points:&[[f32;2]],pressure:f32)->f32{
    if !valid_curve(points){return pressure;}
    let p=pressure.clamp(0.0,1.0);
    if p<=points[0][0]{return points[0][1];}
    for w in points.windows(2){
        if p<=w[1][0]{
            let t=(p-w[0][0])/(w[1][0]-w[0][0]);
            return w[0][1]+t*(w[1][1]-w[0][1]);
        }
    }
    points.last().map(|p|p[1]).unwrap_or(p)
}
impl PressureCurves{
    fn normalized(mut self)->Self{
        for curve in [&mut self.overall,&mut self.size,&mut self.opacity]{
            if !valid_curve(curve){curve.clear();}
        }
        self
    }
    fn response(&self,p:f32)->(f32,f32){
        let p=curve_value(&self.overall,p);
        (curve_value(&self.size,p),curve_value(&self.opacity,p))
    }
}

/// Additional primary stamp dynamics. Legacy presets deserialize to exactly
/// one stamp per center and retain their original scatter and tip sequence.
#[derive(Serialize,Deserialize,Clone,Debug,PartialEq)]
#[serde(default)]
pub struct PrimaryDynamics{
    pub velocity_reference:f32,
    pub velocity_size:f32,
    pub velocity_flow:f32,
    pub tilt_size:f32,
    pub tilt_roundness:f32,
    pub barrel_rotation:bool,
    pub tilt_direction:bool,
    pub initial_direction:bool,
    pub direction_smoothing:f32,
    pub fade_distance:f32,
    pub fade_size:f32,
    pub fade_flow:f32,
    pub opacity_jitter:f32,
    pub opacity_min:f32,
    pub flow_jitter:f32,
    pub flow_min:f32,
    pub flow_pressure:bool,
    pub roundness_jitter:f32,
    pub roundness_min:f32,
    pub roundness_pressure:bool,
    pub size_jitter:f32,
    pub angle_jitter:f32,
    pub scatter_count:u8,
    pub count_jitter:f32,
    pub scatter_both_axes:bool,
    pub scatter_pressure:bool,
    pub count_pressure:bool,
    pub flip_x:bool,
    pub flip_y:bool,
}
impl Default for PrimaryDynamics{
    fn default()->Self{
        Self{velocity_reference:1000.0,velocity_size:0.0,velocity_flow:0.0,tilt_size:0.0,tilt_roundness:0.0,barrel_rotation:false,tilt_direction:false,initial_direction:false,direction_smoothing:0.0,fade_distance:0.0,fade_size:0.0,fade_flow:0.0,
            opacity_jitter:0.0,opacity_min:0.0,flow_jitter:0.0,flow_min:0.0,
            flow_pressure:false,roundness_jitter:0.0,roundness_min:0.05,roundness_pressure:false,
            size_jitter:0.0,angle_jitter:0.0,scatter_count:1,count_jitter:0.0,
            scatter_both_axes:false,scatter_pressure:false,count_pressure:false,flip_x:false,flip_y:false}
    }
}
impl PrimaryDynamics{
    fn normalized(mut self)->Self{
        let clamp=|v:f32,max:f32|if v.is_finite(){v.clamp(0.0,max)}else{0.0};
        self.velocity_reference=if self.velocity_reference.is_finite(){self.velocity_reference.clamp(1.0,20_000.0)}else{1000.0};
        self.velocity_size=clamp(self.velocity_size,1.0);
        self.velocity_flow=clamp(self.velocity_flow,1.0);
        self.tilt_size=clamp(self.tilt_size,1.0);
        self.tilt_roundness=clamp(self.tilt_roundness,1.0);
        self.direction_smoothing=clamp(self.direction_smoothing,1000.0);
        self.fade_distance=clamp(self.fade_distance,100_000.0);
        self.fade_size=clamp(self.fade_size,1.0);
        self.fade_flow=clamp(self.fade_flow,1.0);
        self.opacity_jitter=clamp(self.opacity_jitter,1.0);
        self.opacity_min=clamp(self.opacity_min,1.0);
        self.flow_jitter=clamp(self.flow_jitter,1.0);
        self.flow_min=clamp(self.flow_min,1.0);
        self.roundness_jitter=clamp(self.roundness_jitter,1.0);
        self.roundness_min=clamp(self.roundness_min,1.0).max(0.05);
        self.size_jitter=clamp(self.size_jitter,1.0);
        self.angle_jitter=clamp(self.angle_jitter,180.0);
        self.count_jitter=clamp(self.count_jitter,1.0);
        self.scatter_count=self.scatter_count.clamp(1,16);
        self
    }
    fn velocity_factors(&self,speed:Option<f32>)->(f32,f32){
        let fraction=speed.filter(|v|v.is_finite()&&*v>=0.0)
            .map_or(0.0,|v|(v/self.velocity_reference.max(1.0)).clamp(0.0,1.0));
        (1.0-0.9*self.velocity_size*fraction,1.0-self.velocity_flow*fraction)
    }
    fn fade_factors(&self,distance:f64)->(f32,f32){
        let progress=if self.fade_distance>0.0{(distance/f64::from(self.fade_distance)).clamp(0.0,1.0) as f32}else{0.0};
        (1.0-self.fade_size*progress,1.0-self.fade_flow*progress)
    }
    // A minimum is a lower bound on the random reduction, never an
    // instruction to increase an already lower pressure-controlled value.
    fn jitter_factor(level:f32,minimum:f32,jitter:f32,noise:f32)->f32{
        let floor=minimum.min(level);
        level-(level-floor)*jitter*noise
    }
    fn pressure_factor(p:f32,minimum:f32,enabled:bool)->f32{
        if enabled{minimum+(1.0-minimum)*p.clamp(0.0,1.0)}else{1.0}
    }
    fn roundness_factor(&self,p:f32,noise:f32)->f32{
        Self::jitter_factor(Self::pressure_factor(p,self.roundness_min,self.roundness_pressure),
            self.roundness_min,self.roundness_jitter,noise).clamp(0.05,1.0)
    }
    fn transfer_factor(&self,opacity:f32,p:f32,opacity_noise:f32,flow_noise:f32)->f32{
        let opacity=Self::jitter_factor(opacity,self.opacity_min,self.opacity_jitter,opacity_noise);
        let flow=Self::jitter_factor(Self::pressure_factor(p,self.flow_min,self.flow_pressure),
            self.flow_min,self.flow_jitter,flow_noise);
        opacity*flow
    }
    fn count(&self,p:f32,seed:u32,ordinal:u32)->u32{
        let max=self.scatter_count.clamp(1,16) as u32;
        let n=if self.count_pressure{1+((max-1) as f32*p.clamp(0.0,1.0)).round() as u32}else{max};
        let noise=unit_noise(seed.wrapping_add(ordinal.wrapping_mul(0x27d4eb2d)).wrapping_add(53));
        n.saturating_sub(((n-1) as f32*self.count_jitter*noise).round() as u32).max(1)
    }
}
/// Optional explicit smudge controls. None preserves the original wet_mix
/// equation exactly, including for imported and previously saved presets.
#[derive(Serialize,Deserialize,Clone,Copy,Debug,PartialEq)]
pub struct SmudgeSettings{
    pub pickup:f32,pub retention:f32,pub mix:f32,
    #[serde(default)]
    pub footprint:bool,
    #[serde(default)]
    pub pressure_pickup:bool,
    #[serde(default)]
    pub displacement:bool,
}
impl Default for SmudgeSettings{
    fn default()->Self{Self{pickup:0.65,retention:0.95,mix:1.0,footprint:false,pressure_pickup:false,displacement:false}}
}
impl SmudgeSettings{
    fn normalized(self)->Self{
        let clean=|v:f32|if v.is_finite(){v.clamp(0.0,1.0)}else{0.0};
        Self{pickup:clean(self.pickup),retention:clean(self.retention),mix:clean(self.mix),..self}
    }
}
/// Color mixing model for destination-aware wet brushes, independent of
/// opacity/compositing. RybArtistic is an artistic approximation, not
/// measured spectral reflectance or a physical pigment simulation.
#[derive(Serialize,Deserialize,Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum WetColorModel{
    #[default]
    Rgb,
    RybArtistic,
}
impl WetColorModel{
    fn is_rgb(&self)->bool{*self==Self::Rgb}
    fn mix(self,a:[f32;3],b:[f32;3],t:f32)->[f32;3]{
        match self{Self::Rgb=>mix_rgb(a,b,t),Self::RybArtistic=>mix_ryb_artistic(a,b,t)}
    }
}
/// Artistic media controls, independent of the RGB/RYB mixing model.
#[derive(Serialize,Deserialize,Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum MediaKind{
    #[default]
    Oil,
    Watercolor,
    Ink,
}
/// Optional moisture, with opt-in session carryover. Drying is indexed by canonical dab
/// ordinal, never wall clock time, for reproducible preview/commit.
#[derive(Serialize,Deserialize,Clone,Copy,Debug,PartialEq)]
#[serde(default)]
pub struct WetnessSettings{
    pub moisture:f32,
    pub drying:f32,
    pub rewet:f32,
    pub persistent:bool,
}
impl Default for WetnessSettings{
    fn default()->Self{Self{moisture:0.8,drying:0.25,rewet:0.25,persistent:false}}
}
impl WetnessSettings{
    fn normalized(self)->Self{
        let clean=|v:f32|if v.is_finite(){v.clamp(0.,1.)}else{0.};
        Self{moisture:clean(self.moisture),drying:clean(self.drying),rewet:clean(self.rewet),persistent:self.persistent}
    }
}
/// Opt-in, bounded per-dab pigment transport for watercolor. Legacy
/// presets omit this field and retain their original output.
#[derive(Serialize,Deserialize,Clone,Copy,Debug,PartialEq)]
#[serde(default)]
pub struct WatercolorSettings{
    pub diffusion:f32,
    pub edge_darkening:f32,
}
impl Default for WatercolorSettings{
    fn default()->Self{Self{diffusion:0.6,edge_darkening:0.35}}
}
impl WatercolorSettings{
    fn normalized(self)->Self{
        let clean=|v:f32|if v.is_finite(){v.clamp(0.,1.)}else{0.};
        Self{diffusion:clean(self.diffusion),edge_darkening:clean(self.edge_darkening)}
    }
    fn active(self)->bool{self.diffusion>0.||self.edge_darkening>0.}
}
/// Optional artistic paper response for watercolor and ink. Parameters
/// describe coverage and retained surface water, not a physical paper model.
#[derive(Serialize,Deserialize,Clone,Copy,Debug,PartialEq)]
#[serde(default)]
pub struct PaperSettings{
    pub absorption:f32,
    pub grain:f32,
    pub pigment_buildup:f32,
    pub ink_bleed:f32,
}
impl Default for PaperSettings{
    fn default()->Self{Self{absorption:0.45,grain:0.25,pigment_buildup:0.4,ink_bleed:0.5}}
}
impl PaperSettings{
    fn normalized(self,kind:MediaKind)->Option<Self>{
        if kind==MediaKind::Oil{return None;}
        let clean=|v:f32|if v.is_finite(){v.clamp(0.,1.)}else{0.};
        let p=Self{absorption:clean(self.absorption),grain:clean(self.grain),
            pigment_buildup:clean(self.pigment_buildup),
            ink_bleed:if kind==MediaKind::Ink{clean(self.ink_bleed)}else{0.}};
        (p.absorption>0.||p.grain>0.||p.pigment_buildup>0.||p.ink_bleed>0.).then_some(p)
    }
    // Stable document-coordinate tooth; independent of stamp ordinal,
    // random stroke seed, crop origin and preview checkpoint.
    fn tooth(x:u32,y:u32)->f32{
        unit_noise(x.wrapping_mul(0x9e3779b9)^y.wrapping_mul(0x85ebca6b)^0x50415052)
    }
    fn mobility(self,base:f32)->f32{base*(1.-0.65*self.absorption)}
    fn deposit(self,alpha:f32,prior:f32,wet:f32,x:u32,y:u32)->(f32,f32){
        let tooth=Self::tooth(x,y);
        // Slightly less pigment on paper peaks; retain the old alpha when
        // grain is zero. Existing paint coverage is a bounded buildup proxy.
        let a=alpha*(1.-0.45*self.grain*tooth);
        let a=(a+a*(1.-a)*0.65*self.pigment_buildup*prior).clamp(0.,1.);
        // Dry paper absorbs more incoming water than saturated paper.
        // This reduces newly retained water, never erases prior paint.
        let retained=a*(1.-0.85*self.absorption*(1.-wet));
        (a,retained)
    }
}
/// Artistic relief lighting for oil paint, baked into the raster result.
/// The temporary height proxy belongs to one dab, not the saved layer.
#[derive(Serialize,Deserialize,Clone,Copy,Debug,PartialEq)]
#[serde(default)]
pub struct ImpastoSettings{
    pub thickness:f32,
    pub bristle_ridges:f32,
    pub lighting:f32,
    pub gloss:f32,
    pub light_angle:f32,
}
impl Default for ImpastoSettings{
    fn default()->Self{Self{thickness:0.7,bristle_ridges:0.5,lighting:0.65,gloss:0.25,light_angle:315.}}
}
impl ImpastoSettings{
    fn normalized(self)->Option<Self>{
        let clean=|v:f32|if v.is_finite(){v.clamp(0.,1.)}else{0.};
        let s=Self{thickness:clean(self.thickness),bristle_ridges:clean(self.bristle_ridges),
            lighting:clean(self.lighting),gloss:clean(self.gloss),
            light_angle:if self.light_angle.is_finite(){self.light_angle.clamp(0.,360.)}else{315.}};
        (s.thickness>0.&&s.lighting>0.).then_some(s)
    }
    fn height(self,alpha:f32,pressure:f32,viscosity:f32,prior:f32,across:f32)->f32{
        // Brush-local ridges follow the rotated tip. Prior alpha is only
        // a proxy for underlying paint, not a persistent height field.
        let ridge=0.5+0.5*(across*6.*std::f32::consts::TAU).cos();
        alpha*self.thickness*(0.4+0.6*pressure)*(0.5+0.5*viscosity)*
            (0.7+0.3*prior)*(1.-0.45*self.bristle_ridges*ridge)
    }
    fn shade(self,rgb:[f32;3],dx:f32,dy:f32,light:[f32;2])->[f32;3]{
        // Central differences approximate a normal in pixel space.
        // Subtract flat-surface response so a uniform deposit is unchanged.
        let nx=-4.*dx;let ny=-4.*dy;
        let inv=(1.+nx*nx+ny*ny).sqrt().recip();
        let flat=std::f32::consts::FRAC_1_SQRT_2;
        let diffuse=((nx*light[0]+ny*light[1]+1.)*inv*flat).clamp(0.,1.);
        let half_z=0.9238795f32;let half_xy=0.38268343f32;
        let spec=((nx*light[0]*half_xy+ny*light[1]*half_xy+half_z)*inv).clamp(0.,1.);
        let highlight=(spec.powi(12)-half_z.powi(12)).max(0.)*self.gloss;
        let delta=self.lighting*(0.65*(diffuse-flat)+0.45*highlight);
        rgb.map(|v|if delta>=0.{v+(1.-v)*delta.min(1.)}else{v*(1.+delta.max(-1.))})
    }
}
#[derive(Serialize,Deserialize,Clone,Copy,Debug,PartialEq)]
#[serde(default)]
pub struct MediaSettings{
    pub kind:MediaKind,
    pub viscosity:f32,
    pub fluidity:f32,
    pub paint_load:f32,
    pub dilution:f32,
    pub accumulation:f32,
    #[serde(skip_serializing_if="Option::is_none")]
    pub wetness:Option<WetnessSettings>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub watercolor:Option<WatercolorSettings>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub paper:Option<PaperSettings>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub impasto:Option<ImpastoSettings>,
}
impl Default for MediaSettings{
    fn default()->Self{Self::preset(MediaKind::Oil)}
}
impl MediaSettings{
    pub fn preset(kind:MediaKind)->Self{
        match kind{
            MediaKind::Oil=>Self{kind,viscosity:0.8,fluidity:0.25,paint_load:0.95,dilution:0.08,accumulation:0.8,wetness:None,watercolor:None,paper:None,impasto:None},
            MediaKind::Watercolor=>Self{kind,viscosity:0.12,fluidity:0.85,paint_load:0.85,dilution:0.65,accumulation:0.5,wetness:None,watercolor:None,paper:None,impasto:None},
            MediaKind::Ink=>Self{kind,viscosity:0.3,fluidity:0.65,paint_load:1.0,dilution:0.12,accumulation:0.9,wetness:None,watercolor:None,paper:None,impasto:None},
        }
    }
    fn normalized(self)->Self{
        let clean=|v:f32|if v.is_finite(){v.clamp(0.0,1.0)}else{0.0};
        Self{viscosity:clean(self.viscosity),fluidity:clean(self.fluidity),paint_load:clean(self.paint_load),
            dilution:clean(self.dilution),accumulation:clean(self.accumulation),wetness:self.wetness.map(WetnessSettings::normalized),
            watercolor:if self.kind==MediaKind::Watercolor{self.watercolor.map(WatercolorSettings::normalized).filter(|s|s.active())}else{None},
            paper:self.paper.and_then(|p|p.normalized(self.kind)),
            impasto:if self.kind==MediaKind::Oil{self.impasto.and_then(ImpastoSettings::normalized)}else{None},..self}
    }
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CustomBrushMeta {
    #[serde(default)]
    pub group:String,
    #[serde(default)]
    pub favorite:bool,
    #[serde(default)]
    pub primary_dynamics:PrimaryDynamics,
    #[serde(default)]
    pub color_dynamics:ColorDynamics,
    #[serde(default)]
    pub wet_mix:f32,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub smudge:Option<SmudgeSettings>,
    #[serde(default,skip_serializing_if="WetColorModel::is_rgb")]
    pub wet_color_model:WetColorModel,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub media:Option<MediaSettings>,
    #[serde(default)]
    pub dual:Option<DualMeta>,
    #[serde(default)]
    pub grain:Option<GrainMeta>,
    #[serde(default)]
    pub pressure_curves: PressureCurves,
    pub id: String,
    pub name: String,
    pub source_format: String,
    pub source_path: String,
    pub icon_path: String,
    pub tip_paths: Vec<String>,
    #[serde(default = "default_brush_size")]
    pub default_size: f32,
    pub spacing: f32,
    pub opacity: f32,
    pub flow: f32,
    pub size_pressure: f32,
    pub opacity_pressure: f32,
    pub angle_deg: f32,
    pub follow_stroke: bool,
    pub scatter: f32,
    pub random_tip: bool,
    #[serde(default = "default_tip_scale")]
    pub tip_scale: f32,
    #[serde(default)]
    pub render_mode: CustomBrushRenderMode,
    #[serde(default = "default_engine_version")]
    pub engine_version: u32,
    #[serde(default)]
    pub disabled_reason: String,
    #[serde(default)]
    pub compatibility_note: String,
}

#[derive(Clone, Debug)]
pub struct ImportedBrushDraft {
    pub primary_dynamics:PrimaryDynamics,
    pub color_dynamics:ColorDynamics,
    pub wet_mix:f32,
    pub smudge:Option<SmudgeSettings>,
    pub wet_color_model:WetColorModel,
    pub media:Option<MediaSettings>,
    pub dual:Option<DualDraft>,
    pub grain:Option<GrainDraft>,
    pub pressure_curves: PressureCurves,
    pub suggested_name: String,
    pub source_format: String,
    pub source_path: PathBuf,
    pub tips: Vec<TipMask>,
    pub icon: Option<IconImage>,
    pub default_size: f32,
    pub spacing: f32,
    pub opacity: f32,
    pub flow: f32,
    pub size_pressure: f32,
    pub opacity_pressure: f32,
    pub angle_deg: f32,
    pub follow_stroke: bool,
    pub scatter: f32,
    pub random_tip: bool,
    pub tip_scale: f32,
    pub render_mode: CustomBrushRenderMode,
    pub auxiliary_resource_path: Option<PathBuf>,
    pub compatibility_note: String,
}

#[derive(Clone, Debug)]
pub struct TipMask {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct IconImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone)]
struct RuntimeBrush {
    fixed_grain:Option<GrainDraft>,
    dual_tip:Option<Arc<TipMask>>,
    meta: CustomBrushMeta,
    tips: Vec<Arc<TipMask>>,
    icon: Option<IconImage>,
    hokusai: Option<hokusai::Brush>,
}

// Shared immutable rendered masks, interned after any static grain/dual
// transformations. Weak entries do not keep deleted brush pixels resident.
const MAX_MASK_INTERN_ENTRIES:usize=8192;
type MaskInternTable=HashMap<[u8;32],Weak<TipMask>>;
static MASK_INTERN:OnceLock<Mutex<MaskInternTable>>=OnceLock::new();
fn mask_digest(mask:&TipMask)->[u8;32]{
    let mut hash=Sha256::new();
    hash.update(b"stick-mask-v1");
    hash.update(mask.width.to_le_bytes());
    hash.update(mask.height.to_le_bytes());
    hash.update(&mask.data);
    hash.finalize().into()
}
fn intern_mask_in(table:&mut MaskInternTable,mask:TipMask)->Arc<TipMask>{
    let key=mask_digest(&mask);
    if let Some(old)=table.get(&key).and_then(Weak::upgrade){
        if old.width==mask.width&&old.height==mask.height&&old.data==mask.data{return old;}
        // A digest collision must not change the actual mask.
        return Arc::new(mask);
    }
    if table.len()>=MAX_MASK_INTERN_ENTRIES{table.retain(|_,value|value.strong_count()>0);}
    let shared=Arc::new(mask);
    if table.len()<MAX_MASK_INTERN_ENTRIES{table.insert(key,Arc::downgrade(&shared));}
    shared
}
fn intern_mask(mask:TipMask)->Arc<TipMask>{
    let table=MASK_INTERN.get_or_init(||Mutex::new(HashMap::new()));
    let mut table=table.lock().unwrap_or_else(|e|e.into_inner());
    intern_mask_in(&mut table,mask)
}

static RUNTIME: OnceLock<RwLock<HashMap<String, RuntimeBrush>>> = OnceLock::new();
// Cache generation changes while holding the runtime write lock. Readers
// cannot observe newly registered masks with an old generation.
static RUNTIME_GENERATION: AtomicU64 = AtomicU64::new(1);
fn runtime_generation()->u64{RUNTIME_GENERATION.load(Ordering::Relaxed)}
fn invalidate_runtime_textures(){RUNTIME_GENERATION.fetch_add(1,Ordering::Relaxed);}

fn runtime() -> &'static RwLock<HashMap<String, RuntimeBrush>> {
    RUNTIME.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn accepted_extensions() -> &'static [&'static str] {
    &[
        "kpp", "bundle", "myb", "gbr", "gih", "vbr", "abr",
        "sut", "sutg", "blend", "brush", "brushset", "brushlibrary", "zip",
        "afbrushes", "brushpack",
        "png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff", "tga", "gif",
        "pbm", "pgm", "ppm", "pnm", "pam",
    ]
}

pub fn brush_root() -> PathBuf {
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base).join("StickStudio").join("brushes");
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.join("brushes");
        }
    }
    PathBuf::from("brushes")
}

fn library_path() -> PathBuf {
    brush_root().join("custom_brushes.json")
}

pub fn load_saved_library() -> Vec<CustomBrushMeta> {
    let path = library_path();
    let mut list = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<CustomBrushMeta>>(&s).ok())
        .unwrap_or_default();

    let mut changed=false;
    for meta in &mut list {
        if meta.engine_version >= CUSTOM_BRUSH_ENGINE_VERSION { continue; }
        // A Studio copy is an authored normalized preset, not a fresh
        // conversion of its vendor source. Reimport would destroy its edits.
        if meta.source_format.contains(" / Studio copy"){
            meta.engine_version=CUSTOM_BRUSH_ENGINE_VERSION;
            changed=true;
            continue;
        }
        match rebuild_saved_brush(meta) {
            Ok(true) => changed=true,
            Ok(false) => {
                // Multi-brush containers that cannot be matched safely are left
                // untouched instead of guessing the wrong entry.
            }
            Err(error) => {
                let ext=Path::new(&meta.source_path).extension()
                    .and_then(|s|s.to_str()).unwrap_or("").to_ascii_lowercase();
                if ext=="kpp" {
                    // Old KPP imports could silently become a fake round brush.
                    // Disable that stale conversion until the user reimports the
                    // complete preset/resources instead of drawing incorrectly.
                    meta.disabled_reason=format!("Needs re-import: {error}");
                    meta.engine_version=CUSTOM_BRUSH_ENGINE_VERSION;
                    changed=true;
                }
            }
        }
    }
    if changed {
        let _=write_library_file(&list);
    }
    refresh_runtime(&list);
    list
}

fn write_library_file(list:&[CustomBrushMeta])->Result<(),String>{
    let root=brush_root();
    fs::create_dir_all(&root).map_err(|e|e.to_string())?;
    let data=serde_json::to_string_pretty(list).map_err(|e|e.to_string())?;
    let dst=library_path();
    let tmp=dst.with_extension("json.tmp");
    fs::write(&tmp,data).map_err(|e|e.to_string())?;
    // rename replaces an existing file; never delete the old library first.
    fs::rename(tmp,dst).map_err(|e|e.to_string())
}

fn rebuild_saved_brush(meta:&mut CustomBrushMeta)->Result<bool,String>{
    let source=PathBuf::from(&meta.source_path);
    if !source.is_file(){return Err("stored source file is missing".into())}
    let drafts=import_file(&source)?;
    let selected=if drafts.len()==1 {
        drafts.into_iter().next()
    } else {
        drafts.into_iter().find(|d|d.suggested_name.eq_ignore_ascii_case(&meta.name))
    };
    let Some(draft)=selected else {return Ok(false)};

    let dir=brush_root().join(&meta.id);
    fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
    // Do not remove previously referenced local masks before metadata
    // commits. New normalized masks are published to the immutable pool.
    let mut tip_paths=Vec::new();
    for tip in draft.tips.iter().take(MAX_TIPS) {
        let path=store_shared_mask(&brush_root(),tip)?;
        tip_paths.push(path.to_string_lossy().to_string());
    }
    if tip_paths.is_empty(){return Err("import produced no usable brush tips".into())}

    meta.grain=save_grain(draft.grain.as_ref(),&dir)?;
    meta.dual=save_dual(draft.dual.as_ref(),&dir)?;
    meta.wet_mix=draft.wet_mix.clamp(0.0,1.0);
    meta.smudge=draft.smudge.map(SmudgeSettings::normalized);
    meta.wet_color_model=draft.wet_color_model;
    meta.media=draft.media.map(MediaSettings::normalized);
    meta.primary_dynamics=draft.primary_dynamics.clone().normalized();
    meta.color_dynamics=draft.color_dynamics.clone().normalized();
    meta.tip_paths=tip_paths;
    meta.source_format=draft.source_format;
    meta.default_size=draft.default_size.clamp(1.0,2000.0);
    meta.spacing=draft.spacing.clamp(0.005,2.0);
    meta.opacity=draft.opacity.clamp(0.05,1.0);
    meta.flow=draft.flow.clamp(0.02,1.0);
    meta.size_pressure=draft.size_pressure.clamp(0.0,1.0);
    meta.opacity_pressure=draft.opacity_pressure.clamp(0.0,1.0);
    meta.pressure_curves=draft.pressure_curves.clone().normalized();
    meta.angle_deg=draft.angle_deg;
    meta.follow_stroke=draft.follow_stroke;
    meta.scatter=draft.scatter.clamp(0.0,3.0);
    meta.random_tip=draft.random_tip;
    meta.tip_scale=draft.tip_scale.clamp(0.05,8.0);
    meta.render_mode=draft.render_mode;
    meta.compatibility_note=draft.compatibility_note;
    meta.disabled_reason.clear();
    meta.engine_version=CUSTOM_BRUSH_ENGINE_VERSION;
    Ok(true)
}

/// Organization is metadata-only: no resource reload, no stroke ID changes.
#[derive(Clone)]
pub enum LibraryEdit{Favorite(bool),Group(String)}
fn normalize_group(name:&str)->Result<String,String>{
    let name=name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().count()>64||name.chars().any(char::is_control){
        return Err("Group name must be at most 64 characters and contain no control characters.".into());
    }
    Ok(name)
}
pub fn library_groups(list:&[CustomBrushMeta])->Vec<String>{
    let mut groups=std::collections::BTreeMap::new();
    for brush in list{
        if !brush.group.is_empty(){groups.entry(brush.group.to_lowercase()).or_insert_with(||brush.group.clone());}
    }
    groups.into_values().collect()
}
pub fn library_formats(list:&[CustomBrushMeta])->Vec<String>{
    list.iter().map(|b|b.source_format.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect()
}
pub fn library_matches(brush:&CustomBrushMeta,search:&str,group:Option<&str>,format:Option<&str>,favorites:bool)->bool{
    if favorites&&!brush.favorite{return false;}
    if group.is_some_and(|g|g.to_lowercase()!=brush.group.to_lowercase()){return false;}
    if format.is_some_and(|f|f!=brush.source_format){return false;}
    if search.trim().is_empty(){return true;}
    let haystack=format!("{} {} {}",brush.name,brush.group,brush.source_format).to_lowercase();
    search.split_whitespace().all(|word|haystack.contains(&word.to_lowercase()))
}
fn apply_library_edit(list:&mut [CustomBrushMeta],id:&str,edit:LibraryEdit)->Result<(),String>{
    let index=list.iter().position(|b|b.id==id).ok_or("Brush no longer exists")?;
    match edit{
        LibraryEdit::Favorite(value)=>list[index].favorite=value,
        LibraryEdit::Group(name)=>{
            let name=normalize_group(&name)?;
            let group=if name.is_empty(){name}else{
                list.iter().find(|b|b.group.to_lowercase()==name.to_lowercase())
                    .map(|b|b.group.clone()).unwrap_or(name)
            };
            list[index].group=group;
        }
    }
    Ok(())
}
pub fn organize_library(list:&mut Vec<CustomBrushMeta>,id:&str,edit:LibraryEdit)->Result<(),String>{
    let mut updated=list.clone();
    apply_library_edit(&mut updated,id,edit)?;
    if *list!=updated{
        write_library_file(&updated)?;
        *list=updated;
    }
    Ok(())
}

pub fn save_library(list: &[CustomBrushMeta]) -> Result<(), String> {
    write_library_file(list)?;
    refresh_runtime(list);
    Ok(())
}

pub fn delete_brush(id: &str) {
    let _ = fs::remove_dir_all(brush_root().join(id));
    if let Ok(mut map) = runtime().write() {
        map.remove(id);
        invalidate_runtime_textures();
    }
}

fn source_file_for_install(draft: &ImportedBrushDraft) -> &Path {
    draft.auxiliary_resource_path.as_deref()
        .filter(|path| path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("myb")))
        .unwrap_or(&draft.source_path)
}

pub fn install_draft(
    draft: &ImportedBrushDraft,
    display_name: &str,
    custom_icon: Option<&Path>,
) -> Result<CustomBrushMeta, String> {
    let clean_name = display_name.trim();
    if clean_name.is_empty() {
        return Err("Brush name cannot be empty".into());
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)
        .unwrap_or_default().as_nanos();
    let mut h = Sha256::new();
    h.update(draft.source_path.to_string_lossy().as_bytes());
    h.update(clean_name.as_bytes());
    h.update(now.to_le_bytes());
    let id = format!("{:x}", h.finalize());
    let dir = brush_root().join(&id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let source_to_store = source_file_for_install(draft);
    let ext = source_to_store.extension().and_then(|s| s.to_str()).unwrap_or("brush");
    let source_dst = dir.join(format!("source.{ext}"));
    fs::copy(source_to_store, &source_dst).map_err(|e| e.to_string())?;
    if let Some(resource)=draft.auxiliary_resource_path.as_ref() {
        if resource == source_to_store {
            if resource.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("stick-myb-import-")) {
                let _ = fs::remove_file(resource);
            }
        } else if let Some(name)=resource.file_name() {
            let resource_dst=dir.join(name);
            if resource_dst!=source_dst {
                fs::copy(resource,&resource_dst).map_err(|e|
                    format!("Couldn't save the required brush resource: {e}"))?;
            }
        }
    }

    let mut tip_paths = Vec::new();
    let tips = if draft.tips.is_empty() {
        vec![round_tip(96, 0.9)]
    } else {
        draft.tips.clone()
    };
    for tip in tips.iter().take(MAX_TIPS) {
        let path=store_shared_mask(&brush_root(),tip)?;
        tip_paths.push(path.to_string_lossy().to_string());
    }

    let icon_path = dir.join("icon.png");
    let icon = if let Some(path) = custom_icon {
        decode_brush_path(path).ok().map(icon_from_image)
    } else {
        draft.icon.clone()
    };
    if let Some(icon) = icon {
        save_icon_png(&icon, &icon_path)?;
    } else {
        save_tip_preview_png(&tips[0], &icon_path)?;
    }

    let meta = CustomBrushMeta {
        group:if draft.source_format.contains("Procreate keyed") && draft.source_path.extension().and_then(|e|e.to_str()).is_some_and(|e|e.eq_ignore_ascii_case("brushlibrary")){
            draft.suggested_name.split_once(" / ").and_then(|(group,_)|normalize_group(group).ok()).unwrap_or_default()
        }else{String::new()},
        favorite:false,
        primary_dynamics:draft.primary_dynamics.clone().normalized(),
        color_dynamics:draft.color_dynamics.clone().normalized(),
        wet_mix:draft.wet_mix.clamp(0.0,1.0),smudge:draft.smudge.map(SmudgeSettings::normalized),wet_color_model:draft.wet_color_model,media:draft.media.map(MediaSettings::normalized),
        dual:save_dual(draft.dual.as_ref(),&dir)?,
        grain:save_grain(draft.grain.as_ref(),&dir)?,
        pressure_curves:draft.pressure_curves.clone().normalized(),
        id,
        name: clean_name.to_owned(),
        source_format: draft.source_format.clone(),
        source_path: source_dst.to_string_lossy().to_string(),
        icon_path: icon_path.to_string_lossy().to_string(),
        tip_paths,
        default_size: draft.default_size.clamp(1.0,2000.0),
        spacing: draft.spacing.clamp(0.02, 2.0),
        opacity: draft.opacity.clamp(0.05, 1.0),
        flow: draft.flow.clamp(0.02, 1.0),
        size_pressure: draft.size_pressure.clamp(0.0, 1.0),
        opacity_pressure: draft.opacity_pressure.clamp(0.0, 1.0),
        angle_deg: draft.angle_deg,
        follow_stroke: draft.follow_stroke,
        scatter: draft.scatter.clamp(0.0, 3.0),
        random_tip: draft.random_tip,
        tip_scale: draft.tip_scale.clamp(0.05, 8.0),
        render_mode: draft.render_mode,
        engine_version: CUSTOM_BRUSH_ENGINE_VERSION,
        disabled_reason: String::new(),
        compatibility_note: draft.compatibility_note.clone(),
    };
    register_meta(&meta);
    Ok(meta)
}

fn register_meta(meta: &CustomBrushMeta) {
    let mut tips: Vec<_> = meta.tip_paths.iter().take(MAX_TIPS).filter_map(|p| load_tip(Path::new(p))).collect();
    let fixed_grain=meta.grain.as_ref().and_then(|g|load_tip(Path::new(&g.path))
        .and_then(|mask|grain_from_meta(mask,g))).and_then(|grain|prepare_grain(grain,&mut tips));
    let mut dual_tip=None;
    if let Some(d)=meta.dual.as_ref(){
        if let Some(mask)=load_tip(Path::new(&d.path)){
            if d.independent{dual_tip=Some(mask);}
            else{for tip in &mut tips{apply_dual(tip,&mask,d.scale,d.angle_deg,d.strength,&d.source_mode);}}
        }
    }
    let icon = load_icon(Path::new(&meta.icon_path));
    let is_myb = Path::new(&meta.source_path).extension().and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("myb"));
    let hokusai = if is_myb {
        crate::hokusai_engine::load_brush(Path::new(&meta.source_path)).ok()
    } else { None };
    if let Ok(mut map) = runtime().write() {
        let mut meta=meta.clone();
        meta.pressure_curves=meta.pressure_curves.normalized();
        meta.primary_dynamics=meta.primary_dynamics.normalized();
        meta.color_dynamics=meta.color_dynamics.normalized();
        let tips=tips.into_iter().map(intern_mask).collect();
        let dual_tip=dual_tip.map(intern_mask);
        map.insert(meta.id.clone(), RuntimeBrush { fixed_grain,dual_tip,meta, tips, icon, hokusai });
        invalidate_runtime_textures();
    }
}

fn refresh_runtime(list: &[CustomBrushMeta]) {
    if let Ok(mut map) = runtime().write() {
        map.clear();
        invalidate_runtime_textures();
    }
    for meta in list {
        register_meta(meta);
    }
}

/// Lightweight sampling model for imported brushes: use the original tip
/// diameter/spacing to capture fine curves without increasing coarse-brush
/// pointer samples. This is deterministic and needs no external ML runtime.
pub fn recommended_sample_spacing(meta:&CustomBrushMeta, width:f32, zoom:f32)->f32 {
    let normal=(1.5/zoom.max(1.0)).max(0.25);
    if !width.is_finite() || !meta.spacing.is_finite() || !meta.tip_scale.is_finite() {return normal;}
    let dab_gap=width.max(0.25)*meta.spacing.clamp(0.02,1.0)*meta.tip_scale.clamp(0.1,4.0);
    let desired=(dab_gap*0.75).max(0.25);
    normal.min(desired)
}

pub fn stroke_custom_id(stroke: &Stroke) -> Option<&str> {
    let rest = stroke.brush_texture_id.as_deref()?.strip_prefix("custom:")?;
    Some(rest.split(":").next().unwrap_or(rest))
}

static NEXT_STROKE_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Give each imported-brush stroke a stable cache identity in the project file.
pub fn stroke_reference(id: &str) -> String {
    let mut random = [0u8; 8];
    let token = if getrandom::getrandom(&mut random).is_ok() {
        u64::from_le_bytes(random)
    } else {
        NEXT_STROKE_TOKEN.fetch_add(1, Ordering::Relaxed)
    };
    format!("custom:{id}:{token:016x}")
}

pub fn stroke_cache_token(stroke: &Stroke) -> String {
    if let Some(rest) = stroke.brush_texture_id.as_deref().and_then(|v| v.strip_prefix("custom:")) {
        if let Some((_, token)) = rest.split_once(":") {
            return token.to_owned();
        }
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    stroke.base_width.to_bits().hash(&mut hasher);
    stroke.opacity.to_bits().hash(&mut hasher);
    for point in &stroke.points {
        point.x.to_bits().hash(&mut hasher);
        point.y.to_bits().hash(&mut hasher);
        point.pressure.to_bits().hash(&mut hasher);
    }
    format!("legacy-{:016x}", hasher.finish())
}

// Bound resident RGBA payload for imported tip and icon textures across
// brushes and selected colors. This is not a total VRAM or process-memory limit.
const MAX_TIP_TEXTURE_BYTES:u64=64*1024*1024;
const MAX_TIP_TEXTURE_ENTRIES:usize=256;

#[derive(Clone,Default)]
struct TipTextureCacheOrder{
    generation:u64,
    entries:Vec<(egui::Id,u64)>,
}
impl TipTextureCacheOrder{
    fn touch(&mut self,generation:u64,key:egui::Id,bytes:u64)->Vec<egui::Id>{
        let mut evicted=Vec::new();
        if self.generation!=generation{
            evicted.extend(self.entries.drain(..).map(|(id,_)|id));
            self.generation=generation;
        }
        self.entries.retain(|(id,_)|*id!=key);
        self.entries.push((key,bytes));
        let mut total=self.entries.iter().fold(0u64,|n,(_,size)|n.saturating_add(*size));
        while self.entries.len()>1&&(self.entries.len()>MAX_TIP_TEXTURE_ENTRIES||total>MAX_TIP_TEXTURE_BYTES){
            let (old,size)=self.entries.remove(0);
            total=total.saturating_sub(size);
            evicted.push(old);
        }
        evicted
    }
}
fn cached_tip_texture(
    ctx:&egui::Context,generation:u64,key:egui::Id,bytes:u64,
    create:impl FnOnce()->egui::TextureHandle,
)->egui::TextureHandle{
    let order_key=egui::Id::new("stick_custom_tip_texture_lru_v1");
    let cached=ctx.data_mut(|data|{
        let mut order=data.get_temp::<TipTextureCacheOrder>(order_key).unwrap_or_default();
        for old in order.touch(generation,key,bytes){data.remove::<egui::TextureHandle>(old);}
        data.insert_temp(order_key,order);
        data.get_temp::<egui::TextureHandle>(key)
    });
    cached.unwrap_or_else(||{
        let handle=create();
        ctx.data_mut(|data|data.insert_temp(key,handle.clone()));
        handle
    })
}

pub fn draw_icon(painter: &egui::Painter, rect: egui::Rect, id: &str) -> bool {
    let Ok(map) = runtime().read() else { return false };
    let Some(brush) = map.get(id) else { return false };
    let Some(icon) = brush.icon.as_ref() else { return false };
    let ctx = painter.ctx();
    let generation=runtime_generation();
    let key=egui::Id::new(("stick_custom_brush_icon",generation,id));
    let tex=cached_tip_texture(ctx,generation,key,u64::from(icon.width)*u64::from(icon.height)*4,||{
        let pixels = icon.rgba.chunks_exact(4)
            .map(|p| egui::Color32::from_rgba_unmultiplied(p[0],p[1],p[2],p[3]))
            .collect();
        ctx.load_texture(
            format!("custom brush icon {id}"),
            egui::ColorImage { size:[icon.width as usize,icon.height as usize], pixels },
            egui::TextureOptions::LINEAR,
        )
    });
    painter.image(tex.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0,1.0)), egui::Color32::WHITE);
    true
}


// Bounded shared raster path for variable-color strokes. Rendering in one
// ordered surface avoids changing the order of differently colored dabs.
// Use full project-pixel resolution whenever it fits. Large dry strokes
// may use a coarser bounded raster, without dropping texture or HSV dynamics.
fn dynamic_raster_dimensions(width:u32,height:u32,stamps:&[Stamp])->Option<(u32,u32,u32)>{
    if width==0||height==0{return None;}
    for step in [1u32,2,4,8,16]{
        let w=width.div_ceil(step);let h=height.div_ceil(step);
        if w>4096||h>4096||u64::from(w)*u64::from(h)>MAX_WET_PIXELS{continue;}
        let scale=step as f32;
        let work=stamps.iter().fold(0u64,|total,s|{
            let rx=(s.along[0].abs()+s.across[0].abs())/scale;
            let ry=(s.along[1].abs()+s.across[1].abs())/scale;
            total.saturating_add(((2.0*rx+2.0).ceil() as u64).saturating_mul((2.0*ry+2.0).ceil() as u64))
        });
        if work<=MAX_WET_WORK{return Some((w,h,step));}
    }
    None
}
fn dynamic_raster_transform(x:i32,y:i32,step:u32)->Transform{
    Transform::from_scale(step as f32,step as f32)
        .post_concat(Transform::from_translate(x as f32,y as f32))
}
fn dynamic_color_raster(stroke:&Stroke,brush:&RuntimeBrush,rgba:[u8;4])->Option<(Pixmap,i32,i32,u32)>{
    if stroke.points.is_empty()||stroke.points.len()>20_000{return None;}
    if !stroke.base_width.is_finite()||!(0.25..=2000.0).contains(&stroke.base_width)||
        stroke.points.iter().any(|p|!p.x.is_finite()||!p.y.is_finite()||!p.pressure.is_finite()||p.x.abs()>1e6||p.y.abs()>1e6){return None;}
    let mut stamps=Vec::new();emit_all_stamps(stroke,brush,Some(8000),|s|stamps.push(s));
    if stamps.is_empty(){return None;}
    let (mut x0,mut y0,mut x1,mut y1)=(f32::INFINITY,f32::INFINITY,f32::NEG_INFINITY,f32::NEG_INFINITY);
    for s in &stamps{
        let rx=s.along[0].abs()+s.across[0].abs();let ry=s.along[1].abs()+s.across[1].abs();
        if !rx.is_finite()||!ry.is_finite()||s.center.iter().any(|v|!v.is_finite()){return None;}
        x0=x0.min(s.center[0]-rx);y0=y0.min(s.center[1]-ry);x1=x1.max(s.center[0]+rx);y1=y1.max(s.center[1]+ry);
    }
    let (x,y)=((x0-1.0).floor() as i32,(y0-1.0).floor() as i32);
    let (width,height)=(((x1+1.0).ceil()-x as f32) as u32,((y1+1.0).ceil()-y as f32) as u32);
    let (w,h,step)=dynamic_raster_dimensions(width,height,&stamps)?;
    let scale=step as f32;
    let mut pix=Pixmap::new(w,h)?;
    let seed=hash_id(&stroke_cache_token(stroke));
    for (ordinal,s) in stamps.into_iter().enumerate(){
        let rgb=brush.meta.color_dynamics.rgb([rgba[0],rgba[1],rgba[2]],seed,ordinal as u32).map(|v|v as f32/255.0);
        let alpha=rgba[3] as f32/255.0*s.flow;
        let depth=grain_stamp_depth(brush.fixed_grain.as_ref(),s.pressure,seed,ordinal as u32);
        let (cx,cy)=((s.center[0]-x as f32)/scale,(s.center[1]-y as f32)/scale);
        let [ax,ay]=s.along.map(|v|v/scale);let [bx,by]=s.across.map(|v|v/scale);
        let det=ax*by-ay*bx;
        if !det.is_finite()||det.abs()<1e-6{continue;}
        let rx=ax.abs()+bx.abs();let ry=ay.abs()+by.abs();
        let left=(cx-rx).floor().clamp(0.0,w as f32) as u32;let right=(cx+rx).ceil().clamp(0.0,w as f32) as u32;
        let top=(cy-ry).floor().clamp(0.0,h as f32) as u32;let bottom=(cy+ry).ceil().clamp(0.0,h as f32) as u32;
        let tip=if s.is_dual{brush.dual_tip.as_ref()?}else{brush.tips.get(s.tip_index)?};
        if !grain_mask_valid(tip){continue;}
        for py in top..bottom{for px in left..right{
            let dx=px as f32+0.5-cx;let dy=py as f32+0.5-cy;
            let u=(dx*by-dy*bx)/det;let v=(ax*dy-ay*dx)/det;
            if u.abs()>1.0||v.abs()>1.0{continue;}
            let cov=sample_mask(tip,(u+1.0)*0.5*tip.width as f32-0.5,(v+1.0)*0.5*tip.height as f32-0.5);
            let coverage=stamp_grain_coverage(brush.fixed_grain.as_ref(),tip,s.is_dual,
                [x as f32+(px as f32+0.5)*scale,y as f32+(py as f32+0.5)*scale],[u,v],depth,cov);
            let a=(alpha*coverage).clamp(0.0,1.0);if a<=0.0{continue;}
            let i=(py as usize*w as usize+px as usize)*4;
            over_pixel(&mut pix.data_mut()[i..i+4],rgb,a);
        }}
    }
    Some((pix,x,y,step))
}
fn dynamic_color_preview(painter:&egui::Painter,stroke:&Stroke,brush:&RuntimeBrush,rgba:[u8;4],
    to_screen:&impl Fn(f32,f32)->egui::Pos2)->bool{
    // A single bounded texture slot per stroke; replace rather than accumulating
    // a new texture on every pointer sample.
    let key=egui::Id::new(("stick_color_dynamics",stroke_custom_id(stroke),stroke_cache_token(stroke)));
    let mut hash=std::collections::hash_map::DefaultHasher::new();
    runtime_generation().hash(&mut hash);
    rgba.hash(&mut hash);stroke.base_width.to_bits().hash(&mut hash);
    for p in &stroke.points{p.x.to_bits().hash(&mut hash);p.y.to_bits().hash(&mut hash);p.pressure.to_bits().hash(&mut hash);
        if let Some(pose)=p.pen{for v in [pose.tilt_x,pose.tilt_y,pose.rotation,pose.speed_px_s]{v.map(f32::to_bits).hash(&mut hash);}}}
    let signature=hash.finish();
    let ctx=painter.ctx();
    type Cache=(u64,egui::TextureHandle,i32,i32,u32,u32,u32);
    let cached=ctx.data(|d|d.get_temp::<Cache>(key));
    let (texture,x,y,w,h,step)=if let Some((sig,tex,x,y,w,h,step))=cached.as_ref().filter(|c|c.0==signature){
        let _=sig;(tex.clone(),*x,*y,*w,*h,*step)
    }else{
        let Some((pix,x,y,step))=dynamic_color_raster(stroke,brush,rgba) else{return false;};
        let (w,h)=(pix.width(),pix.height());
        let pixels=pix.pixels().iter().map(|p|{let c=p.demultiply();egui::Color32::from_rgba_unmultiplied(c.red(),c.green(),c.blue(),c.alpha())}).collect();
        let image=egui::ColorImage{size:[w as usize,h as usize],pixels};
        let tex=if let Some((_,mut tex,..))=cached{tex.set(image,egui::TextureOptions::LINEAR);tex}
            else{ctx.load_texture("variable color brush",image,egui::TextureOptions::LINEAR)};
        ctx.data_mut(|d|d.insert_temp(key,(signature,tex.clone(),x,y,w,h,step)));
        (tex,x,y,w,h,step)
    };
    // Bounded LRU for generated raster preview textures. The handle in the
    // current mesh is kept alive by the local texture until submission.
    let order_id=egui::Id::new("stick_dynamic_raster_lru");
    ctx.data_mut(|data|{
        let mut entries=data.get_temp::<Vec<(egui::Id,u64)>>(order_id).unwrap_or_default();
        entries.retain(|(id,_)|*id!=key);
        entries.push((key,u64::from(w)*u64::from(h)*4));
        while entries.len()>1 && (entries.len()>12 || entries.iter().map(|(_,n)|*n).sum::<u64>()>32*1024*1024){
            let (old,_)=entries.remove(0);data.remove::<Cache>(old);
        }
        data.insert_temp(order_id,entries);
    });
    let mut mesh=egui::Mesh::with_texture(texture.id());
    let (x,y)=(x as f32,y as f32);let (r,b)=(x+w as f32*step as f32,y+h as f32*step as f32);
    for (px,py,u,v) in [(x,y,0.,0.),(r,y,1.,0.),(r,b,1.,1.),(x,b,0.,1.)]{
        mesh.vertices.push(egui::epaint::Vertex{pos:to_screen(px,py),uv:egui::pos2(u,v),color:egui::Color32::WHITE});
    }
    mesh.indices.extend([0,1,2,0,2,3]);painter.add(egui::Shape::mesh(mesh));true
}

pub fn preview(
    painter: &egui::Painter,
    stroke: &Stroke,
    rgba: [u8;4],
    to_screen: impl Fn(f32,f32)->egui::Pos2,
) -> bool {
    let Some(id)=stroke_custom_id(stroke) else { return false };
    let Ok(map)=runtime().read() else { return false };
    let Some(brush)=map.get(id) else { return false };
    if !brush.meta.disabled_reason.is_empty() { return true; }
    let generation=runtime_generation();
    if let Some(hokusai) = brush.hokusai.as_ref() {
        let cache_id = format!("{generation}:{id}:{}",stroke_cache_token(stroke));
        if crate::hokusai_engine::preview(painter, stroke, rgba, &to_screen, hokusai, &cache_id) {
            return true;
        }
    }
    if brush.tips.is_empty() { return true; }
    let independent_dual=brush.meta.dual.as_ref().is_some_and(|d|d.independent);
    if (brush.meta.color_dynamics.active()||brush.fixed_grain.is_some()) && dynamic_color_preview(painter,stroke,brush,rgba,&to_screen){return true;}

    let ctx=painter.ctx();
    let mut meshes=Vec::with_capacity(brush.tips.len());
    for (i,tip) in brush.tips.iter().enumerate() {
        // Match built-in texture brushes: cache the actual selected RGB in the
        // alpha mask, rather than multiplying a white texture by a colored
        // translucent vertex in the preview shader.
        let key=egui::Id::new(("stick_custom_brush_tip_rgb",generation,id,i,rgba[0],rgba[1],rgba[2]));
        let tex=cached_tip_texture(ctx,generation,key,u64::from(tip.width)*u64::from(tip.height)*4,||{
            let pixels=tip.data.iter()
                .map(|&a|egui::Color32::from_rgba_unmultiplied(rgba[0],rgba[1],rgba[2],a))
                .collect();
            ctx.load_texture(
                format!("custom brush tip {id}:{i}"),
                egui::ColorImage{size:[tip.width as usize,tip.height as usize],pixels},
                egui::TextureOptions::LINEAR,
            )
        });
        meshes.push(egui::Mesh::with_texture(tex.id()));
    }

    let mut dual_mesh=if independent_dual{
        brush.dual_tip.as_ref().map(|tip|{
            let key=egui::Id::new(("stick_custom_dual_tip_rgb",generation,id,rgba[0],rgba[1],rgba[2]));
            let tex=cached_tip_texture(ctx,generation,key,u64::from(tip.width)*u64::from(tip.height)*4,||{
                let pixels=tip.data.iter().map(|&a|egui::Color32::from_rgba_unmultiplied(rgba[0],rgba[1],rgba[2],a)).collect();
                ctx.load_texture(format!("custom dual brush tip {id}"),
                    egui::ColorImage{size:[tip.width as usize,tip.height as usize],pixels},egui::TextureOptions::LINEAR)
            });
            egui::Mesh::with_texture(tex.id())
        })
    }else{None};
    emit_stamps(stroke,brush,Some(8_000),|stamp|{
        let mesh=&mut meshes[stamp.tip_index];
        let start=mesh.vertices.len() as u32;
        let alpha=(rgba[3] as f32*stamp.flow).round().clamp(0.0,255.0) as u8;
        let color=egui::Color32::from_white_alpha(alpha);
        for (u,v) in [(0.,0.),(1.,0.),(1.,1.),(0.,1.)] {
            let [x,y]=stamp.corner(u,v);
            mesh.vertices.push(egui::epaint::Vertex{
                pos:to_screen(x,y),uv:egui::pos2(u,v),color,
            });
        }
        mesh.indices.extend([start,start+1,start+2,start,start+2,start+3]);
    });
    if let Some(mesh)=dual_mesh.as_mut(){
        emit_dual_stamps(stroke,brush,Some(8_000),|stamp|{
            let start=mesh.vertices.len() as u32;
            let alpha=(rgba[3] as f32*stamp.flow).round().clamp(0.0,255.0) as u8;
            let color=egui::Color32::from_white_alpha(alpha);
            for (u,v) in [(0.,0.),(1.,0.),(1.,1.),(0.,1.)]{
                let [x,y]=stamp.corner(u,v);
                mesh.vertices.push(egui::epaint::Vertex{pos:to_screen(x,y),uv:egui::pos2(u,v),color});
            }
            mesh.indices.extend([start,start+1,start+2,start,start+2,start+3]);
        });
    }
    drop(map);
    for mesh in meshes {
        if !mesh.indices.is_empty() {
            painter.add(egui::Shape::mesh(mesh));
        }
    }
    if let Some(mesh)=dual_mesh{if !mesh.indices.is_empty(){painter.add(egui::Shape::mesh(mesh));}}
    true
}

pub fn export(
    target:&mut Pixmap,
    stroke:&Stroke,
    alpha:u8,
    transform:Transform,
)->bool {
    let Some(id)=stroke_custom_id(stroke) else {return false};
    let Ok(map)=runtime().read() else {return false};
    let Some(brush)=map.get(id) else {return false};
    if !brush.meta.disabled_reason.is_empty(){return true;}
    if let Some(hokusai) = brush.hokusai.as_ref() {
        if crate::hokusai_engine::export(target, stroke, alpha, transform, hokusai) {
            return true;
        }
    }
    if brush.tips.is_empty(){return true;}
    let independent_dual=brush.meta.dual.as_ref().is_some_and(|d|d.independent);
    if let Some((pix,x,y,step))=(brush.meta.color_dynamics.active()||brush.fixed_grain.is_some()).then(||dynamic_color_raster(stroke,brush,[stroke.color[0],stroke.color[1],stroke.color[2],alpha])).flatten(){
        target.draw_pixmap(0,0,pix.as_ref(),&PixmapPaint{quality:FilterQuality::Bilinear,..Default::default()},
            dynamic_raster_transform(x,y,step).post_concat(transform),None);
        return true;
    }

    let mut pixmaps=Vec::with_capacity(brush.tips.len());
    for tip in &brush.tips {
        let mut pm=Pixmap::new(tip.width,tip.height).unwrap();
        for (px,&a) in pm.data_mut().chunks_exact_mut(4).zip(&tip.data) {
            px[0]=((stroke.color[0] as u16*a as u16+127)/255) as u8;
            px[1]=((stroke.color[1] as u16*a as u16+127)/255) as u8;
            px[2]=((stroke.color[2] as u16*a as u16+127)/255) as u8;
            px[3]=a;
        }
        pixmaps.push(pm);
    }
    let dual_pixmap=if independent_dual{
        brush.dual_tip.as_ref().and_then(|tip|{
            let mut pm=Pixmap::new(tip.width,tip.height)?;
            for (px,&a) in pm.data_mut().chunks_exact_mut(4).zip(&tip.data){
                px[0]=((stroke.color[0] as u16*a as u16+127)/255) as u8;
                px[1]=((stroke.color[1] as u16*a as u16+127)/255) as u8;
                px[2]=((stroke.color[2] as u16*a as u16+127)/255) as u8;
                px[3]=a;
            }
            Some(pm)
        })
    }else{None};
    emit_stamps(stroke,brush,None,|stamp|{
        let tip=&pixmaps[stamp.tip_index];
        let origin=stamp.corner(0.,0.);
        let kx=2.0/tip.width() as f32;
        let ky=2.0/tip.height() as f32;
        let position=Transform::from_row(
            stamp.along[0]*kx,stamp.along[1]*kx,
            stamp.across[0]*ky,stamp.across[1]*ky,
            origin[0],origin[1],
        ).post_concat(transform);
        let paint=PixmapPaint{
            opacity:(alpha as f32*stamp.flow).round()/255.0,
            quality:FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        target.draw_pixmap(0,0,tip.as_ref(),&paint,position,None);
    });
    if let Some(dual_tip)=dual_pixmap.as_ref(){
        emit_dual_stamps(stroke,brush,None,|stamp|{
            let origin=stamp.corner(0.0,0.0);
            let kx=2.0/dual_tip.width() as f32;let ky=2.0/dual_tip.height() as f32;
            let position=Transform::from_row(stamp.along[0]*kx,stamp.along[1]*kx,
                stamp.across[0]*ky,stamp.across[1]*ky,origin[0],origin[1]).post_concat(transform);
            let paint=PixmapPaint{opacity:(alpha as f32*stamp.flow).round()/255.0,
                quality:FilterQuality::Bilinear,..PixmapPaint::default()};
            target.draw_pixmap(0,0,dual_tip.as_ref(),&paint,position,None);
        });
    }
    true
}

#[derive(Clone,Copy,PartialEq)]
struct Stamp {
    center:[f32;2],
    along:[f32;2],
    across:[f32;2],
    flow:f32,
    pressure:f32,
    tip_index:usize,
    is_dual:bool,
}
impl Stamp {
    fn corner(self,u:f32,v:f32)->[f32;2]{
        let (u,v)=(2.0*u-1.0,2.0*v-1.0);
        [
            self.center[0]+self.along[0]*u+self.across[0]*v,
            self.center[1]+self.along[1]*u+self.across[1]*v,
        ]
    }
}

fn emit_stamps(stroke:&Stroke,brush:&RuntimeBrush,live_budget:Option<usize>,mut emit:impl FnMut(Stamp)){
    let dynamics=brush.meta.primary_dynamics.clone().normalized();
    if dynamics!=PrimaryDynamics::default(){
        emit_primary_dynamic_stamps(stroke,brush,&dynamics,live_budget,emit);
        return;
    }
    // Vendor spacing is stored as a fraction of the brush DIAMETER while the
    // shared sampler expects a fraction of RADIUS. Preserve that distinction:
    // Krita spacing=0.1 must become 0.2 radius, not 2.0.
    if brush.tips.is_empty() || !stroke.base_width.is_finite() || stroke.base_width<=0.0 {return;}
    let spacing=match brush.meta.render_mode {
        // Imported continuous engines need overlap, but allowing vendor
        // spacing to approach zero creates thousands of redundant dabs and
        // makes the pointer feel heavy. Preserve the vendor's real spacing
        // whenever possible; only clamp pathological values for interactivity.
        CustomBrushRenderMode::Continuous => brush.meta.spacing.clamp(0.04,0.35),
        CustomBrushRenderMode::Stamp => brush.meta.spacing,
    };
    let ratio=(spacing*2.0*brush.meta.tip_scale).clamp(0.01,2.0);
    let mut ordinal=0u32;
    let mut paint_one=|dab:crate::brush_engine::BrushDab,dir:[f32;2]|{
        emit(basic_stamp(stroke,brush,dab,dir,ordinal));
        ordinal=ordinal.wrapping_add(1);
    };
    if let Some(max_dabs)=live_budget {
        visit_pressure_dabs_spaced_dense_bounded(
            &stroke.points,stroke.base_width,ratio,max_dabs,&mut paint_one);
    } else {
        visit_pressure_dabs_spaced_dense(
            &stroke.points,stroke.base_width,ratio,&mut paint_one);
    }
}

fn basic_stamp(stroke:&Stroke,brush:&RuntimeBrush,dab:crate::brush_engine::BrushDab,[dx,dy]:[f32;2],ordinal:u32)->Stamp{
        let p=(2.0*dab.radius/stroke.base_width.max(0.001)).clamp(0.0,1.5);
        let (size_p,opacity_p)=brush.meta.pressure_curves.response(p);
        let size_factor=(1.0-brush.meta.size_pressure)+brush.meta.size_pressure*size_p;
        let r=(stroke.base_width*0.5*size_factor*brush.meta.tip_scale).max(0.25);
        let flow=brush.meta.flow*((1.0-brush.meta.opacity_pressure)+brush.meta.opacity_pressure*opacity_p)
            .clamp(0.02,1.5);
        let jitter=unit_noise(ordinal.wrapping_add(hash_id(&brush.meta.id)));
        let mut cx=dab.x;
        let mut cy=dab.y;
        if brush.meta.scatter>0.0 {
            let offset=(jitter-0.5)*2.0*brush.meta.scatter*stroke.base_width;
            cx+=-dy*offset;
            cy+=dx*offset;
        }
        let base_angle=brush.meta.angle_deg.to_radians();
        let angle=if brush.meta.follow_stroke {dy.atan2(dx)+base_angle}else{base_angle};
        let (sin,cos)=angle.sin_cos();
        let idx=if brush.meta.random_tip {
            (unit_noise(ordinal.wrapping_mul(1103515245).wrapping_add(12345))*brush.tips.len() as f32)
                .floor() as usize % brush.tips.len()
        } else {
            ordinal as usize%brush.tips.len()
        };
        let tip=&brush.tips[idx];
        let max_side=tip.width.max(tip.height).max(1) as f32;
        let hw=r*tip.width as f32/max_side;
        let hh=r*tip.height as f32/max_side;
        Stamp{
            center:[cx,cy],
            along:[cos*hw,sin*hw],
            across:[-sin*hh,cos*hh],
            flow,
            pressure:curve_value(&brush.meta.pressure_curves.overall,p).clamp(0.0,1.0),
            tip_index:idx,
            is_dual:false,
        }
}

fn smooth_direction(previous:f32,target:f32,travel:f64,length:f32)->f32{
    if length<=0.0{return target;}
    let delta=(target-previous+std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)-std::f32::consts::PI;
    let weight=1.0-(-travel.max(0.0)/f64::from(length)).exp() as f32;
    previous+delta*weight
}
const MAX_PRIMARY_EXPORT_STAMPS:usize=64_000;
fn emit_primary_dynamic_stamps(stroke:&Stroke,brush:&RuntimeBrush,d:&PrimaryDynamics,
    live_budget:Option<usize>,mut emit:impl FnMut(Stamp)){
    if brush.tips.is_empty()||!stroke.base_width.is_finite()||stroke.base_width<=0.0{return;}
    let spacing=match brush.meta.render_mode{
        CustomBrushRenderMode::Continuous=>brush.meta.spacing.clamp(0.04,0.35),
        CustomBrushRenderMode::Stamp=>brush.meta.spacing,
    };
    let ratio=(spacing*2.0*brush.meta.tip_scale).clamp(0.01,2.0);
    let budget=live_budget.unwrap_or(MAX_PRIMARY_EXPORT_STAMPS).min(MAX_PRIMARY_EXPORT_STAMPS);
    if budget==0{return;}
    let copies=(d.scatter_count as usize).min((budget/2).max(1));
    let centers=(budget/copies).max(2);
    let seed=hash_id(&stroke_cache_token(stroke)).wrapping_add(hash_id(&brush.meta.id));
    let mut state=DynamicStampState::default();
    visit_pressure_dabs_with_pose(&stroke.points,stroke.base_width,ratio,centers,|dab,dir,distance,pose|{
        state.paint(stroke,brush,d,budget,copies,seed,(dab,dir,distance,pose),&mut emit);
    });
}

#[derive(Clone,Copy,Default)]
struct DynamicStampState{
    ordinal:u32,emitted:usize,initial:Option<f32>,filtered:Option<f32>,previous_distance:f64,
}
impl DynamicStampState{
    fn paint(&mut self,stroke:&Stroke,brush:&RuntimeBrush,d:&PrimaryDynamics,budget:usize,copies:usize,
        seed:u32,(dab,[dx,dy],distance,pose):crate::brush_engine::DenseSample,mut emit:impl FnMut(Stamp)){
        let pose=pose.and_then(crate::project::PenPose::normalized);
        let tilt=pose.and_then(crate::project::PenPose::tilt_fraction).unwrap_or(0.0);
        let barrel=if d.barrel_rotation{pose.and_then(|p|p.rotation).unwrap_or(0.0).to_radians()}else{0.0};
        let direction=dy.atan2(dx);
        let first=*self.initial.get_or_insert(direction);
        let filtered_direction=self.filtered.map_or(direction,|angle|smooth_direction(angle,direction,distance-self.previous_distance,d.direction_smoothing));
        self.filtered=Some(filtered_direction);self.previous_distance=distance;
        let path_orientation=if d.initial_direction{first}else if brush.meta.follow_stroke{filtered_direction}else{0.0};
        let orientation=if d.tilt_direction{
            pose.and_then(crate::project::PenPose::tilt_azimuth).unwrap_or(path_orientation)
        }else{path_orientation};
        let (fade_size,fade_flow)=d.fade_factors(distance);
        let (velocity_size,velocity_flow)=d.velocity_factors(pose.and_then(|p|p.speed_px_s));
        let p=(2.0*dab.radius/stroke.base_width.max(0.001)).clamp(0.0,1.5);
        let (size_p,opacity_p)=brush.meta.pressure_curves.response(p);
        let r=(stroke.base_width*0.5*((1.0-brush.meta.size_pressure)+brush.meta.size_pressure*size_p)*brush.meta.tip_scale).max(0.25);
        let opacity_response=((1.0-brush.meta.opacity_pressure)+brush.meta.opacity_pressure*opacity_p).clamp(0.02,1.5);
        let overall_pressure=curve_value(&brush.meta.pressure_curves.overall,p).clamp(0.0,1.0);
        for copy in 0..d.count(p,seed,self.ordinal).min(copies as u32){
            if self.emitted>=budget{return;}
            let salt=seed.wrapping_add(self.ordinal.wrapping_mul(0x9e3779b9)).wrapping_add(copy.wrapping_mul(0x85ebca6b));
            let noise=|offset:u32|unit_noise(salt.wrapping_add(offset));
            let mut x=dab.x;let mut y=dab.y;
            let spread=brush.meta.scatter.clamp(0.0,3.0)*stroke.base_width*if d.scatter_pressure{p.clamp(0.0,1.0)}else{1.0};
            if spread>0.0{
                if d.scatter_both_axes{
                    let theta=noise(17)*std::f32::consts::TAU;
                    let distance=noise(29).sqrt()*spread;
                    x+=theta.cos()*distance;y+=theta.sin()*distance;
                }else{
                    let offset=(noise(41)*2.0-1.0)*spread;
                    x-=dy*offset;y+=dx*offset;
                }
            }
            let angle=brush.meta.angle_deg.to_radians()+orientation+barrel;
            let (sin,cos)=(angle+((noise(31)*2.0-1.0)*d.angle_jitter).to_radians()).sin_cos();
            let size=(r*fade_size*velocity_size*(1.0+d.tilt_size*tilt)*(1.0+(noise(67)*2.0-1.0)*d.size_jitter)).max(0.25);
            let idx=if brush.meta.random_tip{
                (noise(97)*brush.tips.len() as f32).floor() as usize%brush.tips.len()
            }else{self.emitted%brush.tips.len()};
            let tip=&brush.tips[idx];let max_side=tip.width.max(tip.height).max(1) as f32;
            let hw=size*tip.width as f32/max_side*if d.flip_x&&noise(79)<0.5{-1.0}else{1.0};
            let hh=size*tip.height as f32/max_side*d.roundness_factor(overall_pressure,noise(101))*(1.0-0.9*d.tilt_roundness*tilt)*
                if d.flip_y&&noise(83)<0.5{-1.0}else{1.0};
            let flow=brush.meta.flow*fade_flow*velocity_flow*d.transfer_factor(opacity_response,overall_pressure,noise(103),noise(107));
            emit(Stamp{center:[x,y],along:[cos*hw,sin*hw],across:[-sin*hh,cos*hh],flow,pressure:overall_pressure,tip_index:idx,is_dual:false});
            self.emitted+=1;
        }
        self.ordinal=self.ordinal.wrapping_add(1);
    }
}

fn dual_stamp_count(dual:&DualMeta,pressure:f32,seed:u32,ordinal:u32)->u32{
    let max_count=dual.scatter_count.clamp(1,16) as u32;
    let pressure=if pressure.is_finite(){pressure.clamp(0.0,1.0)}else{1.0};
    let pressure_count=if dual.count_pressure{
        1+((max_count-1) as f32*pressure).round() as u32
    }else{max_count};
    let noise=unit_noise(seed.wrapping_add(ordinal.wrapping_mul(0x27d4eb2d)).wrapping_add(53));
    let reduction=((pressure_count.saturating_sub(1)) as f32*
        dual.count_jitter.clamp(0.0,1.0)*noise).round() as u32;
    pressure_count.saturating_sub(reduction).max(1)
}
fn dual_spacing_ratio(brush:&RuntimeBrush,dual:&DualMeta)->f32{
    let spacing=match brush.meta.render_mode{
        CustomBrushRenderMode::Continuous=>brush.meta.spacing.clamp(0.04,0.35),
        CustomBrushRenderMode::Stamp=>brush.meta.spacing,
    };
    (spacing*2.0*brush.meta.tip_scale*dual.scale*dual.spacing.clamp(0.1,4.0)).clamp(0.01,2.0)
}
// Cap total secondary stamps, not just sampled centers. The budget is spread
// across the entire path so high Count cannot consume it before the tail.
const MAX_SECONDARY_EXPORT_STAMPS:usize=64_000;

fn emit_dual_stamps(stroke:&Stroke,brush:&RuntimeBrush,live_budget:Option<usize>,mut emit:impl FnMut(Stamp)){
    let (Some(dual),Some(tip))=(brush.meta.dual.as_ref(),brush.dual_tip.as_ref()) else{return;};
    if !dual.independent||!grain_mask_valid(tip)||!stroke.base_width.is_finite()||stroke.base_width<=0.0{return;}
    let ratio=dual_spacing_ratio(brush,dual);
    let budget=live_budget.unwrap_or(MAX_SECONDARY_EXPORT_STAMPS).min(MAX_SECONDARY_EXPORT_STAMPS);
    if budget==0{return;}
    // Reserve room for both path endpoints. If a caller provides a tiny budget,
    // reduce copies per center first, then increase distance between centers.
    let copies_per_center=(dual.scatter_count.clamp(1,16) as usize).min((budget/2).max(1));
    let center_budget=(budget/copies_per_center).max(2);
    let seed=hash_id(&stroke_cache_token(stroke)).wrapping_add(hash_id(&brush.meta.id));
    let mut state=DualStampState::default();
    visit_pressure_dabs_spaced_dense_bounded(&stroke.points,stroke.base_width,ratio,center_budget,|dab,dir|{
        state.paint(stroke,brush,dual,tip,budget,copies_per_center,seed,dab,dir,&mut emit);
    });
}

#[derive(Clone,Copy,Default)]
struct DualStampState{
    ordinal:u32,emitted:usize,
}
impl DualStampState{
    fn paint(&mut self,stroke:&Stroke,brush:&RuntimeBrush,dual:&DualMeta,tip:&TipMask,
        budget:usize,copies_per_center:usize,seed:u32,dab:crate::brush_engine::BrushDab,[dx,dy]:[f32;2],mut emit:impl FnMut(Stamp)){
        let max_side=tip.width.max(tip.height).max(1) as f32;
        let p=(2.0*dab.radius/stroke.base_width.max(0.001)).clamp(0.0,1.5);
        let (size_p,opacity_p)=brush.meta.pressure_curves.response(p);
        let size_factor=(1.0-brush.meta.size_pressure)+brush.meta.size_pressure*size_p;
        let r=(stroke.base_width*0.5*size_factor*brush.meta.tip_scale*dual.scale).max(0.25);
        let flow=brush.meta.flow*((1.0-brush.meta.opacity_pressure)+brush.meta.opacity_pressure*opacity_p)
            .clamp(0.02,1.5)*dual.strength.clamp(0.0,1.0);
        let count=dual_stamp_count(dual,p,seed,self.ordinal).min(copies_per_center as u32);
        for copy in 0..count{
            if self.emitted>=budget{return;}
            let salt=self.ordinal.wrapping_mul(0x9e3779b9).wrapping_add(copy.wrapping_mul(0x85ebca6b));
            let mut sx=dab.x;let mut sy=dab.y;
            let spread=0.5*dual.scatter.clamp(0.0,3.0)*stroke.base_width*
                if dual.scatter_pressure{p.clamp(0.0,1.0)}else{1.0};
            if spread>0.0{
                if dual.scatter_both_axes{
                    let theta=unit_noise(seed.wrapping_add(salt).wrapping_add(17))*std::f32::consts::TAU;
                    let radius=unit_noise(seed.wrapping_add(salt).wrapping_add(29)).sqrt()*spread;
                    sx+=theta.cos()*radius;sy+=theta.sin()*radius;
                }else{
                    let signed=(unit_noise(seed.wrapping_add(salt).wrapping_add(41))*2.0-1.0)*spread;
                    let length=dx.hypot(dy).max(1e-5);sx+=-dy/length*signed;sy+=dx/length*signed;
                }
            }
            let jitter=(unit_noise(seed.wrapping_add(salt).wrapping_add(31))*2.0-1.0)*dual.angle_jitter.clamp(0.0,180.0);
            let path_angle=if dual.follow_stroke{dy.atan2(dx).to_degrees()}else{0.0};
            let angle=(dual.angle_deg+path_angle+jitter).to_radians();let (sin,cos)=angle.sin_cos();
            let size_noise=(unit_noise(seed.wrapping_add(salt).wrapping_add(67))*2.0-1.0)*dual.size_jitter.clamp(0.0,1.0);
            let size=(r*(1.0+size_noise)).max(0.25);
            let hw=size*tip.width as f32/max_side;let hh=size*tip.height as f32/max_side;
            let flip_x=dual.flip_x&&unit_noise(seed.wrapping_add(salt).wrapping_add(79))<0.5;
            let flip_y=dual.flip_y&&unit_noise(seed.wrapping_add(salt).wrapping_add(83))<0.5;
            let sign_x=if flip_x{-1.0}else{1.0};let sign_y=if flip_y{-1.0}else{1.0};
            emit(Stamp{center:[sx,sy],along:[cos*hw*sign_x,sin*hw*sign_x],
                across:[-sin*hh*sign_y,cos*hh*sign_y],flow,
                 pressure:curve_value(&brush.meta.pressure_curves.overall,p).clamp(0.0,1.0),tip_index:0,is_dual:true});
            self.emitted+=1;
        }
        self.ordinal=self.ordinal.wrapping_add(1);
    }
}

fn emit_all_stamps(stroke:&Stroke,brush:&RuntimeBrush,live_budget:Option<usize>,mut emit:impl FnMut(Stamp)){
    emit_stamps(stroke,brush,live_budget,|s|emit(s));
    emit_dual_stamps(stroke,brush,live_budget,|s|emit(s));
}

fn hash_id(id:&str)->u32 {
    id.bytes().fold(2166136261u32,|h,b|(h^b as u32).wrapping_mul(16777619))
}
fn unit_noise(mut x:u32)->f32{
    x^=x>>16;x=x.wrapping_mul(0x7feb352d);x^=x>>15;x=x.wrapping_mul(0x846ca68b);
    ((x^(x>>16))>>8) as f32/16_777_216.0
}

// -------------------------------------------------------------------------------------------------
// Importers
// -------------------------------------------------------------------------------------------------

// Bound compressed input and aggregate expanded archive data before allocating.
const MAX_BRUSH_INPUT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_BRUSH_MEMBER_BYTES: u64 = 128 * 1024 * 1024;

fn check_brush_input(path: &Path) -> Result<(), String> {
    if fs::metadata(path).map_err(|e| e.to_string())?.len() > MAX_BRUSH_INPUT_BYTES {
        return Err("Brush file exceeds the 512 MiB import limit.".into());
    }
    Ok(())
}

fn brush_image_limits()->image::Limits {
    let mut limits=image::Limits::default();
    limits.max_image_width=Some(8192);
    limits.max_image_height=Some(8192);
    limits.max_alloc=Some(128*1024*1024);
    limits
}
fn decode_brush_bytes(data:&[u8])->Result<DynamicImage,String>{
    let format=image::guess_format(data).map_err(|e|e.to_string())?;
    decode_brush_bytes_with_format(data,format)
}
fn decode_brush_bytes_with_format(data:&[u8],format:ImageFormat)->Result<DynamicImage,String>{
    if data.len()>64*1024*1024{return Err("Brush tip exceeds the 64 MiB image limit.".into());}
    let (w,h)=image::ImageReader::with_format(Cursor::new(data),format).into_dimensions().map_err(|e|e.to_string())?;
    if w>8192 || h>8192 || u64::from(w)*u64::from(h)>16_777_216 {
        return Err("Brush tip image exceeds safe pixel limits.".into());
    }
    let mut reader=image::ImageReader::with_format(Cursor::new(data),format);
    reader.limits(brush_image_limits());
    reader.decode().map_err(|e|e.to_string())
}
fn decode_brush_path(path:&Path)->Result<DynamicImage,String>{
    if fs::metadata(path).map_err(|e|e.to_string())?.len()>64*1024*1024 {
        return Err("Brush tip exceeds the 64 MiB image limit.".into());
    }
    let mut reader=image::ImageReader::open(path).and_then(|r|r.with_guessed_format()).map_err(|e|e.to_string())?;
    reader.limits(brush_image_limits());
    reader.decode().map_err(|e|e.to_string())
}

pub fn import_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(||import_file_inner(path)))
        .map_err(|_|"The vendor brush parser rejected this file safely.".to_string())?
}

fn import_file_inner(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    check_brush_input(path)?;
    let ext=path.extension().and_then(|s|s.to_str()).unwrap_or("").to_ascii_lowercase();
    let direct=match ext.as_str() {
        ext if tip_image_format(ext).is_some()=>return import_image(path),
        "gbr"=>import_gbr_file(path),
        "gih"=>import_gih_file(path),
        "vbr"=>import_vbr_file(path),
        "abr"=>import_abr_file(path),
        // A KPP's embedded PNG is its thumbnail. Preserve the resource
        // error so the importer can ask for the actual missing tip.
        "kpp"=>return import_kpp_file(path),
        "bundle"=>import_krita_bundle(path),
        "myb"=>return import_myb_file(path),
        "sut"=>import_sut_file(path),
        "sutg"=>import_sutg_file(path),
        "blend"=>import_blend_file(path),
        "brush"|"brushset"|"brushlibrary"=>return import_keyed_brush_pack(path,&ext),
        "zip"=>return import_zip_brush_pack(path),
        "afbrushes"|"brushpack"=>import_archive_or_embedded_image_pack(path,&ext),
        _=>import_file_by_magic(path,&ext),
    };
    // Known vendor parsers are preferable, but a damaged/older/proprietary
    // wrapper may still contain real embedded PNG brush tips. Recover those
    // instead of silently producing a fake round brush.
    direct.or_else(|primary|{
        import_embedded_png_pack(path,&format!("Recovered embedded tip from .{ext}"))
            .map_err(|_|primary)
    })
}

fn import_file_by_magic(path:&Path,ext:&str)->Result<Vec<ImportedBrushDraft>,String>{
    let data=fs::read(path).map_err(|e|e.to_string())?;
    if data.starts_with(b"PK\x03\x04") || data.starts_with(b"PK\x05\x06") {
        return import_zip_brush_pack(path);
    }
    if data.starts_with(b"SQLite format 3\0") {
        return import_sut_file(path);
    }
    if data.starts_with(b"BLENDER") {
        return import_blend_file(path);
    }
    if data.starts_with(b"GIMP-VBR") {
        return import_vbr_file(path);
    }
    if data.len()>=24 && &data[20..24]==b"GIMP" {
        return import_gbr_file(path);
    }
    if image::guess_format(&data).is_ok() {
        return import_image(path);
    }
    import_embedded_png_pack(path,&format!("Recovered embedded brush data from .{ext}"))
        .map_err(|_|format!(
            "Unsupported or unreadable brush file: .{ext}. Stick also checked ZIP, SQLite/CSP, Blender, GIMP and embedded PNG brush data."
        ))
}

fn import_archive_or_embedded_image_pack(path:&Path,label:&str)->Result<Vec<ImportedBrushDraft>,String>{
    let data=fs::read(path).map_err(|e|e.to_string())?;
    if data.starts_with(b"PK\x03\x04") || data.starts_with(b"PK\x05\x06") {
        import_zip_brush_pack(path)
    } else {
        import_embedded_png_pack(path,&format!("{label} embedded image brush"))
    }
}

fn import_embedded_png_pack(path:&Path,label:&str)->Result<Vec<ImportedBrushDraft>,String>{
    let data=fs::read(path).map_err(|e|e.to_string())?;
    let images=find_png_images(&data,MAX_TIPS);
    let stem=path.file_stem().and_then(|s|s.to_str()).unwrap_or("Recovered Brush");
    let mut out=Vec::new();
    for (index,png) in images.into_iter().enumerate() {
        let Ok(img)=decode_brush_bytes(png) else {continue};
        if img.width()<8 || img.height()<8 {continue}
        let tip=tip_from_image(&img);
        out.push(ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
            suggested_name:if index==0 {stem.to_owned()} else {format!("{stem} {}",index+1)},
            source_format:label.to_owned(),source_path:path.to_path_buf(),
            default_size:tip.width.max(tip.height).clamp(1,160) as f32,
            tips:vec![tip],icon:Some(icon_from_image(img)),
            spacing:0.10,opacity:1.0,flow:1.0,size_pressure:1.0,opacity_pressure:0.0,
            angle_deg:0.0,follow_stroke:true,scatter:0.0,random_tip:false,tip_scale:1.0,
            render_mode:CustomBrushRenderMode::Stamp,auxiliary_resource_path:None,
            compatibility_note:"Recovered from embedded PNG data. Proprietary dynamics are unavailable, but the real embedded brush tip is preserved.".into(),
        });
    }
    if out.is_empty(){Err("No readable embedded PNG brush tips were found".into())}else{Ok(out)}
}

fn import_image(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let img=decode_brush_path(path)?;
    let tip=tip_from_image(&img);
    Ok(vec![ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
        suggested_name:path.file_stem().and_then(|s|s.to_str()).unwrap_or("Image Brush").to_owned(),
        source_format:"Image brush tip".into(),source_path:path.to_path_buf(),
        default_size:tip.width.max(tip.height).clamp(1,120) as f32,
        tips:vec![tip],icon:Some(icon_from_image(img)),spacing:0.10,opacity:1.0,flow:1.0,
        size_pressure:1.0,opacity_pressure:0.0,angle_deg:0.0,follow_stroke:true,
        scatter:0.0,random_tip:false,tip_scale:1.0,
        render_mode:CustomBrushRenderMode::Stamp,
        auxiliary_resource_path:None,compatibility_note:String::new(),
    }])
}

fn tip_image_format(ext: &str) -> Option<ImageFormat> {
    match ext {
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "tif" | "tiff" | "tga" | "gif"
        | "pbm" | "pgm" | "ppm" | "pnm" | "pam" => ImageFormat::from_extension(ext),
        _ => None,
    }
}


fn parse_vbr_text(text:&str,path:&Path)->Result<ImportedBrushDraft,String>{
    let lines:Vec<&str>=text.lines().map(str::trim).filter(|l|!l.is_empty()).collect();
    if lines.first().copied()!=Some("GIMP-VBR"){return Err("VBR magic missing".into())}
    let version=*lines.get(1).ok_or("VBR version missing")?;
    let shaped=version=="1.5";
    if version!="1.0" && !shaped{return Err(format!("Unsupported VBR version {version}"))}
    let name=lines.get(2).copied().unwrap_or("GIMP Generated Brush").to_owned();
    let (shape,offset)=if shaped {
        (lines.get(3).copied().unwrap_or("circle").to_ascii_lowercase(),1usize)
    } else {("circle".to_owned(),0usize)};
    let spacing:f32=lines.get(3+offset).and_then(|v|v.parse::<f32>().ok()).unwrap_or(10.0_f32);
    let radius:f32=lines.get(4+offset).and_then(|v|v.parse::<f32>().ok()).unwrap_or(15.0_f32)
        .clamp(0.5_f32,2048.0_f32);
    let (spikes,hard_index)=if shaped {
        (lines.get(5+offset).and_then(|v|v.parse::<usize>().ok()).unwrap_or(2),6+offset)
    } else {(2usize,5usize)};
    let hardness:f32=lines.get(hard_index).and_then(|v|v.parse::<f32>().ok()).unwrap_or(0.9_f32)
        .clamp(0.0_f32,0.999_f32);
    let aspect:f32=lines.get(hard_index+1).and_then(|v|v.parse::<f32>().ok()).unwrap_or(1.0_f32);
    let angle:f32=lines.get(hard_index+2).and_then(|v|v.parse::<f32>().ok()).unwrap_or(0.0_f32);
    let ratio=if aspect.abs()<=1.0 {aspect.abs().max(0.05)}
        else {(1.0/(1.0+aspect.abs()/20.0)).clamp(0.05,1.0)};
    let tip=match shape.as_str() {
        "square"=>square_tip(128,hardness),
        "diamond"=>diamond_tip(128,hardness),
        _ if ratio<0.98=>elliptical_tip(128,hardness,ratio,angle),
        _=>round_tip(128,hardness),
    };
    Ok(ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
        suggested_name:if name.trim().is_empty(){
            path.file_stem().and_then(|s|s.to_str()).unwrap_or("GIMP Generated Brush").to_owned()
        }else{name},
        source_format:"GIMP generated brush .vbr".into(),source_path:path.to_path_buf(),
        default_size:(radius*2.0).clamp(1.0,2000.0),tips:vec![tip],icon:None,
        spacing:(spacing/100.0).clamp(0.005,2.0),opacity:1.0,flow:1.0,
        size_pressure:1.0,opacity_pressure:0.0,angle_deg:angle,follow_stroke:false,
        scatter:0.0,random_tip:false,tip_scale:1.0,render_mode:CustomBrushRenderMode::Stamp,
        auxiliary_resource_path:None,
        compatibility_note:format!(
            "GIMP VBR {version}: shape {shape}, radius {:.1}px, hardness {:.0}%, aspect {:.2}, angle {:.1}°, spikes {}.",
            radius,hardness*100.0,aspect,angle,spikes),
    })
}

fn import_vbr_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let text=fs::read_to_string(path).map_err(|e|format!("VBR: {e}"))?;
    Ok(vec![parse_vbr_text(&text,path)?])
}

fn import_zip_brush_pack(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let file=fs::File::open(path).map_err(|e|e.to_string())?;
    let mut zip=zip::ZipArchive::new(file).map_err(|e|format!("Brush archive: {e}"))?;
    let outer_ext=path.extension().and_then(|s|s.to_str()).unwrap_or("").to_ascii_lowercase();
    let procreate=outer_ext=="brush"||outer_ext=="brushset";
    let mut out=Vec::new();
    for i in 0..zip.len() {
        if out.len()>=MAX_IMPORT_BRUSHES{break}
        let mut entry=zip.by_index(i).map_err(|e|e.to_string())?;
        if entry.is_dir(){continue}
        let entry_name=entry.name().replace('\\',"/");
        let lower=entry_name.to_ascii_lowercase();
        if lower.split('/').any(|s|s=="__macosx" || s.starts_with('.')) { continue; }
        let member=Path::new(&entry_name);
        let ext=member.extension().and_then(|s|s.to_str())
            .unwrap_or("").to_ascii_lowercase();
        let format=tip_image_format(&ext);
        let is_shape = member.file_stem().and_then(|s|s.to_str())
            .is_some_and(|s|s.eq_ignore_ascii_case("shape")) || lower.contains("/shape/") || lower.contains("brushshape");
        if procreate && !(format.is_some() && is_shape) { continue; }
        if format.is_none() && !matches!(ext.as_str(),"gbr"|"gih"|"vbr"|"abr"|"myb") { continue; }
        const MAX_MEMBER_BYTES: u64 = 128 * 1024 * 1024;
        let member_limit = if ext == "myb" { crate::hokusai_engine::MAX_MYB_BYTES } else { MAX_MEMBER_BYTES };
        if entry.size() > member_limit { continue; }
        let mut data=Vec::new();
        entry.by_ref().take(member_limit + 1).read_to_end(&mut data).map_err(|e|e.to_string())?;
        if data.len() as u64 > member_limit { continue; }
        let display_name=if procreate {
            member.parent().and_then(Path::file_name).or_else(||path.file_stem())
        } else {member.file_stem()}.and_then(|s|s.to_str()).unwrap_or("Brush").to_owned();

        if ext=="abr" || ext=="myb" {
            let drafts = if ext=="abr" {
                parse_abr_bytes(&data, member)
            } else {
                parse_myb_bytes(&data, member)
            };
            if let Ok(drafts) = drafts {
                for mut draft in drafts.into_iter().take(MAX_IMPORT_BRUSHES-out.len()) {
                    draft.source_path=path.to_path_buf();
                    if ext=="myb" {
                        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
                        let staged = std::env::temp_dir().join(format!(
                            "stick-myb-import-{}-{stamp}-{:08x}.myb",
                            std::process::id(), hash_id(&entry_name),
                        ));
                        fs::write(&staged, &data).map_err(|e| format!("Could not stage MyPaint brush from ZIP: {e}"))?;
                        draft.auxiliary_resource_path = Some(staged);
                        draft.source_format = "MyPaint .myb (ZIP pack)".into();
                    }
                    out.push(draft);
                }
            }
            continue;
        }

        if ext=="gbr" {
            if let Ok((name,tip,spacing,_))=parse_gbr(&data,0) {
                out.push(ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
                    suggested_name:if name.is_empty(){display_name.clone()}else{name},
                    source_format:"Brush pack / GIMP .gbr".into(),source_path:path.to_path_buf(),
                    default_size:tip.width.max(tip.height).clamp(1,120) as f32,tips:vec![tip],
                    icon:None,spacing:(spacing as f32/100.0).clamp(0.005,2.0),
                    opacity:1.0,flow:1.0,size_pressure:1.0,opacity_pressure:0.0,
                    angle_deg:0.0,follow_stroke:false,scatter:0.0,random_tip:false,tip_scale:1.0,
                    render_mode:CustomBrushRenderMode::Stamp,auxiliary_resource_path:None,
                    compatibility_note:"Imported from a brush-pack archive.".into(),
                });
            }
            continue;
        }
        if ext=="gih" {
            if let Ok(mut drafts)=parse_gih_bytes(&data,Path::new(&entry_name)) {
                for draft in &mut drafts {
                    draft.source_path=path.to_path_buf();
                    draft.source_format="Brush pack / GIMP .gih".into();
                }
                out.extend(drafts.into_iter().take(MAX_IMPORT_BRUSHES-out.len()));
            }
            continue;
        }
        if ext=="vbr" {
            if let Ok(text)=std::str::from_utf8(&data) {
                if let Ok(mut draft)=parse_vbr_text(text,Path::new(&entry_name)) {
                    draft.source_path=path.to_path_buf();
                    draft.source_format="Brush pack / GIMP .vbr".into();
                    out.push(draft);
                }
            }
            continue;
        }

        if let Some(format)=format {
            if let Ok(img)=decode_brush_bytes_with_format(&data,format) {
                let tip=if procreate {
                    let mask=img.to_luma_alpha8();
                    downsample_tip(TipMask { width:mask.width(), height:mask.height(),
                        data:mask.pixels().map(|p|((u16::from(p[0])*u16::from(p[1])+127)/255) as u8).collect() })
                } else {tip_from_image(&img)};
                out.push(ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
                    suggested_name:display_name,
                    source_format:if procreate {
                        "Procreate .brush/.brushset shape tip".into()
                    } else {"ZIP image brush tip".into()},
                    source_path:path.to_path_buf(),
                    default_size:tip.width.max(tip.height).clamp(1,120) as f32,
                    tips:vec![tip],icon:Some(icon_from_image(img)),spacing:0.10,
                    opacity:1.0,flow:1.0,size_pressure:1.0,opacity_pressure:0.0,
                    angle_deg:0.0,follow_stroke:true,scatter:0.0,random_tip:false,tip_scale:1.0,
                    render_mode:CustomBrushRenderMode::Stamp,auxiliary_resource_path:None,
                    compatibility_note:if procreate {
                        "Procreate shape texture imported; proprietary dynamics are mapped to Stick defaults.".into()
                    } else {"Image tip imported from ZIP brush pack.".into()},
                });
            }
        }
    }
    if out.is_empty() {
        Err("The brush archive contained no readable brush presets or image tips.".into())
    } else {Ok(out)}
}


// Procreate-compatible keyed archives, as used by ProCraft. Independently
// implemented adapter: import only fields Stick's stamp renderer can express.
// Never execute archived classes or external brush engines.
const MAX_KEYED_ARCHIVE: u64 = 4 * 1024 * 1024;
const MAX_KEYED_IMAGE: u64 = 32 * 1024 * 1024;
const MAX_KEYED_ENTRIES: usize = 8192;
const MAX_KEYED_EXPANDED: u64 = 256 * 1024 * 1024;

struct KeyedPreset {
    plist: plist::Value,
}
impl KeyedPreset {
    fn parse(bytes: &[u8]) -> Result<Self,String> {
        if bytes.len() as u64 > MAX_KEYED_ARCHIVE { return Err("Brush.archive exceeds the metadata limit.".into()); }
        let plist = plist::Value::from_reader(Cursor::new(bytes)).map_err(|e|format!("Brush.archive: {e}"))?;
        let p = Self { plist };
        p.root().ok_or("Invalid keyed brush archive root.")?;
        Ok(p)
    }
    fn resolve<'a>(&'a self, value: &'a plist::Value) -> Option<&'a plist::Value> {
        if let Some(uid) = value.as_uid() {
            let index = usize::try_from(uid.get()).ok()?;
            if index == 0 { return None; }
            return self.plist.as_dictionary()?.get("$objects")?.as_array()?.get(index);
        }
        Some(value)
    }
    fn root(&self) -> Option<&plist::Dictionary> {
        let top = self.plist.as_dictionary()?;
        if top.get("$archiver")?.as_string()? != "NSKeyedArchiver" { return None; }
        if top.get("$objects")?.as_array()?.len() > 65536 { return None; }
        self.resolve(top.get("$top")?.as_dictionary()?.get("root")?)?.as_dictionary()
    }
    fn field(&self, name:&str) -> Option<&plist::Value> {
        self.resolve(self.root()?.get(name)?)
    }
    fn number(&self,name:&str) -> Option<f32> {
        let v=self.field(name)?;
        let n=v.as_real().or_else(||v.as_signed_integer().map(|n|n as f64))
            .or_else(||v.as_boolean().map(|b|if b {1.0}else{0.0}))? as f32;
        n.is_finite().then_some(n)
    }

    fn curve(&self,name:&str)->Vec<[f32;2]>{
        let parsed=(||->Option<Vec<[f32;2]>>{
            let object=self.field(name)?.as_dictionary()?;
            let raw=self.resolve(object.get("points")?)?;
            let values=if let Some(a)=raw.as_array(){a}else{
                self.resolve(raw.as_dictionary()?.get("NS.objects")?)?.as_array()?
            };
            if !(2..=MAX_CURVE_POINTS).contains(&values.len()){return None;}
            let mut out=Vec::with_capacity(values.len());
            for value in values {
                let v=self.resolve(value)?;
                let text=v.as_string().or_else(||self.resolve(v.as_dictionary()?.get("NS.string")?)?.as_string())?;
                let (x,y)=text.trim().strip_prefix('{')?.strip_suffix('}')?.split_once(',')?;
                out.push([x.trim().parse::<f32>().ok()?,y.trim().parse::<f32>().ok()?]);
            }
            valid_curve(&out).then_some(out)
        })();
        parsed.unwrap_or_default()
    }

    fn string(&self,name:&str) -> Option<&str> {
        let v=self.field(name)?;
        v.as_string().or_else(||self.resolve(v.as_dictionary()?.get("NS.string")?)?.as_string())
            .filter(|s| !s.is_empty() && s.len()<=1024 && *s!="$null")
    }
}

fn keyed_member<R:Read+std::io::Seek>(zip:&mut zip::ZipArchive<R>,name:&str,limit:u64,budget:&mut u64)->Result<Option<Vec<u8>>,String>{
    let mut entry=match zip.by_name(name){
        Ok(e)=>e,
        Err(zip::result::ZipError::FileNotFound)=>return Ok(None),
        Err(e)=>return Err(e.to_string()),
    };
    let size=entry.size();
    if size>limit || size>*budget { return Err("Brush pack exceeds the safe expanded-data budget.".into()); }
    let mut bytes=Vec::new();
    entry.by_ref().take(size+1).read_to_end(&mut bytes).map_err(|e|e.to_string())?;
    if bytes.len() as u64!=size {return Err("Invalid brush archive member size.".into());}
    *budget-=size;
    Ok(Some(bytes))
}

fn keyed_shape_path(name:&str)->Option<&str>{
    // Only allow safe archive member names. No filesystem extraction.
    if name.is_empty() || name.len()>1024 || name.contains('\\') || name.contains(':')
        || name.split('/').any(|s|s.is_empty()||s=="."||s=="..") {return None;}
    Some(name)
}

fn keyed_draft<R:Read+std::io::Seek>(zip:&mut zip::ZipArchive<R>,prefix:&str,source:&Path,budget:&mut u64)
    ->Result<ImportedBrushDraft,String>{
    let bytes=keyed_member(zip,&format!("{prefix}Brush.archive"),MAX_KEYED_ARCHIVE,budget)?
        .ok_or("Brush.archive is missing.")?;
    let p=KeyedPreset::parse(&bytes)?;
    let shape_path=p.string("bundledShapePath");
    let mut shape=None;
    if let Some(name)=shape_path.and_then(keyed_shape_path) {
        shape=keyed_member(zip,&format!("{prefix}{name}"),MAX_KEYED_IMAGE,budget)?;
        if shape.is_none(){
            if let Some(base)=name.rsplit('/').next(){
                if base!=name { shape=keyed_member(zip,&format!("{prefix}{base}"),MAX_KEYED_IMAGE,budget)?; }
            }
        }
    }
    if shape.is_none(){shape=keyed_member(zip,&format!("{prefix}Shape.png"),MAX_KEYED_IMAGE,budget)?;}
    let shape=shape.ok_or("Brush shape is not embedded; its stock resource must be provided. No generic replacement was created.")?;
    let img=decode_brush_bytes(&shape)?;
    let mask=img.to_luma_alpha8();
    let inverted=p.number("shapeInverted").unwrap_or(0.0)>=0.5;
    let tip=downsample_tip(TipMask{width:mask.width(),height:mask.height(),data:mask.pixels().map(|px|{
        let lum=if inverted {255-px[0]}else{px[0]};
        ((u16::from(lum)*u16::from(px[1])+127)/255) as u8
    }).collect()});
    let max_size=p.number("maxSize").map(|s|s*256.0).unwrap_or(tip.width.max(tip.height) as f32).clamp(1.0,2000.0);
    let min_ratio=p.number("minSize").map(|s|(s*256.0/max_size).clamp(0.0,1.0)).unwrap_or(0.0);
    let size_pressure=p.number("dynamicsPressureSize").unwrap_or(1.0).clamp(0.0,1.0)*(1.0-min_ratio);
    let shape_turn=match p.number("shapeOrientation").unwrap_or(1.0).round() as i32{2=>180.0,3=>90.0,4=>-90.0,_=>0.0};
    let name=p.string("name").unwrap_or_else(||source.file_stem().and_then(|s|s.to_str()).unwrap_or("Imported Brush"));
    let author=p.string("authorName").unwrap_or("Unknown");
    let grain_name=p.string("bundledGrainPath");
    let mut grain_bytes=None;
    if let Some(name)=grain_name.and_then(keyed_shape_path){
        grain_bytes=keyed_member(zip,&format!("{prefix}{name}"),MAX_KEYED_IMAGE,budget)?;
        if grain_bytes.is_none(){if let Some(base)=name.rsplit('/').next(){if base!=name{grain_bytes=keyed_member(zip,&format!("{prefix}{base}"),MAX_KEYED_IMAGE,budget)?;}}}
    }
    if grain_bytes.is_none(){grain_bytes=keyed_member(zip,&format!("{prefix}Grain.png"),MAX_KEYED_IMAGE,budget)?;}
    let grain=grain_bytes.and_then(|b|decode_brush_bytes(&b).ok()).and_then(|img|{
        let gray=img.to_luma8();
        grain_from_mask(TipMask{width:gray.width(),height:gray.height(),data:gray.into_raw()},
            p.number("textureScale").unwrap_or(1.0),p.number("grainDepth").unwrap_or(1.0),p.number("textureInverted").unwrap_or(0.0)>=0.5)
    });
    let secondary_prefix=format!("{prefix}Sub01/");
    let mut dual=None;
    let mut dual_note="No secondary tip.";
    if !prefix.ends_with("Sub01/") && zip.index_for_name(&format!("{secondary_prefix}Brush.archive")).is_some(){
        match keyed_draft(zip,&secondary_prefix,source,budget){
            Ok(second)=>{
                let angle=second.angle_deg-(p.number("shapeAngle").unwrap_or(0.0).to_degrees()+shape_turn);
                if let Some(mask)=second.tips.into_iter().next(){
                    dual=dual_from_mask(mask,second.default_size/max_size,angle,second.opacity,
                        format!("keyed:{}",p.number("dualBlendModeExtended").or_else(||p.number("dualBlendMode")).unwrap_or(0.0)));
                }
                dual_note=if dual.is_some(){"Secondary tip applied as a local multiply mask."}else{"Secondary tip unavailable."};
            }
            Err(_)=>dual_note="Secondary tip could not be decoded.",
        }
    }
    let grain_note=if grain.is_some(){"Embedded grain applied in tip-local coordinates."}else if grain_name.is_some(){"Grain resource missing or invalid."}else{"No embedded grain."};
    let icon=keyed_member(zip,&format!("{prefix}QuickLook/Thumbnail.png"),MAX_KEYED_IMAGE,budget)?
        .and_then(|b|decode_brush_bytes(&b).ok()).map(icon_from_image);
    Ok(ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics{
            stroke:[p.number("dynamicsJitterStrokeHue").unwrap_or(0.0),p.number("dynamicsJitterStrokeSaturation").unwrap_or(0.0),
                p.number("dynamicsJitterStrokeLightness").unwrap_or(0.0).max(p.number("dynamicsJitterStrokeDarkness").unwrap_or(0.0))],
            dab:[p.number("dynamicsJitterHue").unwrap_or(0.0),p.number("dynamicsJitterSaturation").unwrap_or(0.0),
                p.number("dynamicsJitterLightness").unwrap_or(0.0).max(p.number("dynamicsJitterDarkness").unwrap_or(0.0))],
        }.normalized(),
        wet_mix:p.number("dynamicsMix").unwrap_or(0.0).clamp(0.0,1.0),smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual,
        grain,
        pressure_curves:PressureCurves{overall:p.curve("dynamicsPressureOverall"),size:p.curve("dynamicsPressureSizeCurve"),opacity:p.curve("dynamicsPressureOpacityCurve")},
        suggested_name:name.to_owned(),source_format:"ProCraft / Procreate keyed brush (mapped)".into(),source_path:source.to_path_buf(),
        default_size:max_size,tips:vec![tip],icon,
        spacing:p.number("plotSpacing").unwrap_or(0.10).clamp(0.02,2.0),
        opacity:p.number("maxOpacity").unwrap_or(1.0).clamp(0.05,1.0),
        flow:p.number("dynamicsGlazedFlow").unwrap_or(1.0).clamp(0.02,1.0),
        size_pressure,opacity_pressure:p.number("dynamicsPressureOpacity").unwrap_or(0.0).clamp(0.0,1.0),
        angle_deg:(p.number("shapeAngle").unwrap_or(0.0).to_degrees()+shape_turn).rem_euclid(360.0),
        follow_stroke:p.number("shapeRollMode").unwrap_or(0.0)>=0.5,
        scatter:p.number("plotJitter").unwrap_or(0.0).clamp(0.0,3.0),
        random_tip:false,tip_scale:1.0,render_mode:CustomBrushRenderMode::Stamp,auxiliary_resource_path:None,
        compatibility_note:format!("Author: {author}. Embedded shape and supported scalar settings imported. Size, spacing, pressure and jitter are approximate; valid overall/size/opacity pressure curves are interpolated; {grain_note} {dual_note} HSV color jitter is approximate; wet dilution uses an approximate layer-color pickup on stroke release; canvas-fixed grain, independent dual strokes and external engines are not rendered by this adapter. Original source retained."),
    })
}

fn import_keyed_brush_pack(path:&Path,ext:&str)->Result<Vec<ImportedBrushDraft>,String>{
    let f=fs::File::open(path).map_err(|e|e.to_string())?;
    let mut zip=zip::ZipArchive::new(f).map_err(|e|format!("Brush archive: {e}"))?;
    if zip.len()>MAX_KEYED_ENTRIES {return Err("Too many brush archive entries.".into());}
    let mut budget=MAX_KEYED_EXPANDED;
    let mut out=Vec::new();
    let mut errors=Vec::new();
    if ext=="brushlibrary" {
        let mut names:Vec<String>=zip.file_names().filter(|n|{
            n.ends_with(".brush") && n.split('/').count()==2 && keyed_shape_path(n).is_some()
        }).map(str::to_owned).collect();
        names.sort();
        names.dedup();
        for name in names.into_iter().take(MAX_IMPORT_BRUSHES){
            let Some(bytes)=keyed_member(&mut zip,&name,MAX_KEYED_IMAGE,&mut budget)? else{continue};
            let result=(||{
                let mut nested=zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e|e.to_string())?;
                if nested.len()>MAX_KEYED_ENTRIES{return Err("Too many nested brush archive entries.".into());}
                let mut d=keyed_draft(&mut nested,"",path,&mut budget)?;
                let set=name.split('/').next().unwrap_or("Imported");
                d.suggested_name=format!("{set} / {}",d.suggested_name);
                Ok::<_,String>(d)
            })();
            match result{Ok(d)=>out.push(d),Err(e)=>errors.push(format!("{name}: {e}"))}
        }
    }else{
        let mut prefixes:Vec<String>=zip.file_names().filter_map(|n|{
            let prefix=n.strip_suffix("Brush.archive")?;
            if prefix.is_empty() || (prefix.ends_with('/') && prefix!="Sub01/" && prefix.trim_end_matches('/').split('/').count()==1
                && keyed_shape_path(prefix.trim_end_matches('/')).is_some()) {Some(prefix.to_owned())}else{None}
        }).collect();
        prefixes.sort();
        prefixes.dedup();
        if prefixes.is_empty(){return import_zip_brush_pack(path);}
        for prefix in prefixes.into_iter().take(MAX_IMPORT_BRUSHES){
            match keyed_draft(&mut zip,&prefix,path,&mut budget){
                Ok(d)=>out.push(d),Err(e)=>errors.push(format!("{prefix}: {e}")),
            }
        }
    }
    if out.is_empty(){return Err(format!("No compatible embedded brush shapes found. {}",errors.first().map(String::as_str).unwrap_or("")));}
    if !errors.is_empty(){
        let note=format!(" {} preset(s) skipped (missing resources or invalid metadata).",errors.len());
        for d in &mut out {d.compatibility_note.push_str(&note);}
    }
    Ok(out)
}

#[cfg(test)]
mod keyed_brush_tests{
    use super::*;
    use std::io::Write;
    #[test]
    fn keyed_brush_maps_settings_and_rejects_missing_shape(){
        use plist::{Dictionary,Value,Uid};
        let mut fields=Dictionary::new();
        fields.insert("name".into(),Value::Uid(Uid::new(2)));
        fields.insert("maxSize".into(),Value::Real(0.25));
        fields.insert("plotSpacing".into(),Value::Real(0.2));
        fields.insert("dynamicsPressureOpacity".into(),Value::Real(0.7));
        let mut top=Dictionary::new();top.insert("root".into(),Value::Uid(Uid::new(1)));
        let mut root=Dictionary::new();
        root.insert("$archiver".into(),Value::String("NSKeyedArchiver".into()));
        root.insert("$top".into(),Value::Dictionary(top));
        root.insert("$objects".into(),Value::Array(vec![Value::String("$null".into()),Value::Dictionary(fields),Value::String("Test Ink".into())]));
        let mut metadata=Vec::new();Value::Dictionary(root).to_writer_binary(&mut metadata).unwrap();
        let mut png=Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(GrayImage::from_pixel(16,16,image::Luma([255]))).write_to(&mut png,ImageFormat::Png).unwrap();
        for include_shape in [true,false]{
            let mut w=zip::ZipWriter::new(Cursor::new(Vec::new()));
            w.start_file("Brush.archive",zip::write::SimpleFileOptions::default()).unwrap();w.write_all(&metadata).unwrap();
            if include_shape{w.start_file("Shape.png",zip::write::SimpleFileOptions::default()).unwrap();w.write_all(png.get_ref()).unwrap();}
            let mut z=zip::ZipArchive::new(w.finish().unwrap()).unwrap();
            let mut budget=MAX_KEYED_EXPANDED;
            let result=keyed_draft(&mut z,"",Path::new("test.brush"),&mut budget);
            if include_shape{let d=result.unwrap();assert_eq!(d.suggested_name,"Test Ink");assert_eq!(d.default_size,64.0);assert!((d.spacing-0.2).abs()<0.001);assert!((d.opacity_pressure-0.7).abs()<0.001);}
            else{assert!(result.is_err());}
        }
    }
}

fn import_abr_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let bytes=fs::read(path).map_err(|e|e.to_string())?;
    parse_abr_bytes(&bytes,path)
}

fn parse_abr_bytes(bytes:&[u8],path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    if bytes.len() <= 128 * 1024 * 1024 {
        if let Some(brushes) = crate::procraft_abr::read_brushes(bytes) {
            let drafts:Vec<_> = brushes.into_iter().take(MAX_IMPORT_BRUSHES)
                .filter_map(|brush| map_abr_preset(brush,path)).collect();
            if !drafts.is_empty(){return Ok(drafts);}
        }
    } else {return Err("ABR exceeds the 128 MiB parser limit.".into());}
    parse_abr_preview_fallback(bytes,path)
}

fn parse_abr_preview_fallback(bytes:&[u8],path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    use brushkit_preview::{preview_abr,PreviewOptions,TipPreview};
    let set=preview_abr(bytes,PreviewOptions{max_cell:MAX_TIP_SIDE})
        .map_err(|e|format!("ABR: {e}"))?;
    let mut out=Vec::new();
    for entry in set.entries.into_iter().take(MAX_IMPORT_BRUSHES) {
        if let TipPreview::Available(bitmap)=entry.tip {
            out.push(ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
                suggested_name:if entry.name.trim().is_empty(){format!("ABR Brush {}",entry.index+1)}else{entry.name},
                source_format:"Photoshop / Krita / Clip Studio .abr".into(),
                source_path:path.to_path_buf(),
                default_size:bitmap.width.max(bitmap.height).clamp(1,120) as f32,
                tips:vec![TipMask{width:bitmap.width,height:bitmap.height,data:bitmap.data}],
                icon:None,spacing:0.10,opacity:1.0,flow:1.0,size_pressure:1.0,opacity_pressure:0.0,
                angle_deg:0.0,follow_stroke:false,scatter:0.0,random_tip:false,tip_scale:1.0,
                render_mode:CustomBrushRenderMode::Stamp,
                auxiliary_resource_path:None,
                compatibility_note:"ABR tip shape is preserved; vendor-only brush dynamics are mapped to Stick defaults.".into(),
            });
        }
    }
    if out.is_empty(){return Err("ABR contains no readable brush tips".into())}
    Ok(out)
}


fn map_abr_preset(brush:crate::procraft_abr::AbrBrush,path:&Path)->Option<ImportedBrushDraft>{
    use crate::procraft_abr::{BY_PRESSURE,ANGLE_BY_DIRECTION};
    let finite=|v:Option<f32>,default:f32|v.filter(|n|n.is_finite()).unwrap_or(default);
    let native_size=brush.tip.as_ref().map(|t|t.width.max(t.height) as f32).unwrap_or(30.0);
    let diameter=finite(brush.diameter,native_size).clamp(1.0,2000.0);
    let roundness=finite(brush.roundness,1.0).clamp(0.05,1.0);
    let mut tip=if let Some(t)=brush.tip {
        if t.width==0 || t.height==0 || (t.width as usize).checked_mul(t.height as usize)?!=t.pixels.len(){return None;}
        downsample_tip(TipMask{width:t.width,height:t.height,data:t.pixels})
    }else{
        // Computed round tips are real ABR descriptors, not invented fallbacks.
        elliptical_tip(128,finite(brush.hardness,1.0).clamp(0.0,0.999),roundness,0.0)
    };
    // Sampled shapes can be squeezed by Photoshop's roundness setting.
    if brush.hardness.is_none() && roundness < 0.98{
        let gray=GrayImage::from_raw(tip.width,tip.height,tip.data)?;
        let h=(gray.height() as f32*roundness).round().max(1.0) as u32;
        let resized=image::imageops::resize(&gray,gray.width(),h,image::imageops::FilterType::Triangle);
        tip=TipMask{width:resized.width(),height:resized.height(),data:resized.into_raw()};
    }
    if brush.flipped.0 || brush.flipped.1{
        let gray=GrayImage::from_raw(tip.width,tip.height,tip.data)?;
        let gray=if brush.flipped.0{image::imageops::flip_horizontal(&gray)}else{gray};
        let gray=if brush.flipped.1{image::imageops::flip_vertical(&gray)}else{gray};
        tip=TipMask{width:gray.width(),height:gray.height(),data:gray.into_raw()};
    }
    let d=brush.dynamics;
    let size_pressure=if d.tip && d.size_control==BY_PRESSURE{1.0-d.min_diameter.clamp(0.0,1.0)}else{0.0};
    let opacity_pressure=if d.paint && d.opacity_control==BY_PRESSURE{1.0-d.opacity_min.clamp(0.0,1.0)}else{0.0};
    let scatter=brush.scatter.map(|s|s.amount.clamp(0.0,3.0)).unwrap_or(0.0);
    let mut primary_dynamics=PrimaryDynamics::default();
    if d.tip{
        primary_dynamics.size_jitter=d.size_jitter;
        primary_dynamics.angle_jitter=d.angle_jitter*360.0;
        primary_dynamics.flip_x=d.flip_x;primary_dynamics.flip_y=d.flip_y;
        primary_dynamics.roundness_jitter=d.roundness_jitter;
        primary_dynamics.roundness_pressure=d.roundness_control==BY_PRESSURE;
        // Imported tips already contain the base roundness. The new factor
        // is relative to that baked aspect, not a second absolute flattening.
        if primary_dynamics.roundness_jitter>0.0||primary_dynamics.roundness_pressure{
            primary_dynamics.roundness_min=(d.min_roundness/roundness).clamp(0.05,1.0);
        }
    }
    if d.paint{
        primary_dynamics.opacity_jitter=d.opacity_jitter;
        if d.opacity_jitter>0.0{primary_dynamics.opacity_min=d.opacity_min;}
        primary_dynamics.flow_jitter=d.flow_jitter;
        primary_dynamics.flow_pressure=d.flow_control==BY_PRESSURE;
        if d.flow_jitter>0.0||primary_dynamics.flow_pressure{primary_dynamics.flow_min=d.flow_min;}
    }
    if let Some(s)=brush.scatter{
        primary_dynamics.scatter_count=s.count.clamp(1,16) as u8;
        primary_dynamics.count_jitter=s.count_jitter;
        primary_dynamics.scatter_both_axes=s.both_axes;
        primary_dynamics.scatter_pressure=s.control==BY_PRESSURE;
        primary_dynamics.count_pressure=s.count_control==BY_PRESSURE;
    }
    let primary_dynamics=primary_dynamics.normalized();
    let mut unsupported=Vec::new();
    let grain=brush.texture.as_ref().and_then(|t|grain_from_mask(
        TipMask{width:t.width,height:t.height,data:t.pixels.clone()},finite(t.scale,1.0),finite(t.depth,1.0),t.invert
    ).map(|mut g|{
        g.canvas_fixed=!t.each_tip;
        g.dynamics=GrainDynamics{blend_mode:t.blend.as_deref().and_then(GrainBlendMode::from_abr).unwrap_or_default(),
            depth_pressure:t.each_tip&&t.depth_control==BY_PRESSURE,
            depth_min:finite(t.min_depth,0.0),depth_jitter:if t.each_tip{t.depth_jitter}else{0.0},
            brightness:t.brightness as f32/150.0,contrast:t.contrast as f32/100.0}.normalized();
        g
    }));
    if let Some(t)=brush.texture.as_ref(){
        if grain.is_none(){unsupported.push("invalid grain resource");}
        if t.depth_control!=0&&(!t.each_tip||t.depth_control!=BY_PRESSURE){unsupported.push("other texture depth controls");}
        if !t.each_tip&&t.depth_jitter>0.0{unsupported.push("stroke-level texture jitter");}
        if t.blend.as_deref().is_some_and(|mode|GrainBlendMode::from_abr(mode).is_none()){unsupported.push("texture blend mode (Multiply fallback)");}
    }
    let dual=brush.dual.as_ref().and_then(|second|{
        // Reuse the same tip mapping, but do not recurse into a malformed nested dual.
        let mut secondary=(**second).clone();secondary.dual=None;
        let secondary_scatter=secondary.scatter;
        let secondary_dynamics=secondary.dynamics;
        let mapped=map_abr_preset(secondary,path)?;
        let primary_spacing=finite(brush.spacing,0.10).clamp(0.02,2.0);
        let mut dual=dual_from_mask(mapped.tips.into_iter().next()?,mapped.default_size/diameter,
            mapped.angle_deg-brush.angle.to_degrees(),mapped.opacity,
            brush.dual_mode.clone().unwrap_or_else(||"unspecified".into()))?;
        // ProCraft's BrushFile stores the secondary as its own brush file.
        // Retain its shape spacing and scatter for the optional independent stream.
        dual.spacing=(mapped.spacing/primary_spacing).clamp(0.1,4.0);
        dual.scatter=mapped.scatter.clamp(0.0,3.0);
        dual.size_jitter=secondary_dynamics.size_jitter.clamp(0.0,1.0);
        dual.angle_jitter=(secondary_dynamics.angle_jitter*360.0).clamp(0.0,180.0);
        dual.flip_x=secondary_dynamics.flip_x;dual.flip_y=secondary_dynamics.flip_y;
        dual.follow_stroke=secondary_dynamics.angle_control==ANGLE_BY_DIRECTION;
        if let Some(scatter)=secondary_scatter{
            dual.scatter_count=scatter.count.clamp(1,16) as u8;
            dual.count_jitter=scatter.count_jitter.clamp(0.0,1.0);
            dual.scatter_both_axes=scatter.both_axes;
            dual.scatter_pressure=scatter.control==BY_PRESSURE;
            dual.count_pressure=scatter.count_control==BY_PRESSURE;
            if scatter.control!=0&&scatter.control!=BY_PRESSURE{unsupported.push("secondary scatter tilt control");}
            if scatter.count_control!=0&&scatter.count_control!=BY_PRESSURE{unsupported.push("secondary count tilt control");}
        }
        if secondary_dynamics.size_control!=0&&secondary_dynamics.size_control!=BY_PRESSURE{unsupported.push("secondary size tilt control");}
        if secondary_dynamics.opacity_control!=0&&secondary_dynamics.opacity_control!=BY_PRESSURE{unsupported.push("secondary opacity tilt control");}
        if secondary_dynamics.flow_control!=0&&secondary_dynamics.flow_control!=BY_PRESSURE{unsupported.push("secondary flow tilt control");}
        if !dual_blend_mode_supported(&dual.source_mode){unsupported.push("secondary blend mode (Multiply fallback)");}
        Some(dual)
    });
    if brush.dual.is_some(){
        if dual.is_none(){unsupported.push("invalid secondary tip");}
    }
    let color_dynamics=brush.color.map(|c|{
        let amplitudes=[c.hue,c.saturation,c.brightness];
        if c.per_tip{ColorDynamics{stroke:[0.;3],dab:amplitudes}}else{ColorDynamics{stroke:amplitudes,dab:[0.;3]}}
    }).unwrap_or_default().normalized();
    if brush.color.is_some_and(|c|c.background>0.0){unsupported.push("foreground/background color mixing");}
    if brush.noise{unsupported.push("noise");}
    if brush.blend.as_deref().is_some_and(|s|s!="Nrml"){unsupported.push("blend mode");}
    if d.paint && d.flow_control!=0&&d.flow_control!=BY_PRESSURE{unsupported.push("other flow stylus controls");}
    if d.tip && (d.size_control!=0 && d.size_control!=BY_PRESSURE || d.angle_control!=0 && d.angle_control!=ANGLE_BY_DIRECTION || d.roundness_control!=0&&d.roundness_control!=BY_PRESSURE){unsupported.push("other stylus controls");}
    if d.paint && d.opacity_control!=0 && d.opacity_control!=BY_PRESSURE{unsupported.push("other opacity controls");}
    if brush.scatter.is_some_and(|s|(s.control!=0&&s.control!=BY_PRESSURE)||(s.count_control!=0&&s.count_control!=BY_PRESSURE)){unsupported.push("other scatter stylus controls");}
    let limitations=if unsupported.is_empty(){"No additional recognized unsupported settings.".to_owned()}else{format!("Not rendered: {}.",unsupported.join(", "))};
    Some(ImportedBrushDraft{
        primary_dynamics,
        color_dynamics,
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual,
        grain,
        pressure_curves:PressureCurves::default(),
        suggested_name:if brush.name.trim().is_empty(){"ABR Brush".into()}else{brush.name},
        source_format:"Photoshop .abr descriptor (ProCraft parser)".into(),source_path:path.to_path_buf(),
        tips:vec![tip],icon:None,default_size:diameter,
        spacing:finite(brush.spacing,0.10).clamp(0.02,2.0),
        opacity:finite(d.tool_opacity,1.0).clamp(0.05,1.0),flow:finite(d.tool_flow,1.0).clamp(0.02,1.0),
        size_pressure,opacity_pressure,angle_deg:if brush.angle.is_finite(){brush.angle.to_degrees().rem_euclid(360.0)}else{0.0},
        follow_stroke:d.tip && d.angle_control==ANGLE_BY_DIRECTION,
        scatter,random_tip:false,tip_scale:1.0,render_mode:CustomBrushRenderMode::Stamp,auxiliary_resource_path:None,
        compatibility_note:format!("ABR descriptor settings mapped to Stick's stamp engine. Embedded grain uses tip-local or canvas-fixed repeat; dual mask modes are mapped where supported, and advanced secondary scatter is available in independent-stamp mode. Secondary pressure inherits the primary pressure curves. {limitations} Original ABR retained."),
    })
}

#[cfg(test)]
mod abr_mapping_tests{
    use super::*;
    #[test]
    fn computed_abr_maps_descriptor_settings(){
        use crate::procraft_abr::{AbrBrush,AbrDynamics,BY_PRESSURE,ANGLE_BY_DIRECTION};
        let b=AbrBrush{name:"Descriptor Pen".into(),diameter:Some(80.0),spacing:Some(0.22),hardness:Some(0.8),
            roundness:Some(0.7),angle:std::f32::consts::FRAC_PI_2,
            dynamics:AbrDynamics{tip:true,size_control:BY_PRESSURE,min_diameter:0.25,angle_control:ANGLE_BY_DIRECTION,
                paint:true,opacity_control:BY_PRESSURE,opacity_min:0.4,tool_flow:Some(0.6),tool_opacity:Some(0.8),..Default::default()},
            ..Default::default()};
        let d=map_abr_preset(b,Path::new("test.abr")).unwrap();
        assert_eq!(d.suggested_name,"Descriptor Pen");assert_eq!(d.default_size,80.0);assert_eq!(d.spacing,0.22);
        assert!((d.size_pressure-0.75).abs()<0.001);assert!((d.opacity_pressure-0.6).abs()<0.001);
        assert_eq!(d.flow,0.6);assert_eq!(d.opacity,0.8);assert!(d.follow_stroke);
        assert!((d.angle_deg-90.0).abs()<0.001);assert!(d.tips[0].data.iter().any(|&p|p>0));
    }
}

fn import_gbr_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let data=fs::read(path).map_err(|e|e.to_string())?;
    let (name,tip,spacing,_)=parse_gbr(&data,0)?;
    Ok(vec![ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
        suggested_name:if name.is_empty(){path.file_stem().and_then(|s|s.to_str()).unwrap_or("GBR Brush").to_owned()}else{name},
        source_format:"Krita / GIMP .gbr".into(),source_path:path.to_path_buf(),
        default_size:tip.width.max(tip.height).clamp(1,120) as f32,
        tips:vec![tip],icon:None,spacing:(spacing as f32/100.0).clamp(0.02,2.0),
        opacity:1.0,flow:1.0,size_pressure:1.0,opacity_pressure:0.0,angle_deg:0.0,
        follow_stroke:false,scatter:0.0,random_tip:false,tip_scale:1.0,
        render_mode:CustomBrushRenderMode::Stamp,
        auxiliary_resource_path:None,compatibility_note:String::new(),
    }])
}

fn import_gih_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let data=fs::read(path).map_err(|e|e.to_string())?;
    parse_gih_bytes(&data,path)
}

fn parse_gih_bytes(data:&[u8],path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let nl1=data.iter().position(|&b|b==b'\n').ok_or("GIH header missing")?;
    let nl2=data[nl1+1..].iter().position(|&b|b==b'\n').map(|i|i+nl1+1).ok_or("GIH header missing")?;
    let name=String::from_utf8_lossy(&data[..nl1]).trim().to_owned();
    let line=String::from_utf8_lossy(&data[nl1+1..nl2]);
    let count=line.split_whitespace().next().and_then(|v|v.parse::<usize>().ok()).ok_or("GIH cell count missing")?;
    let random=line.contains("sel0:random")||line.contains("sel0:pressure")||line.contains("sel0:velocity");
    let mut pos=nl2+1;
    let mut tips=Vec::new();
    let mut spacing=10u32;
    for _ in 0..count.min(MAX_TIPS) {
        let (_,tip,sp,next)=parse_gbr(&data[pos..],0)?;
        spacing=sp;
        tips.push(tip);
        pos=pos.saturating_add(next);
        if pos>=data.len(){break}
    }
    if tips.is_empty(){return Err("GIH contains no readable tips".into())}
    Ok(vec![ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
        suggested_name:if name.is_empty(){path.file_stem().and_then(|s|s.to_str()).unwrap_or("GIH Brush").to_owned()}else{name},
        source_format:"Krita / GIMP .gih".into(),source_path:path.to_path_buf(),
        default_size:tips.first().map(|t|t.width.max(t.height).clamp(1,120) as f32).unwrap_or(30.0),
        tips,icon:None,
        spacing:(spacing as f32/100.0).clamp(0.02,2.0),opacity:1.0,flow:1.0,size_pressure:1.0,
        opacity_pressure:0.0,angle_deg:0.0,follow_stroke:false,scatter:0.0,random_tip:random,tip_scale:1.0,
        render_mode:CustomBrushRenderMode::Stamp,
        auxiliary_resource_path:None,
        compatibility_note:"Multi-tip GIH order is preserved as sequential/random in Stick.".into(),
    }])
}

fn parse_gbr(data:&[u8],offset:usize)->Result<(String,TipMask,u32,usize),String>{
    let d=data.get(offset..).ok_or("GBR offset out of range")?;
    if d.len()<20{return Err("GBR header truncated".into())}
    let be=|i:usize|u32::from_be_bytes(d[i..i+4].try_into().unwrap());
    let header=be(0) as usize;
    let version=be(4);
    let w=be(8);let h=be(12);let nbytes=be(16);
    if w==0||h==0||w>8192||h>8192{return Err("GBR dimensions are unsafe".into())}
    let (name_start,spacing)=if version==1 {
        (20,25)
    } else if version==2||version==3 {
        if d.len()<28||be(20)!=u32::from_be_bytes(*b"GIMP"){return Err("GBR magic missing".into())}
        (28,be(24))
    } else {return Err(format!("Unsupported GBR version {version}"))};
    if header<name_start||header>d.len(){return Err("GBR header size invalid".into())}
    let name=String::from_utf8_lossy(&d[name_start..header]).trim_end_matches('\0').to_string();
    let pixels=(w as usize).checked_mul(h as usize).ok_or("GBR too large")?;
    let need=match nbytes {1=>pixels,4=>pixels.checked_mul(4).ok_or("GBR too large")?,_=>return Err(format!("GBR depth {nbytes} is unsupported"))};
    if header+need>d.len(){return Err("GBR pixels truncated".into())}
    let raw=&d[header..header+need];
    let mask=if nbytes==1 {raw.to_vec()} else {raw.chunks_exact(4).map(|p|p[3]).collect()};
    Ok((name,downsample_tip(TipMask{width:w,height:h,data:mask}),spacing,header+need))
}

pub fn required_krita_resource(path:&Path)->Option<String>{
    if path.extension().and_then(|s|s.to_str())
        .is_none_or(|ext|!ext.eq_ignore_ascii_case("kpp")) { return None; }
    let data=fs::read(path).ok()?;
    let xml=png_text_chunks(&data).get("preset")?.clone();
    let doc=roxmltree::Document::parse(&xml).ok()?;
    for n in doc.descendants().filter(|n|n.has_tag_name("param")) {
        if n.attribute("name")==Some("requiredBrushFile") {
            let value=n.text().unwrap_or("").trim();
            if !value.is_empty(){return Some(value.to_owned())}
        }
    }
    let def=doc.descendants().find(|n|
        n.has_tag_name("param") && n.attribute("name")==Some("brush_definition"))
        .and_then(|n|n.text()).unwrap_or("");
    let cleaned=def.replace("<!DOCTYPE BrushTip>","");
    let bdoc=roxmltree::Document::parse(cleaned.trim()).ok()?;
    let brush=bdoc.descendants().find(|n|n.has_tag_name("Brush"))?;
    if brush.attribute("type").unwrap_or("auto_brush")=="auto_brush" {return None}
    brush.attribute("filename").map(str::trim)
        .filter(|s|!s.is_empty()).map(str::to_owned)
}

pub fn import_file_with_resource(
    path:&Path,
    resource:&Path,
)->Result<Vec<ImportedBrushDraft>,String>{
    check_brush_input(path)?;
    check_brush_input(resource)?;
    let required=required_krita_resource(path)
        .ok_or("This brush does not request an external Krita brush tip.")?;
    let selected_name=resource.file_name().and_then(|s|s.to_str()).unwrap_or("");
    let required_name=Path::new(&required).file_name().and_then(|s|s.to_str()).unwrap_or(&required);
    if !selected_name.eq_ignore_ascii_case(required_name) {
        return Err(format!(
            "This Krita preset needs '{required_name}', but you selected '{selected_name}'."
        ));
    }
    let raw_resource=fs::read(resource).map_err(|e|e.to_string())?;
    let data=fs::read(path).map_err(|e|e.to_string())?;
    let img=decode_brush_bytes(&data).map_err(|e|format!("KPP preview PNG: {e}"))?;
    let xml=png_text_chunks(&data).get("preset").cloned().ok_or("KPP has no preset metadata")?;
    let mut draft=parse_krita_preset_xml(&xml,Some(icon_from_image(img)),path,|wanted|{
        let wanted_name=Path::new(wanted).file_name().and_then(|s|s.to_str()).unwrap_or(wanted);
        if wanted_name.eq_ignore_ascii_case(required_name) {
            Some(raw_resource.clone())
        } else {
            read_krita_resource_near(path,wanted)
        }
    })?;
    draft.auxiliary_resource_path=Some(resource.to_path_buf());
    Ok(vec![draft])
}

fn import_kpp_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let data=fs::read(path).map_err(|e|e.to_string())?;
    Ok(vec![parse_kpp_bytes(&data,path)?])
}

fn find_nearby_resource(root:&Path,file:&std::ffi::OsStr,max_depth:usize)->Option<Vec<u8>>{
    fn walk(dir:&Path,file:&std::ffi::OsStr,depth:usize,max_depth:usize,seen:&mut usize)->Option<Vec<u8>>{
        if depth>max_depth || *seen>4096 {return None}
        let entries=fs::read_dir(dir).ok()?;
        for entry in entries.flatten() {
            *seen+=1;
            if *seen>4096 {return None}
            let path=entry.path();
            if path.is_file() && path.file_name().is_some_and(|name|
                name.to_string_lossy().eq_ignore_ascii_case(&file.to_string_lossy()))
            {
                if let Ok(bytes)=fs::read(&path){return Some(bytes)}
            }
            if path.is_dir() {
                if let Some(bytes)=walk(&path,file,depth+1,max_depth,seen){return Some(bytes)}
            }
        }
        None
    }
    let mut seen=0usize;
    walk(root,file,0,max_depth,&mut seen)
}

fn read_krita_resource_near(source_path:&Path,filename:&str)->Option<Vec<u8>>{
    let file=Path::new(filename).file_name()?.to_owned();
    let parent=source_path.parent().unwrap_or(Path::new("."));
    let mut candidates=vec![
        parent.join(&file),
        parent.join("brushes").join(&file),
        parent.join("resources").join(&file),
    ];
    if let Some(up)=parent.parent(){
        candidates.push(up.join("brushes").join(&file));
        candidates.push(up.join("resources").join("brushes").join(&file));
    }
    if let Some(appdata)=std::env::var_os("APPDATA"){
        candidates.push(PathBuf::from(&appdata).join("krita").join("brushes").join(&file));
        candidates.push(PathBuf::from(appdata).join("krita").join("resources").join("brushes").join(&file));
    }
    if let Some(local)=std::env::var_os("LOCALAPPDATA"){
        candidates.push(PathBuf::from(&local).join("krita").join("brushes").join(&file));
        candidates.push(PathBuf::from(local).join("krita").join("resources").join("brushes").join(&file));
    }
    if let Some(bytes)=candidates.into_iter().find_map(|p|fs::read(p).ok()){
        return Some(bytes);
    }

    // Extracted Krita packs often keep paintoppresets/ and brushes/ as siblings.
    // Search a tightly bounded nearby tree so users do not have to manually
    // locate every GBR/GIH dependency.
    if let Some(bytes)=find_nearby_resource(parent,&file,2){return Some(bytes)}
    if let Some(up)=parent.parent(){
        if let Some(bytes)=find_nearby_resource(up,&file,2){return Some(bytes)}
    }
    None
}

fn parse_kpp_bytes(data:&[u8],source_path:&Path)->Result<ImportedBrushDraft,String>{
    let img=decode_brush_bytes(data).map_err(|e|format!("KPP preview PNG: {e}"))?;
    let icon=Some(icon_from_image(img));
    let text=png_text_chunks(data);
    let xml=text.get("preset").cloned().ok_or("KPP has no preset metadata")?;
    parse_krita_preset_xml(&xml,icon,source_path,|name|read_krita_resource_near(source_path,name))
}

fn parse_krita_preset_xml<F>(
    xml:&str,
    icon:Option<IconImage>,
    source_path:&Path,
    mut resolve_resource:F,
)->Result<ImportedBrushDraft,String>
where F:FnMut(&str)->Option<Vec<u8>>
{
    let doc=roxmltree::Document::parse(xml).map_err(|e|format!("KPP preset XML: {e}"))?;
    let root=doc.descendants().find(|n|n.has_tag_name("Preset")).ok_or("KPP Preset element missing")?;
    let name=root.attribute("name")
        .unwrap_or_else(||source_path.file_stem().and_then(|s|s.to_str()).unwrap_or("Krita Brush"))
        .replace('_'," ");
    let paintop=root.attribute("paintopid").unwrap_or("paintbrush").to_owned();

    let mut params=HashMap::<String,String>::new();
    for n in doc.descendants().filter(|n|n.has_tag_name("param")) {
        let Some(k)=n.attribute("name") else {continue};
        let raw=n.text().unwrap_or("");
        let value=if n.attribute("type")==Some("bytearray") {
            base64::engine::general_purpose::STANDARD
                .decode(raw.split_whitespace().collect::<String>())
                .ok()
                .map(|bytes|String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default()
        } else {
            raw.to_owned()
        };
        params.insert(k.to_owned(),value);
    }

    // Some modern KPPs embed resource data directly in the preset XML.
    let mut tips=Vec::new();
    for r in doc.descendants().filter(|n|n.has_tag_name("resource")).take(MAX_TIPS) {
        let rtype=r.attribute("type").unwrap_or("");
        if !rtype.to_ascii_lowercase().contains("brush") {continue}
        let filename=r.attribute("filename").or_else(||r.attribute("name")).unwrap_or("");
        let raw=r.text().and_then(|t|
            base64::engine::general_purpose::STANDARD
                .decode(t.split_whitespace().collect::<String>()).ok());
        if let Some(raw)=raw {
            tips.extend(tips_from_resource(filename,&raw));
        }
    }

    let mut spacing=0.10_f32;
    let mut angle_deg=0.0_f32;
    let mut auto_hardness=0.90_f32;
    let mut auto_ratio=1.0_f32;
    let mut default_size=30.0_f32;
    let mut tip_scale=1.0_f32;
    let mut brush_type="auto_brush".to_owned();
    let mut definition_resource=String::new();

    if let Some(def)=params.get("brush_definition") {
        let cleaned=def.replace("<!DOCTYPE BrushTip>", "");
        if let Ok(bdoc)=roxmltree::Document::parse(cleaned.trim()) {
            if let Some(brush)=bdoc.descendants().find(|n|n.has_tag_name("Brush")) {
                brush_type=brush.attribute("type").unwrap_or("auto_brush").to_ascii_lowercase();
                // IMPORTANT: this is the real brush-tip spacing. SpacingValue is
                // a dynamics multiplier and must never replace it.
                if let Some(v)=brush.attribute("spacing").and_then(|v|v.parse::<f32>().ok()) {
                    spacing=v.clamp(0.005,2.0);
                }
                tip_scale=brush.attribute("scale").and_then(|v|v.parse::<f32>().ok())
                    .unwrap_or(1.0).clamp(0.05,8.0);
                angle_deg=brush.attribute("angle").and_then(|v|v.parse::<f32>().ok())
                    .map(|r|r.to_degrees()).unwrap_or(0.0);
                definition_resource=brush.attribute("filename").unwrap_or("").trim().to_owned();
                if let Some(mask)=brush.descendants().find(|n|n.has_tag_name("MaskGenerator")) {
                    let h=mask.attribute("hfade").and_then(|v|v.parse::<f32>().ok()).unwrap_or(0.9);
                    let v=mask.attribute("vfade").and_then(|v|v.parse::<f32>().ok()).unwrap_or(h);
                    auto_hardness=((h+v)*0.5).clamp(0.02,0.999);
                    auto_ratio=mask.attribute("ratio").and_then(|v|v.parse::<f32>().ok())
                        .unwrap_or(1.0).clamp(0.05,1.0);
                    default_size=mask.attribute("diameter").and_then(|v|v.parse::<f32>().ok())
                        .unwrap_or(30.0).clamp(1.0,2000.0);
                }
            }
        }
    }

    let opacity=find_number_in_params(&params,&["OpacityValue","opacity"])
        .map(|v|if v>1.0{v/100.0}else{v}).unwrap_or(1.0).clamp(0.05,1.0);
    let flow=find_number_in_params(&params,&["FlowValue","flow"])
        .map(|v|if v>1.0{v/100.0}else{v}).unwrap_or(1.0).clamp(0.02,1.0);

    let pressure_size=params.get("PressureSize").is_some_and(|v|is_truthy(v));
    let size_sensor=params.get("SizeSensor").map(String::as_str).unwrap_or("");
    let size_pressure=pressure_size && size_sensor.to_ascii_lowercase().contains("pressure");

    let pressure_opacity=params.get("PressureOpacity").is_some_and(|v|is_truthy(v));
    let opacity_sensor=params.get("OpacitySensor").map(String::as_str).unwrap_or("");
    let opacity_pressure=if pressure_opacity
        && opacity_sensor.to_ascii_lowercase().contains("pressure"){1.0}else{0.0};

    let pressure_rotation=params.get("PressureRotation").is_some_and(|v|is_truthy(v));
    let rotation_sensor=params.get("RotationSensor").map(String::as_str).unwrap_or("").to_ascii_lowercase();
    let follow_stroke=pressure_rotation && rotation_sensor.contains("drawingangle");

    // Krita's own setPaintOpScatter() writes ScatterValue AND toggles
    // PressureScatter based on whether the value is non-zero. Old presets can
    // retain a stale ScatterValue while PressureScatter=false. Applying that
    // stale value was the cause of imported ink strokes wandering into dots.
    let pressure_scatter=params.get("PressureScatter").is_some_and(|v|is_truthy(v));
    let scatter=if pressure_scatter {
        find_number_in_params(&params,&["ScatterValue"]).unwrap_or(0.0).clamp(0.0,3.0)
    } else {
        0.0
    };

    if tips.is_empty() && brush_type!="auto_brush" {
        let required=params.get("requiredBrushFile")
            .map(|s|s.trim()).filter(|s|!s.is_empty())
            .unwrap_or(definition_resource.trim());
        if !required.is_empty() {
            if let Some(raw)=resolve_resource(required) {
                tips.extend(tips_from_resource(required,&raw));
            }
            if tips.is_empty() {
                return Err(format!(
                    "Krita brush '{name}' needs the external tip '{required}'. \
Put that .gih/.gbr beside the .kpp, keep the original 'brushes' folder next to \
'paintoppresets', or import the complete Krita .bundle. Stick will not replace \
a missing real tip with a fake round brush."
                ));
            }
        } else {
            return Err(format!(
                "Krita brush '{name}' uses '{brush_type}' but contains no readable brush tip. \
Stick refused the old round-tip fallback because it changes the brush."
            ));
        }
    }

    if tips.is_empty() {
        // auto_brush is self-contained: rebuild the actual generated mask from
        // the KPP brush_definition instead of substituting a generic hard dot.
        let tip=if auto_ratio<0.96 {
            elliptical_tip(128,auto_hardness,auto_ratio,angle_deg)
        } else {
            round_tip(128,auto_hardness)
        };
        tips.push(tip);
    }

    let note=if brush_type=="auto_brush" {
        format!(
            "Krita {paintop} auto-brush mapped from brush_definition: spacing {:.1}%, pressure size {}, pressure opacity {}, scatter {:.2}.",
            spacing*100.0,size_pressure,opacity_pressure>0.0,scatter
        )
    } else {
        format!(
            "Krita {paintop} {brush_type} imported with its real brush-tip resource; spacing {:.1}% and scale {:.2} preserved.",
            spacing*100.0,tip_scale
        )
    };

    Ok(ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
        suggested_name:name,source_format:"Krita .kpp".into(),source_path:source_path.to_path_buf(),
        tips,icon,default_size:(default_size*tip_scale).clamp(1.0,2000.0),
        spacing,opacity,flow,size_pressure:if size_pressure{1.0}else{0.0},
        opacity_pressure,angle_deg,follow_stroke,scatter,random_tip:false,tip_scale,
        render_mode:if brush_type=="auto_brush" {
            CustomBrushRenderMode::Continuous
        } else {
            CustomBrushRenderMode::Stamp
        },
        auxiliary_resource_path:None,
        compatibility_note:note,
    })
}

fn import_krita_bundle(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let bytes=fs::read(path).map_err(|e|e.to_string())?;
    let cursor=Cursor::new(bytes);
    let mut zip=zip::ZipArchive::new(cursor).map_err(|e|format!("Krita bundle: {e}"))?;

    // Read the bundle once so every .kpp can resolve its sibling brush
    // resources (GBR/GIH/images) from the same archive.
    let mut entries=Vec::<(String,Vec<u8>)>::new();
    let mut expanded = 0u64;
    for i in 0..zip.len() {
        let mut file=zip.by_index(i).map_err(|e|e.to_string())?;
        if file.is_dir(){continue}
        let name=file.name().replace('\\',"/");
        let remaining = MAX_BRUSH_INPUT_BYTES.saturating_sub(expanded).min(MAX_BRUSH_MEMBER_BYTES);
        if file.size() > remaining { return Err("Krita bundle exceeds safe expanded size.".into()); }
        let mut data=Vec::new();
        file.by_ref().take(remaining + 1).read_to_end(&mut data).map_err(|e|e.to_string())?;
        if data.len() as u64 > remaining { return Err("Krita bundle exceeds safe expanded size.".into()); }
        expanded += data.len() as u64;
        entries.push((name,data));
    }

    let mut out=Vec::new();
    for (entry_name,data) in entries.iter()
        .filter(|(name,_)|name.to_ascii_lowercase().ends_with(".kpp"))
        .take(MAX_IMPORT_BRUSHES)
    {
        let pseudo=PathBuf::from(entry_name);
        let parsed=parse_krita_preset_xml(
            &png_text_chunks(data).get("preset").cloned().unwrap_or_default(),
            decode_brush_bytes(data).ok().map(icon_from_image),
            &pseudo,
            |wanted|{
                let wanted_name=Path::new(wanted).file_name()
                    .and_then(|s|s.to_str()).unwrap_or(wanted);
                entries.iter().find(|(name,_)|{
                    Path::new(name).file_name().and_then(|s|s.to_str())
                        .is_some_and(|n|n.eq_ignore_ascii_case(wanted_name))
                }).map(|(_,bytes)|bytes.clone())
            }
        );
        if let Ok(mut draft)=parsed {
            draft.source_path=path.to_path_buf();
            draft.source_format="Krita .bundle".into();
            out.push(draft);
        }
    }
    if out.is_empty(){return Err("Krita bundle contains no readable brush presets/resources".into())}
    Ok(out)
}

fn import_myb_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let limit=crate::hokusai_engine::MAX_MYB_BYTES;
    let file=fs::File::open(path).map_err(|e|e.to_string())?;
    if file.metadata().map_err(|e|e.to_string())?.len()>limit {
        return Err("MyPaint preset exceeds the 4 MiB limit.".into());
    }
    let mut bytes=Vec::new();
    file.take(limit+1).read_to_end(&mut bytes).map_err(|e|e.to_string())?;
    parse_myb_bytes(&bytes,path)
}

fn parse_myb_bytes(bytes:&[u8],path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    if bytes.len() as u64 > crate::hokusai_engine::MAX_MYB_BYTES {
        return Err("MyPaint preset exceeds the 4 MiB limit.".into());
    }
    let v:serde_json::Value=serde_json::from_slice(bytes).map_err(|e|format!("MyPaint .myb: {e}"))?;
    let settings=v.get("settings").filter(|s|s.is_object()).ok_or("MyPaint preset is missing its settings")?;
    let setting=|name:&str|settings.get(name);
    let base=|name:&str,default:f32|setting(name).and_then(|x|x.get("base_value"))
        .and_then(|x|x.as_f64()).map(|x|x as f32).unwrap_or(default);
    let has_pressure=|name:&str|setting(name).and_then(|x|x.get("inputs"))
        .and_then(|x|x.get("pressure")).is_some();
    let opaque=(base("opaque",1.0)*base("opaque_multiply",1.0)).clamp(0.03,1.0);
    let hardness=base("hardness",0.8).clamp(0.0,0.999);
    let dabs=base("dabs_per_actual_radius",0.0)
        .max(base("dabs_per_basic_radius",4.0)).max(0.5);
    let default_size=(2.0*base("radius_logarithmic",2.0).exp()).clamp(1.0,2000.0);
    let ratio=base("elliptical_dab_ratio",1.0).abs().clamp(0.05,1.0);
    let angle=base("elliptical_dab_angle",0.0);
    let scatter=base("offset_by_random",0.0).abs().clamp(0.0,3.0);
    let size_pressure=if has_pressure("radius_logarithmic"){1.0}else{0.0};
    let opacity_pressure=if has_pressure("opaque")||has_pressure("opaque_multiply"){1.0}else{0.0};
    let tip=if ratio<0.98 {
        elliptical_tip(128,hardness,ratio,angle)
    } else {
        round_tip(128,hardness)
    };
    Ok(vec![ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:if base("eraser",0.0)>0.01 || base("lock_alpha",0.0)>0.01 {0.0}else{base("smudge",0.0).clamp(0.0,1.0)},smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
        suggested_name:path.file_stem().and_then(|s|s.to_str()).unwrap_or("MyPaint Brush").to_owned(),
        source_format:"Krita / MyPaint .myb".into(),source_path:path.to_path_buf(),
        tips:vec![tip],icon:None,default_size,
        spacing:(0.5/dabs).clamp(0.02,0.5),
        opacity:opaque,flow:1.0,size_pressure,opacity_pressure,angle_deg:angle,
        follow_stroke:ratio<0.98,scatter,random_tip:false,tip_scale:1.0,
        render_mode:CustomBrushRenderMode::Continuous,
        auxiliary_resource_path:None,
        compatibility_note:format!(
            "MyPaint mapped: hardness {:.0}%, spacing {:.1}%, elliptic ratio {:.2}, scatter {:.2}, pressure size {}, pressure opacity {}.",
            hardness*100.0,(0.5/dabs).clamp(0.02,0.5)*100.0,ratio,scatter,
            size_pressure>0.0,opacity_pressure>0.0),
    }])
}

fn import_sut_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let flags=OpenFlags::SQLITE_OPEN_READ_ONLY|OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let con=Connection::open_with_flags(path,flags).map_err(|e|format!("Clip Studio .sut: {e}"))?;
    let tables:Vec<String>={
        let mut st=con.prepare("SELECT name FROM sqlite_master WHERE type='table'").map_err(|e|e.to_string())?;
        let rows=st.query_map([],|r|r.get::<_,String>(0)).map_err(|e|e.to_string())?;
        let mut names=Vec::new();
        for row in rows { if let Ok(name)=row { names.push(name); } }
        names
    };
    if !tables.iter().any(|x|x=="Variant"){return Err("Clip Studio file has no Variant table".into())}

    // A .sut can contain init/current variants. The old importer always took
    // row #1, which makes unrelated CSP brushes collapse to similar defaults.
    // Follow Node.NodeVariantID to the actual active brush variant instead.
    let node_info:Option<(String,Value)>=if tables.iter().any(|x|x=="Node"){
        con.query_row(
            "SELECT COALESCE(NodeName,''), NodeVariantID
             FROM Node
             WHERE NodeVariantID IS NOT NULL
             LIMIT 1",
            [],
            |r|Ok((r.get::<_,String>(0)?,r.get::<_,Value>(1)?))
        ).ok()
    }else{None};
    let name=node_info.as_ref().map(|(n,_)|n.clone())
        .filter(|n|!n.trim().is_empty())
        .unwrap_or_else(||path.file_stem().and_then(|s|s.to_str())
            .unwrap_or("Clip Studio Brush").to_owned());
    let variant=if let Some((_,variant_id))=node_info.as_ref() {
        row_map_where(&con,"Variant","VariantID",variant_id)
            .or_else(|_|first_row_map(&con,"Variant"))?
    } else {
        first_row_map(&con,"Variant")?
    };

    let num=|k:&str,d:f32|value_f32(variant.get(k)).unwrap_or(d);
    let bool_num=|k:&str|num(k,0.0)>0.5;
    let opacity=(num("Opacity",100.0)/100.0).clamp(0.05,1.0);
    let flow=(num("BrushFlow",100.0)/100.0).clamp(0.02,1.0);
    let auto=num("BrushAutoIntervalType",0.0) as i32;
    let spacing=if auto==0{(num("BrushInterval",10.0)/100.0).clamp(0.01,2.0)}
        else{match auto{1=>0.05,2=>0.10,3=>0.25,_=>0.10}};
    let mut rotation=num("BrushRotation",0.0);
    if bool_num("BrushVerticalThicknes"){rotation+=90.0;}
    let follow_stroke=(num("BrushRotationEffector",1.0) as i32 & 0x02)!=0;
    let hardness=(num("BrushHardness",100.0)/100.0).clamp(0.02,0.999);
    let roundness=(num("BrushThickness",100.0)/100.0).clamp(0.05,1.0);
    let size_pressure=if csp_effector_uses_pressure(variant.get("BrushSizeEffector")){1.0}else{0.0};
    let opacity_pressure=if csp_effector_uses_pressure(variant.get("BrushOpacityEffector")){1.0}else{0.0};

    let mut tips=Vec::new();
    let mut icon=None;
    let uses_material_tip=bool_num("BrushUsePatternImage");
    if uses_material_tip && tables.iter().any(|x|x=="MaterialFile") {
        if let Ok(mut st)=con.prepare("SELECT FileData FROM MaterialFile WHERE FileData IS NOT NULL") {
            if let Ok(rows)=st.query_map([],|r|r.get::<_,Vec<u8>>(0)) {
                for row in rows.filter_map(Result::ok).take(MAX_TIPS) {
                    if let Some(png)=find_first_png(&row) {
                        if let Ok(img)=decode_brush_bytes(png) {
                            if icon.is_none(){icon=Some(icon_from_image(img.clone()));}
                            tips.push(tip_from_image(&img));
                        }
                    }
                }
            }
        }
    }
    let has_embedded_tip=!tips.is_empty();

    let spray=bool_num("BrushUseSpray");
    let mut scatter=0.0;
    let mut tip_scale=1.0;
    if spray {
        let particle=num("BrushSpraySize",100.0).max(1.0);
        let area=num("BrushSize",30.0).max(1.0);
        tip_scale=(particle/100.0).clamp(0.05,4.0);
        scatter=(area/(particle.max(1.0)*2.0)).clamp(0.0,3.0);
    }
    if tips.is_empty(){
        let tip=if roundness<0.97 {
            elliptical_tip(128,hardness,roundness,rotation)
        } else {
            round_tip(128,hardness)
        };
        tips.push(tip);
    }

    Ok(vec![ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
        suggested_name:name,source_format:"Clip Studio Paint .sut".into(),source_path:path.to_path_buf(),
        tips,icon,default_size:num("BrushSize",30.0).clamp(1.0,2000.0),
        spacing,opacity,flow,size_pressure,opacity_pressure,angle_deg:rotation,
        follow_stroke,scatter,random_tip:num("BrushPatternOrderType",0.0) as i32==3,tip_scale,
        render_mode:if has_embedded_tip || spray {
            CustomBrushRenderMode::Stamp
        } else {
            CustomBrushRenderMode::Continuous
        },
        auxiliary_resource_path:None,
        compatibility_note:format!(
            "CSP active Variant mapped: spacing {:.0}%, hardness {:.0}%, roundness {:.0}%, material tip {}, spray {}, pressure size {}, pressure opacity {}.",
            spacing*100.0,hardness*100.0,roundness*100.0,has_embedded_tip,spray,
            size_pressure>0.0,opacity_pressure>0.0),
    }])
}
fn import_sutg_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    if fs::read(path).map(|b|b.starts_with(b"SQLite format 3\0")).unwrap_or(false) {
        return import_sut_file(path);
    }
    let bytes=fs::read(path).map_err(|e|e.to_string())?;
    if let Ok(mut zip)=zip::ZipArchive::new(Cursor::new(bytes)) {
        let mut out=Vec::new();
        for i in 0..zip.len() {
            if out.len()>=MAX_IMPORT_BRUSHES{break}
            let mut f=zip.by_index(i).map_err(|e|e.to_string())?;
            if !f.name().to_ascii_lowercase().ends_with(".sut"){continue}
            if f.size() > MAX_BRUSH_MEMBER_BYTES { return Err("Clip Studio brush archive member too large.".into()); }
            let mut buf=Vec::new();
            f.by_ref().take(MAX_BRUSH_MEMBER_BYTES + 1).read_to_end(&mut buf).map_err(|e|e.to_string())?;
            if buf.len() as u64 > MAX_BRUSH_MEMBER_BYTES { return Err("Clip Studio brush archive member too large.".into()); }
            let temp=std::env::temp_dir().join(format!("stick_sutg_{}_{}.sut",std::process::id(),i));
            fs::write(&temp,&buf).map_err(|e|e.to_string())?;
            if let Ok(mut brushes)=import_sut_file(&temp) {
                for b in &mut brushes {b.source_path=path.to_path_buf();b.source_format="Clip Studio Paint .sutg".into();}
                out.extend(brushes);
            }
            let _=fs::remove_file(temp);
        }
        if !out.is_empty(){return Ok(out)}
    }
    Err("Clip Studio .sutg could not be decoded into real .sut sub-tools. Export/import the individual .sut brush instead; Stick will not create a fake generic brush.".into())
}

fn row_map_where(
    con:&Connection,table:&str,column:&str,value:&Value
)->Result<HashMap<String,Value>,String>{
    let table=table.replace('"',"");
    let column=column.replace('"',"");
    let sql=format!("SELECT * FROM \"{table}\" WHERE \"{column}\"=?1 LIMIT 1");
    let mut st=con.prepare(&sql).map_err(|e|e.to_string())?;
    let names:Vec<String>=st.column_names().iter().map(|s|s.to_string()).collect();
    let mut rows=st.query([value]).map_err(|e|e.to_string())?;
    let Some(row)=rows.next().map_err(|e|e.to_string())? else{
        return Err("Requested Clip Studio Variant row was not found.".into())
    };
    let mut out=HashMap::new();
    for (i,name) in names.into_iter().enumerate(){
        if let Ok(v)=row.get::<_,Value>(i){out.insert(name,v);}
    }
    Ok(out)
}

fn first_row_map(con:&Connection,table:&str)->Result<HashMap<String,Value>,String>{
    let sql=format!("SELECT * FROM \"{}\" LIMIT 1",table.replace('"',""));
    let mut st=con.prepare(&sql).map_err(|e|e.to_string())?;
    let names:Vec<String>=st.column_names().iter().map(|s|s.to_string()).collect();
    let mut rows=st.query([]).map_err(|e|e.to_string())?;
    let Some(row)=rows.next().map_err(|e|e.to_string())? else{return Ok(HashMap::new())};
    let mut out=HashMap::new();
    for (i,name) in names.into_iter().enumerate() {
        if let Ok(v)=row.get::<_,Value>(i){out.insert(name,v);}
    }
    Ok(out)
}
fn csp_effector_uses_pressure(value:Option<&Value>)->bool{
    let Some(Value::Blob(blob))=value else{return false};
    if blob.len()<12{return false}
    let header=u32::from_be_bytes([blob[0],blob[1],blob[2],blob[3]]) as usize;
    if header<40 || header>blob.len(){return false}
    let enabled=i32::from_be_bytes([blob[8],blob[9],blob[10],blob[11]]);
    enabled&0x10!=0
}

fn value_f32(v:Option<&Value>)->Option<f32>{
    match v?{Value::Integer(x)=>Some(*x as f32),Value::Real(x)=>Some(*x as f32),Value::Text(s)=>s.parse().ok(),_=>None}
}

fn import_blend_file(path:&Path)->Result<Vec<ImportedBrushDraft>,String>{
    let result=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
        let blend_bytes=fs::read(path).map_err(|e|format!("Blender .blend read: {e}"))?;
        let png_sig=b"\x89PNG\r\n\x1a\n";
        let embedded_png_count=blend_bytes.windows(png_sig.len()).filter(|w|*w==png_sig).count();
        let packed_texture=if embedded_png_count==1 {
            find_first_png(&blend_bytes).and_then(|png|decode_brush_bytes(png).ok())
        } else {None};
        let blend=blend::Blend::from_path(path).map_err(|e|format!("Blender .blend: {e:?}"))?;
        let mut out=Vec::new();

        let safe_i8=|inst:&blend::Instance<'_>,field:&str,default:i8| -> i8 {
            if !inst.is_valid(field){return default}
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inst.get_i8(field)))
                .unwrap_or(default)
        };
        let is_gp_draw_brush=|brush:&blend::Instance<'_>|->bool{
            if !brush.is_valid("gpencil_settings"){return false}
            let gp=match std::panic::catch_unwind(
                std::panic::AssertUnwindSafe(||brush.get("gpencil_settings"))) {
                Ok(settings)=>settings,
                Err(_)=>return false,
            };
            if !gp.is_valid("draw_strength") && !gp.is_valid("flag"){return false}
            let gp_type=if brush.is_valid("gpencil_brush_type"){
                safe_i8(brush,"gpencil_brush_type",0)
            }else{
                safe_i8(brush,"gpencil_tool",0)
            };
            gp_type==0
        };

        // Asset-browser .blend packs commonly contain normal Blender helper
        // brushes in addition to the brush the artist actually distributed.
        // Musubibi's Crayon is one such pack: importing every BR datablock
        // makes Airbrush/internal tools appear beside Crayon and they collapse
        // to near-identical results. If at least one Brush is explicitly marked
        // as a Blender Asset, import only asset-marked Brush datablocks.
        let is_asset_brush=|brush:&blend::Instance<'_>|->bool{
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
                if !brush.is_valid("id"){return false}
                let id=brush.get("id");
                if !id.is_valid("asset_data"){return false}
                let asset=id.get("asset_data");
                // catalog_simple_name is a fixed char[64] in Blender's
                // AssetMetaData DNA, so reading it is a reliable pointer probe
                // even when optional author/description pointers are null.
                if asset.is_valid("catalog_simple_name"){
                    let _=asset.get_string("catalog_simple_name");
                    true
                }else{false}
            })).unwrap_or(false)
        };
        let has_explicit_assets=blend.instances_with_code(*b"BR")
            .any(|b|is_gp_draw_brush(&b)&&is_asset_brush(&b));
        let has_custom_icon=|brush:&blend::Instance<'_>|->bool{
            if !brush.is_valid("icon_filepath"){return false}
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
                !brush.get_string("icon_filepath")
                    .trim_matches(char::from(0)).trim().is_empty()
            })).unwrap_or(false)
        };
        // Blender 3.6 brush-pack files often save the whole startup Brush list
        // and do not set ID.asset_data at all. Musubibi's file has 74 BR
        // datablocks, but the distributed Crayon is the one carrying a custom
        // icon/thumbnail path. If explicit Asset metadata is unavailable and
        // the file provides custom-icon brushes, treat those as pack entries
        // instead of importing Blender's factory Airbrush/Ink/Marker/etc.
        let has_custom_icon_brush=blend.instances_with_code(*b"BR")
            .any(|b|is_gp_draw_brush(&b)&&has_custom_icon(&b));

        for (index,brush) in blend.instances_with_code(*b"BR").enumerate() {
            if out.len()>=MAX_IMPORT_BRUSHES{break}
            if !is_gp_draw_brush(&brush){continue}
            if has_explicit_assets && !is_asset_brush(&brush){continue}
            if !has_explicit_assets && has_custom_icon_brush && !has_custom_icon(&brush){continue}

            let safe_f32=|inst:&blend::Instance<'_>,field:&str,default:f32| -> f32 {
                if !inst.is_valid(field){return default}
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inst.get_f32(field)))
                    .unwrap_or(default)
            };
            let safe_i32=|inst:&blend::Instance<'_>,field:&str,default:i32| -> i32 {
                if !inst.is_valid(field){return default}
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inst.get_i32(field)))
                    .unwrap_or(default)
            };
            let safe_i16=|inst:&blend::Instance<'_>,field:&str,default:i16| -> i16 {
                if !inst.is_valid(field){return default}
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inst.get_i16(field)))
                    .unwrap_or(default)
            };
            let safe_f32_vec=|inst:&blend::Instance<'_>,field:&str| -> Vec<f32> {
                if !inst.is_valid(field){return Vec::new()}
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inst.get_f32_vec(field)))
                    .unwrap_or_default()
            };

            // Candidate pre-pass already proved this is a real Grease Pencil
            // DRAW brush. Fetch the settings once more for the detailed mapping.
            let gp=match std::panic::catch_unwind(
                std::panic::AssertUnwindSafe(||brush.get("gpencil_settings"))) {
                Ok(settings)=>settings,
                Err(_)=>continue,
            };

            let raw_name=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||{
                brush.get("id").get_string("name")
            })).unwrap_or_else(|_|format!("BRBrush {}",index+1));
            let name=raw_name.strip_prefix("BR").unwrap_or(&raw_name).trim().to_owned();

            let size=safe_i32(&brush,"size",30).clamp(1,5000);
            let alpha=safe_f32(&brush,"alpha",1.0).clamp(0.05,1.0);
            let raw_flow=safe_f32(&brush,"flow",1.0);
            let flow=(if raw_flow<=0.001{1.0}else{raw_flow}).clamp(0.02,1.0);
            let spacing=(safe_i32(&brush,"spacing",10) as f32/100.0).clamp(0.01,2.0);

            let gp_strength=safe_f32(&gp,"draw_strength",1.0).clamp(0.02,1.0);
            let jitter=safe_f32(&gp,"draw_jitter",
                safe_f32(&brush,"jitter",0.0)).clamp(0.0,3.0);
            let hardness=safe_f32(&gp,"hardness",
                safe_f32(&brush,"hardness",0.9)).clamp(0.02,0.999);
            let angle=safe_f32(&gp,"draw_angle",0.0).to_degrees();
            let angle_factor=safe_f32(&gp,"draw_angle_factor",0.0).abs().clamp(0.0,1.0);
            let mut aspect=safe_f32_vec(&gp,"aspect");
            if aspect.len()<2 {aspect=safe_f32_vec(&gp,"aspect_ratio");}
            let aspect_ratio=if aspect.len()>=2 {
                let a=aspect[0].abs().max(0.01);
                let b=aspect[1].abs().max(0.01);
                (a.min(b)/a.max(b)).clamp(0.08,1.0)
            } else {
                (safe_f32(&brush,"tip_scale_x",1.0).abs()*(1.0-angle_factor*0.55))
                    .clamp(0.08,1.0)
            };
            let smooth=safe_f32(&gp,"draw_smoothfac",
                safe_f32(&gp,"active_smooth",
                    safe_f32(&brush,"smooth_stroke_factor",0.0))).clamp(0.0,1.0);
            let smooth_level=safe_i32(&gp,"draw_smoothlvl",0).max(0);
            let subdivision=safe_i32(&gp,"draw_subdivide",0).max(0);
            let random_pressure=safe_f32(&gp,"draw_random_press",0.0).abs().clamp(0.0,1.0);
            let random_gp_strength=safe_f32(&gp,"draw_random_strength",0.0).abs().clamp(0.0,1.0);
            let uv_random=safe_f32(&gp,"uv_random",0.0).abs().clamp(0.0,1.0);
            let input_samples=safe_i32(&gp,"input_samples",
                safe_i32(&brush,"input_samples",1)).max(1);
            let gp_flags=safe_i32(&gp,"flag",0) as u32;
            let size_pressure=if gp_flags&(1<<0)!=0{1.0}else{0.0};
            let opacity_pressure=if gp_flags&(1<<1)!=0{1.0}else{0.0};
            let pressure_jitter=gp_flags&(1<<2)!=0;

            // Grease Pencil materials can change a brush from a plain line
            // into textured/dot/square media. Preserve that distinction and
            // load external //relative stroke textures when the asset ships them.
            let mut material_mode=0i32; // 0=line, 1=dot, 2=square
            let mut material_texture_path=String::new();
            let mut material_texture_tip:Option<TipMask>=None;
            let mut material_texture_source:Option<PathBuf>=None;
            let mut texture_scale=1.0f32;
            let mut random_size=0.0f32;
            let mut random_strength=0.0f32;
            let mut random_rotation=0.0f32;
            if gp.is_valid("material") {
                if let Ok(material)=std::panic::catch_unwind(
                    std::panic::AssertUnwindSafe(||gp.get("material"))) {
                    if material.is_valid("gp_style") {
                        if let Ok(style)=std::panic::catch_unwind(
                            std::panic::AssertUnwindSafe(||material.get("gp_style"))) {
                            material_mode=safe_i32(&style,"mode",0);
                            random_size=safe_f32(&style,"random_size_factor",0.0).clamp(0.0,1.0);
                            random_strength=safe_f32(&style,"random_strength_factor",0.0).clamp(0.0,1.0);
                            random_rotation=safe_f32(&style,"random_rotation_factor",0.0).clamp(0.0,1.0);
                            let tex_scale=safe_f32_vec(&style,"texture_scale");
                            if !tex_scale.is_empty() {
                                texture_scale=tex_scale.iter().map(|v|v.abs())
                                    .filter(|v|*v>0.001).fold(1.0f32,|a,b|a.min(b))
                                    .clamp(0.05,8.0);
                            }
                            let stroke_style=safe_i16(&style,"stroke_style",0);
                            if stroke_style==1 && style.is_valid("sima") {
                                if let Ok(img)=std::panic::catch_unwind(
                                    std::panic::AssertUnwindSafe(||style.get("sima"))) {
                                    material_texture_path=std::panic::catch_unwind(
                                        std::panic::AssertUnwindSafe(||img.get_string("filepath")))
                                        .unwrap_or_default();
                                    if let Some((texture,texture_path))=
                                        blender_external_image(path,&material_texture_path) {
                                        material_texture_tip=Some(tip_from_image(&texture));
                                        material_texture_source=Some(texture_path);
                                    } else if let Some(texture)=packed_texture.clone() {
                                        // Many distributed Blender brush packs embed the
                                        // texture and retain the creator's dead absolute
                                        // filepath. Use the packed PNG when it is unambiguous.
                                        material_texture_tip=Some(tip_from_image(&texture));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let tip=if let Some(texture_tip)=material_texture_tip.clone() {
                texture_tip
            } else if material_mode==2 {
                square_tip(128,hardness)
            } else if aspect_ratio<0.97 {
                elliptical_tip(128,hardness,aspect_ratio,angle)
            } else {
                round_tip(128,hardness)
            };
            let textured=material_texture_tip.is_some();
            // Preserve more of Blender's per-brush dynamics in Stick's current
            // stamp model. Rotation/random-strength do not have dedicated
            // channels yet, but folding a small amount into spatial variation
            // prevents distinct crayon presets from rendering as one generic tip.
            let final_jitter=(jitter+random_size*0.35+random_pressure*0.20
                +uv_random*0.15+random_rotation*0.12+random_strength*0.08
                +random_gp_strength*0.08).clamp(0.0,3.0);
            let material_note=if !material_texture_path.is_empty() && !textured {
                format!(" texture '{}' was referenced but not found beside the .blend;",material_texture_path)
            } else if textured && material_texture_source.is_none() {
                " packed stroke texture loaded from the .blend;".to_owned()
            } else if textured {
                " external stroke texture loaded;".to_owned()
            } else {
                String::new()
            };

            out.push(ImportedBrushDraft{
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
                suggested_name:if name.is_empty(){format!("Blender GP Brush {}",index+1)}else{name},
                source_format:"Blender Grease Pencil Draw Brush .blend/.asset.blend".into(),
                source_path:path.to_path_buf(),tips:vec![tip],icon:None,default_size:size as f32,
                spacing,opacity:(alpha*gp_strength).clamp(0.05,1.0),flow,
                size_pressure,opacity_pressure,angle_deg:angle,
                follow_stroke:material_mode!=0,scatter:final_jitter,random_tip:false,
                tip_scale:texture_scale,
                render_mode:if material_mode!=0 || textured {
                    CustomBrushRenderMode::Stamp
                } else {
                    CustomBrushRenderMode::Continuous
                },
                auxiliary_resource_path:material_texture_source,
                compatibility_note:format!(
                    "Blender GP Draw mapped: {}px, spacing {:.0}%, strength {:.0}%, hardness {:.0}%, aspect {:.2}, angle-factor {:.2}, jitter {:.2}{}, material mode {}, random size {:.2}, strength {:.2}/{:.2}, rotation {:.2}, uv-random {:.2},{} smoothing {:.2} (level {}), subdivision {}, input samples {}.",
                    size,spacing*100.0,gp_strength*100.0,hardness*100.0,aspect_ratio,angle_factor,
                    final_jitter,if pressure_jitter{" + pressure"}else{""},material_mode,random_size,
                    random_strength,random_gp_strength,random_rotation,uv_random,material_note,
                    smooth,smooth_level,subdivision,input_samples),
            });
        }
        Ok::<_,String>(out)
    })).map_err(|_|"Blender asset parser rejected this .blend safely".to_string())??;

    if result.is_empty() {
        Err("No Grease Pencil DRAW brushes were found in this .blend. Sculpt/Mask/Fill/Erase Blender tools are intentionally not imported as drawing brushes.".into())
    } else {
        Ok(result)
    }
}
fn tips_from_resource(filename:&str,data:&[u8])->Vec<TipMask>{
    let ext=Path::new(filename).extension().and_then(|s|s.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str(){
        "gbr"=>parse_gbr(data,0).ok().map(|x|vec![x.1]).unwrap_or_default(),
        "gih"=>parse_gih_bytes(data,Path::new(filename)).ok()
            .and_then(|v|v.into_iter().next()).map(|d|d.tips).unwrap_or_default(),
        _=>tip_image_format(&ext).and_then(|format|decode_brush_bytes_with_format(data,format).ok())
            .map(|i|vec![tip_from_image(&i)]).unwrap_or_default(),
    }
}

fn png_text_chunks(data:&[u8])->HashMap<String,String>{
    let mut out=HashMap::new();
    if !data.starts_with(b"\x89PNG\r\n\x1a\n"){return out}
    let mut pos=8usize;
    while pos+12<=data.len() {
        let len=u32::from_be_bytes(data[pos..pos+4].try_into().unwrap()) as usize;
        if pos+12+len>data.len(){break}
        let typ=&data[pos+4..pos+8];
        let chunk=&data[pos+8..pos+8+len];
        if typ==b"tEXt" {
            if let Some(z)=chunk.iter().position(|&b|b==0) {
                out.insert(String::from_utf8_lossy(&chunk[..z]).to_string(),String::from_utf8_lossy(&chunk[z+1..]).to_string());
            }
        } else if typ==b"zTXt" {
            if let Some(z)=chunk.iter().position(|&b|b==0) {
                if chunk.get(z+1)==Some(&0) {
                    let mut dec=ZlibDecoder::new(&chunk[z+2..]);
                    let mut text=String::new();
                    if dec.read_to_string(&mut text).is_ok(){out.insert(String::from_utf8_lossy(&chunk[..z]).to_string(),text);}
                }
            }
        } else if typ==b"iTXt" {
            if let Some(z)=chunk.iter().position(|&b|b==0) {
                let key=String::from_utf8_lossy(&chunk[..z]).to_string();
                if z+3<chunk.len() {
                    let compressed=chunk[z+1]==1;
                    let mut p=z+3;
                    for _ in 0..2 {
                        if let Some(n)=chunk[p..].iter().position(|&b|b==0){p+=n+1}else{p=chunk.len();break}
                    }
                    if p<=chunk.len() {
                        if compressed {
                            let mut dec=ZlibDecoder::new(&chunk[p..]);let mut text=String::new();
                            if dec.read_to_string(&mut text).is_ok(){out.insert(key,text);}
                        } else {out.insert(key,String::from_utf8_lossy(&chunk[p..]).to_string());}
                    }
                }
            }
        }
        pos+=12+len;
    }
    out
}

fn find_number_in_params(map:&HashMap<String,String>,names:&[&str])->Option<f32>{
    for wanted in names {
        for (k,v) in map {
            if k.eq_ignore_ascii_case(wanted)||k.to_ascii_lowercase().ends_with(&wanted.to_ascii_lowercase()) {
                if let Some(x)=first_number(v){return Some(x)}
            }
        }
    }
    None
}
fn first_number(s:&str)->Option<f32>{
    let mut buf=String::new();let mut started=false;
    for c in s.chars() {
        if c.is_ascii_digit()||c=='.'||c=='-'||c=='+' {
            buf.push(c);started=true;
        } else if started {break}
    }
    buf.parse().ok()
}
fn is_truthy(v:&str)->bool{
    matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on")
}

fn find_png_images(data:&[u8],limit:usize)->Vec<&[u8]>{
    let mut out=Vec::new();
    let mut offset=0usize;
    while offset<data.len() && out.len()<limit {
        let Some(slice)=find_first_png(&data[offset..]) else {break};
        let absolute_start=data[offset..].as_ptr() as usize;
        let slice_start=slice.as_ptr() as usize;
        let rel=slice_start.saturating_sub(absolute_start);
        let start=offset.saturating_add(rel);
        let end=start.saturating_add(slice.len());
        if end>data.len() || end<=start {break}
        out.push(&data[start..end]);
        offset=end;
    }
    out
}

fn find_first_png(data:&[u8])->Option<&[u8]>{
    let sig=b"\x89PNG\r\n\x1a\n";
    let start=data.windows(sig.len()).position(|w|w==sig)?;
    let mut p=start+8;
    while p+12<=data.len() {
        let len=u32::from_be_bytes(data[p..p+4].try_into().ok()?) as usize;
        if p+12+len>data.len(){return None}
        let typ=&data[p+4..p+8];
        p+=12+len;
        if typ==b"IEND"{return Some(&data[start..p])}
    }
    None
}

fn tip_from_image(img:&DynamicImage)->TipMask{
    let rgba=img.to_rgba8();
    let has_alpha=rgba.pixels().any(|p|p[3]<250);
    let data=if has_alpha {
        rgba.pixels().map(|p|p[3]).collect()
    } else {
        img.to_luma8().pixels().map(|p|255u8.saturating_sub(p[0])).collect()
    };
    downsample_tip(TipMask{width:img.width(),height:img.height(),data})
}

fn downsample_tip(tip:TipMask)->TipMask{
    if tip.width<=MAX_TIP_SIDE&&tip.height<=MAX_TIP_SIDE{return tip}
    let Some(gray)=GrayImage::from_raw(tip.width,tip.height,tip.data) else{return round_tip(96,0.9)};
    let scale=MAX_TIP_SIDE as f32/tip.width.max(tip.height) as f32;
    let w=(tip.width as f32*scale).round().max(1.0) as u32;
    let h=(tip.height as f32*scale).round().max(1.0) as u32;
    let resized=image::imageops::resize(&gray,w,h,image::imageops::FilterType::Triangle);
    TipMask{width:w,height:h,data:resized.into_raw()}
}

fn icon_from_image(img:DynamicImage)->IconImage{
    let rgba=img.thumbnail(200,200).to_rgba8();
    IconImage{width:rgba.width(),height:rgba.height(),rgba:rgba.into_raw()}
}
fn load_icon(path:&Path)->Option<IconImage>{decode_brush_path(path).ok().map(icon_from_image)}
fn load_tip(path:&Path)->Option<TipMask>{
    let img=decode_brush_path(path).ok()?.to_luma8();
    Some(TipMask{width:img.width(),height:img.height(),data:img.into_raw()})
}

fn elliptical_tip(size:u32,hardness:f32,ratio:f32,angle_deg:f32)->TipMask{
    let size=size.max(8);let r=size as f32/2.0;let hard=hardness.clamp(0.0,0.999);
    let ratio=ratio.clamp(0.05,1.0);let a=angle_deg.to_radians();let (sin,cos)=a.sin_cos();
    let mut data=Vec::with_capacity((size*size) as usize);
    for y in 0..size {for x in 0..size {
        let dx=(x as f32+0.5-r)/r;let dy=(y as f32+0.5-r)/r;
        let xr=dx*cos+dy*sin;let yr=(-dx*sin+dy*cos)/ratio;
        let d=(xr*xr+yr*yr).sqrt();
        let alpha=if d<=hard{1.0}else{((1.0-d)/(1.0-hard)).clamp(0.0,1.0)};
        data.push((alpha*255.0).round() as u8);
    }}
    TipMask{width:size,height:size,data}
}

fn diamond_tip(size:u32,hardness:f32)->TipMask{
    let size=size.max(8);
    let hard=hardness.clamp(0.0,0.999);
    let mut data=Vec::with_capacity((size*size) as usize);
    for y in 0..size {for x in 0..size {
        let fx=((x as f32+0.5)/size as f32*2.0-1.0).abs();
        let fy=((y as f32+0.5)/size as f32*2.0-1.0).abs();
        let d=(fx+fy).clamp(0.0,2.0);
        let a=if d<=hard{1.0}else{((1.0-d)/(1.0-hard)).clamp(0.0,1.0)};
        data.push((a*255.0).round() as u8);
    }}
    TipMask{width:size,height:size,data}
}

fn square_tip(size:u32,hardness:f32)->TipMask{
    let size=size.max(8);
    let hard=hardness.clamp(0.0,0.999);
    let mut data=Vec::with_capacity((size*size) as usize);
    for y in 0..size { for x in 0..size {
        let fx=((x as f32+0.5)/size as f32*2.0-1.0).abs();
        let fy=((y as f32+0.5)/size as f32*2.0-1.0).abs();
        let d=fx.max(fy);
        let a=if d<=hard{1.0}else{((1.0-d)/(1.0-hard)).clamp(0.0,1.0)};
        data.push((a*255.0).round() as u8);
    }}
    TipMask{width:size,height:size,data}
}

fn blender_external_image(blend_path:&Path,raw:&str)->Option<(DynamicImage,PathBuf)>{
    let raw=raw.trim_matches(char::from(0)).trim();
    if raw.is_empty(){return None}
    let parent=blend_path.parent().unwrap_or(Path::new("."));
    let path=if let Some(relative)=raw.strip_prefix("//") {
        parent.join(relative.replace('\\',"/"))
    } else {
        let candidate=PathBuf::from(raw);
        if candidate.is_absolute(){candidate}else{parent.join(candidate)}
    };
    decode_brush_path(&path).ok().map(|image|(image,path))
}

fn round_tip(size:u32,hardness:f32)->TipMask{
    let size=size.max(8);let r=size as f32/2.0;let hard=hardness.clamp(0.0,0.999);
    let mut data=Vec::with_capacity((size*size) as usize);
    for y in 0..size {for x in 0..size {
        let dx=(x as f32+0.5-r)/r;let dy=(y as f32+0.5-r)/r;let d=(dx*dx+dy*dy).sqrt();
        let a=if d<=hard{1.0}else{((1.0-d)/(1.0-hard)).clamp(0.0,1.0)};
        data.push((a*255.0).round() as u8);
    }}
    TipMask{width:size,height:size,data}
}

// Content-addressed, application-owned PNGs. Separate brush IDs still own
// independent settings, original sources and icons. Deleting a brush never
// deletes a pool mask: other presets may reference it.
fn store_shared_mask(root:&Path,mask:&TipMask)->Result<PathBuf,String>{
    if !grain_mask_valid(mask){return Err("Invalid shared brush mask".into());}
    let pool=root.join("shared_masks_v1");
    fs::create_dir_all(&pool).map_err(|e|e.to_string())?;
    let name:String=mask_digest(mask).iter().map(|b|format!("{b:02x}")).collect();
    let dst=pool.join(format!("{name}.png"));
    let verify=|path:&Path|->Result<(),String>{
        let metadata=fs::symlink_metadata(path).map_err(|e|e.to_string())?;
        if !metadata.file_type().is_file(){return Err("Shared mask is not a regular file".into());}
        let old=load_tip(path).ok_or("Shared mask cannot be decoded")?;
        if old.width!=mask.width||old.height!=mask.height||old.data!=mask.data{
            return Err("Shared mask content mismatch".into());
        }
        Ok(())
    };
    match fs::symlink_metadata(&dst){
        Ok(_)=>{verify(&dst)?;return Ok(dst);}
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
        Err(e)=>return Err(e.to_string()),
    }
    let tmp=pool.join(format!("{}.tmp",pack_nonce()?));
    let result=(||{
        save_tip_png(mask,&tmp)?;
        // Atomically publish complete pixels. Concurrent writers with the
        // same digest have identical contents; an existing file is verified.
        match fs::rename(&tmp,&dst){
            Ok(())=>Ok(()),
            Err(e)=>if dst.exists(){verify(&dst)}else{Err(e.to_string())},
        }
    })();
    let _=fs::remove_file(&tmp);
    result?;
    Ok(dst)
}

fn save_tip_png(tip:&TipMask,path:&Path)->Result<(),String>{
    let gray=GrayImage::from_raw(tip.width,tip.height,tip.data.clone()).ok_or("Invalid tip image")?;
    gray.save_with_format(path,ImageFormat::Png).map_err(|e|e.to_string())
}
fn save_tip_preview_png(tip:&TipMask,path:&Path)->Result<(),String>{
    let mut rgba=Vec::with_capacity(tip.data.len()*4);
    for &a in &tip.data {rgba.extend_from_slice(&[20,20,20,a]);}
    let img=RgbaImage::from_raw(tip.width,tip.height,rgba).ok_or("Invalid tip preview")?;
    img.save_with_format(path,ImageFormat::Png).map_err(|e|e.to_string())
}
fn save_icon_png(icon:&IconImage,path:&Path)->Result<(),String>{
    let img=RgbaImage::from_raw(icon.width,icon.height,icon.rgba.clone()).ok_or("Invalid icon")?;
    img.save_with_format(path,ImageFormat::Png).map_err(|e|e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blender_asset_filter_policy_prefers_explicit_assets(){
        let keep=|has_assets:bool,is_asset:bool|!has_assets||is_asset;
        assert!(keep(false,false));
        assert!(keep(false,true));
        assert!(!keep(true,false));
        assert!(keep(true,true));
    }

    #[test]
    fn blender_pack_filter_prefers_custom_icons_when_asset_metadata_is_missing(){
        let keep=|has_assets:bool,is_asset:bool,has_custom_icons:bool,has_custom_icon:bool|{
            (!has_assets||is_asset) && (has_assets||!has_custom_icons||has_custom_icon)
        };
        assert!(keep(false,false,false,false));
        assert!(keep(false,false,true,true));
        assert!(!keep(false,false,true,false));
        assert!(keep(true,true,true,false));
        assert!(!keep(true,false,true,true));
    }

    #[test]
    fn supported_extensions_cover_requested_apps() {
        for ext in ["kpp","bundle","myb","gbr","gih","vbr","abr","sut","sutg","blend","brush","brushset","zip","afbrushes","brushpack"] {
            assert!(accepted_extensions().contains(&ext),"{ext}");
        }
    }

    fn temp_brush_path(ext: &str) -> PathBuf {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("stick-import-{}-{stamp}.{ext}", std::process::id()))
    }

    fn archive_fixture(ext: &str, members: &[(&str, &[u8])]) -> PathBuf {
        use std::io::Write;
        let path = temp_brush_path(ext);
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        for &(name, bytes) in members {
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn mixed_zip_preserves_abr_myb_and_named_image_tips() {
        // One legacy sampled ABR tip, 2 by 2 pixels at 8-bit depth.
        let mut record = vec![0; 4+2+1+8]; // misc, spacing, antialias and short bounds (v1)
        for bound in [0i32, 0, 2, 2] { record.extend(bound.to_be_bytes()); }
        record.extend(8u16.to_be_bytes());
        record.extend([0, 0, 64, 128, 255]); // raw compression and four mask pixels
        let mut abr = vec![0, 1, 0, 1, 0, 2]; // version, count, sampled entry
        abr.extend((record.len() as u32).to_be_bytes());
        abr.extend(record);
        let myb = br#"{"settings":{"radius_logarithmic":{"base_value":1.5}}}"#;
        let gray = b"P5\n2 1\n255\n\0\xff";
        let file = archive_fixture("zip", &[
            ("Presets/Ink.ABR", &abr), ("Presets/Soft.MYB", myb),
            ("Tips/Thin.PGM", gray), ("__MACOSX/Tips/._Thin.PGM", gray),
            ("Tips/Wide.PGM", gray), ("Presets/Bad.MYB", b"{}"),
        ]);
        let brushes = import_file(&file).unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(brushes.len(), 4);
        assert!(brushes.iter().all(|b| b.source_path == file));
        assert!(brushes[0].source_format.contains(".abr"));
        assert!(!brushes[0].tips[0].data.is_empty());
        assert_eq!(brushes[1].suggested_name, "Soft");
        assert!((brushes[1].default_size - 2.0 * 1.5f32.exp()).abs() < 0.001);
        assert_eq!(brushes[2].suggested_name, "Thin");
        assert_eq!(brushes[2].tips[0].data, [255, 0]);
        assert_eq!(brushes[3].suggested_name, "Wide");
    }

    #[test]
    fn procreate_uses_the_shape_mask_without_importing_previews_or_grain() {
        let img = DynamicImage::ImageLuma8(GrayImage::from_raw(3, 1, vec![0, 96, 255]).unwrap());
        let mut png = Cursor::new(Vec::new());
        img.write_to(&mut png, ImageFormat::Png).unwrap();
        let bytes = png.get_ref().as_slice();
        let file = archive_fixture("brushset", &[
            ("Ink/QuickLook/Thumbnail.png", bytes), ("Ink/Grain.png", bytes), ("Ink/Shape.png", bytes),
        ]);
        let brushes = import_file(&file).unwrap();
        fs::remove_file(file).unwrap();
        assert_eq!(brushes.len(), 1);
        assert_eq!(brushes[0].suggested_name, "Ink");
        assert_eq!(brushes[0].tips[0].data, [0, 96, 255]);
    }

    #[test]
    fn additional_image_types_work_as_files_and_packed_tips() {
        let pixels = image::RgbImage::from_raw(2, 1, vec![0,0,0, 255,255,255]).unwrap();
        for ext in ["tif", "tiff", "tga", "gif"] {
            assert!(accepted_extensions().contains(&ext));
            let mut bytes = Cursor::new(Vec::new());
            DynamicImage::ImageRgb8(pixels.clone()).write_to(&mut bytes, tip_image_format(ext).unwrap()).unwrap();
            let single = temp_brush_path(ext);
            fs::write(&single, bytes.get_ref()).unwrap();
            let packed = archive_fixture("zip", &[(&format!("Tips/Test.{ext}"), bytes.get_ref())]);
            for source in [single, packed] {
                let drafts = import_file(&source).unwrap();
                fs::remove_file(source).unwrap();
                assert_eq!(drafts[0].tips[0].data, [255,0], "{ext}");
            }
        }
    }

    #[test]
    fn a_krita_thumbnail_alone_is_never_installed_as_a_brush() {
        let path = temp_brush_path("kpp");
        DynamicImage::new_luma8(16, 16).save_with_format(&path, ImageFormat::Png).unwrap();
        let result = import_file(&path);
        fs::remove_file(path).unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn vbr_generated_circle_parses() {
        let text="GIMP-VBR\n1.0\nSoft Dot\n25\n16\n0.75\n1.0\n15\n";
        let draft=parse_vbr_text(text,Path::new("soft.vbr")).unwrap();
        assert_eq!(draft.suggested_name,"Soft Dot");
        assert!((draft.default_size-32.0).abs()<0.01);
        assert!((draft.spacing-0.25).abs()<0.001);
        assert_eq!(draft.tips.len(),1);
    }

    #[test]
    fn vbr_shaped_diamond_parses() {
        let text="GIMP-VBR\n1.5\nDiamond\nsquare\n20\n12\n2\n0.8\n1.0\n0\n";
        let draft=parse_vbr_text(text,Path::new("diamond.vbr")).unwrap();
        assert_eq!(draft.tips[0].width,128);
        assert!(draft.compatibility_note.contains("square"));
    }

    #[test]
    fn embedded_png_scanner_finds_multiple_images() {
        let a=DynamicImage::ImageRgba8(RgbaImage::from_pixel(12,12,image::Rgba([0,0,0,255])));
        let b=DynamicImage::ImageRgba8(RgbaImage::from_pixel(16,16,image::Rgba([255,255,255,255])));
        let mut pa=Cursor::new(Vec::new());
        let mut pb=Cursor::new(Vec::new());
        a.write_to(&mut pa,ImageFormat::Png).unwrap();
        b.write_to(&mut pb,ImageFormat::Png).unwrap();
        let mut blob=b"vendor-header".to_vec();
        blob.extend(pa.into_inner());
        blob.extend(b"middle");
        blob.extend(pb.into_inner());
        assert_eq!(find_png_images(&blob,8).len(),2);
    }

    #[test]
    fn mypaint_pressure_mappings_do_not_collapse_to_one_default() {
        let json=r#"{"settings":{
            "opaque":{"base_value":0.7,"inputs":{"pressure":[[0,0.2],[1,1.0]]}},
            "radius_logarithmic":{"base_value":2.0,"inputs":{}},
            "hardness":{"base_value":0.4},
            "dabs_per_basic_radius":{"base_value":2.0},
            "elliptical_dab_ratio":{"base_value":0.5},
            "elliptical_dab_angle":{"base_value":30.0},
            "offset_by_random":{"base_value":0.2}
        }}"#;
        let parsed:serde_json::Value=serde_json::from_str(json).unwrap();
        let settings=parsed.get("settings").unwrap();
        assert!(settings.get("opaque").unwrap().get("inputs").unwrap().get("pressure").is_some());
        assert!(settings.get("radius_logarithmic").unwrap().get("inputs").unwrap().get("pressure").is_none());
    }

    #[test]
    fn custom_id_prefix_is_project_safe() {
        let stroke=Stroke{
            points:vec![],color:[0,0,0,255],fill_color:None,base_width:10.0,is_vector:false,
            brush_preset:crate::project::KritaBrushPreset::GPenInk,opacity:1.0,
            brush_texture_id:Some("custom:abc123:stroke-token".into()),tip_shape:crate::project::BrushTipShape::Round,
        };
        assert_eq!(stroke_custom_id(&stroke),Some("abc123"));
        assert_eq!(stroke_cache_token(&stroke),"stroke-token");
    }

    #[test]
    fn gbr_v2_gray_tip_decodes() {
        let name=b"test\0";
        let header=(28+name.len()) as u32;
        let mut data=Vec::new();
        for v in [header,2,2,1,1,u32::from_be_bytes(*b"GIMP"),25] {data.extend(v.to_be_bytes());}
        data.extend(name);data.extend([10,240]);
        let (n,tip,spacing,_)=parse_gbr(&data,0).unwrap();
        assert_eq!(n,"test");assert_eq!((tip.width,tip.height),(2,1));
        assert_eq!(tip.data,vec![10,240]);assert_eq!(spacing,25);
    }

    #[test]
    fn krita_kpp_uses_brush_definition_spacing_not_spacingvalue_multiplier() {
        let xml=r#"<Preset paintopid="paintbrush" name="GDquest_Ink_Sketch">
            <param name="PressureSize" type="internal">true</param>
            <param name="SizeSensor" type="string"><![CDATA[<!DOCTYPE params><params id="pressure"/>]]></param>
            <param name="PressureOpacity" type="internal">true</param>
            <param name="OpacitySensor" type="string"><![CDATA[<!DOCTYPE params><params id="pressure"/>]]></param>
            <param name="PressureScatter" type="internal">false</param>
            <param name="ScatterValue" type="internal">1</param>
            <param name="Scattering/Amount" type="internal">1</param>
            <param name="SpacingValue" type="internal">1</param>
            <param name="brush_definition" type="string"><![CDATA[
                <Brush type="auto_brush" spacing="0.1" angle="0" scale="1">
                    <MaskGenerator ratio="1" hfade="0.9" vfade="0.9" type="circle" diameter="11"/>
                </Brush>
            ]]></param>
        </Preset>"#;
        let draft=parse_krita_preset_xml(xml,None,Path::new("GDquest_Ink_Sketch.kpp"),|_|None).unwrap();
        assert!((draft.spacing-0.1).abs()<0.0001,"spacing={}",draft.spacing);
        assert_eq!(draft.scatter,0.0,"disabled Krita scatter must stay disabled");
        assert_eq!(draft.size_pressure,1.0);
        assert_eq!(draft.opacity_pressure,1.0);
        assert_eq!(draft.tips.len(),1);
    }

    #[test]
    fn krita_predefined_tip_is_not_silently_replaced_with_round_fallback() {
        let xml=r#"<Preset paintopid="paintbrush" name="Water_Waves">
            <param name="PressureSize" type="internal">true</param>
            <param name="SizeSensor" type="string"><![CDATA[<!DOCTYPE params><params id="pressure"/>]]></param>
            <param name="requiredBrushFile" type="string"><![CDATA[LJF_Water_Brush_03.gih]]></param>
            <param name="brush_definition" type="string"><![CDATA[
                <Brush type="gbr_brush" filename="LJF_Water_Brush_03.gih" spacing="0.1" scale="2.80406"/>
            ]]></param>
        </Preset>"#;
        let err=parse_krita_preset_xml(xml,None,Path::new("water.kpp"),|_|None).unwrap_err();
        assert!(err.contains("LJF_Water_Brush_03.gih"));
        assert!(err.contains("fake round brush"));
    }

    #[test]
    fn krita_predefined_gbr_resource_preserves_tip_and_scale() {
        let name=b"water\0";
        let header=(28+name.len()) as u32;
        let mut gbr=Vec::new();
        for v in [header,2,2,1,1,u32::from_be_bytes(*b"GIMP"),10] {
            gbr.extend(v.to_be_bytes());
        }
        gbr.extend(name);
        gbr.extend([12,240]);

        let xml=r#"<Preset paintopid="paintbrush" name="Resource_Brush">
            <param name="requiredBrushFile" type="string">water.gbr</param>
            <param name="brush_definition" type="string"><![CDATA[
                <Brush type="gbr_brush" filename="water.gbr" spacing="0.1" scale="2.5"/>
            ]]></param>
        </Preset>"#;
        let draft=parse_krita_preset_xml(xml,None,Path::new("resource.kpp"),|wanted|{
            (wanted=="water.gbr").then(||gbr.clone())
        }).unwrap();
        assert_eq!(draft.tips.len(),1);
        assert_eq!(draft.tips[0].data,vec![12,240]);
        assert!((draft.tip_scale-2.5).abs()<0.001);
        assert!((draft.spacing-0.1).abs()<0.001);
    }

    #[test]
    fn imported_krita_ten_percent_spacing_is_dense_not_beads() {
        let meta=CustomBrushMeta{
        group:String::new(),favorite:false,
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
            id:"test".into(),name:"test".into(),source_format:"Krita .kpp".into(),
            source_path:String::new(),icon_path:String::new(),tip_paths:vec![],
            default_size:30.0,
            spacing:0.1,opacity:1.0,flow:1.0,size_pressure:0.0,opacity_pressure:0.0,
            angle_deg:0.0,follow_stroke:false,scatter:0.0,random_tip:false,tip_scale:1.0,
            render_mode:CustomBrushRenderMode::Continuous,
            engine_version:CUSTOM_BRUSH_ENGINE_VERSION,
            disabled_reason:String::new(),
            compatibility_note:String::new(),
        };
        let brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,tips:vec![Arc::new(round_tip(64,0.9))],icon:None,hokusai:None};
        let stroke=Stroke{
            points:vec![
                crate::project::StrokePoint{pen:None,x:0.0,y:0.0,pressure:1.0},
                crate::project::StrokePoint{pen:None,x:100.0,y:0.0,pressure:1.0},
            ],
            color:[0,0,0,255],fill_color:None,base_width:20.0,is_vector:false,
            brush_preset:crate::project::KritaBrushPreset::GPenInk,opacity:1.0,
            brush_texture_id:Some("custom:test".into()),tip_shape:crate::project::BrushTipShape::Round,
        };
        let mut centers=Vec::new();
        emit_stamps(&stroke,&brush,None,|stamp|centers.push(stamp.center[0]));
        assert!(centers.len()>40,"only {} stamps",centers.len());
        let max_gap=centers.windows(2).map(|w|w[1]-w[0]).fold(0.0_f32,f32::max);
        assert!(max_gap<=2.1,"visible bead gap: {max_gap}");
    }

    #[test]
    fn csp_effector_requires_actual_pressure_bit() {
        let mut blob=vec![0u8;44];
        blob[0..4].copy_from_slice(&(44u32.to_be_bytes()));
        // Non-empty blob with tilt only must NOT become pressure.
        blob[8..12].copy_from_slice(&(0x20i32.to_be_bytes()));
        let tilt=Value::Blob(blob.clone());
        assert!(!csp_effector_uses_pressure(Some(&tilt)));
        blob[8..12].copy_from_slice(&(0x10i32.to_be_bytes()));
        let pressure=Value::Blob(blob);
        assert!(csp_effector_uses_pressure(Some(&pressure)));
    }

    #[test]
    fn old_custom_brush_metadata_defaults_tip_scale_to_one() {
        let json=r#"{
          "id":"old","name":"old","source_format":"Krita .kpp","source_path":"",
          "icon_path":"","tip_paths":[],"spacing":0.1,"opacity":1.0,"flow":1.0,
          "size_pressure":1.0,"opacity_pressure":0.0,"angle_deg":0.0,
          "follow_stroke":false,"scatter":0.0,"random_tip":false
        }"#;
        let meta:CustomBrushMeta=serde_json::from_str(json).unwrap();
        assert_eq!(meta.tip_scale,1.0);
        assert_eq!(meta.default_size,30.0);
        assert_eq!(meta.render_mode,CustomBrushRenderMode::Stamp);
        assert_eq!(meta.engine_version,0);
        assert!(meta.disabled_reason.is_empty());
    }

    #[test]
    fn continuous_external_brush_preserves_vendor_spacing_at_large_sizes() {
        let meta=CustomBrushMeta{
        group:String::new(),favorite:false,
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),
        wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
        dual:None,
        grain:None,
        pressure_curves:PressureCurves::default(),
            id:"continuous".into(),name:"continuous".into(),source_format:"Krita .kpp".into(),
            source_path:String::new(),icon_path:String::new(),tip_paths:vec![],
            default_size:30.0,
            spacing:0.10,opacity:1.0,flow:1.0,size_pressure:0.0,opacity_pressure:0.0,
            angle_deg:0.0,follow_stroke:false,scatter:0.0,random_tip:false,tip_scale:1.0,
            render_mode:CustomBrushRenderMode::Continuous,
            engine_version:CUSTOM_BRUSH_ENGINE_VERSION,disabled_reason:String::new(),
            compatibility_note:String::new(),
        };
        let brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,tips:vec![Arc::new(round_tip(64,0.9))],icon:None,hokusai:None};
        let stroke=Stroke{
            points:vec![
                crate::project::StrokePoint{pen:None,x:0.0,y:0.0,pressure:1.0},
                crate::project::StrokePoint{pen:None,x:200.0,y:0.0,pressure:1.0},
            ],
            color:[0,0,0,255],fill_color:None,base_width:100.0,is_vector:false,
            brush_preset:crate::project::KritaBrushPreset::GPenInk,opacity:1.0,
            brush_texture_id:Some("custom:continuous".into()),
            tip_shape:crate::project::BrushTipShape::Round,
        };
        let mut centers=Vec::new();
        emit_stamps(&stroke,&brush,None,|stamp|centers.push(stamp.center[0]));
        let max_gap=centers.windows(2).map(|w|w[1]-w[0]).fold(0.0_f32,f32::max);
        // A 10% vendor spacing at 100px diameter should remain about 10px.
        // That still gives ~90% overlap, but no longer explodes into redundant
        // 2.5-4% dabs that made imported brushes heavy and too similar.
        assert!(max_gap<=10.1,"vendor spacing mapping regressed: {max_gap}");
        assert!(max_gap>=8.0,"spacing collapsed back into oversampling: {max_gap}");
    }

    #[test]
    fn oversized_brush_tip_is_rejected_before_decoding() {
        let mut png=Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&100_000u32.to_be_bytes());
        png.extend_from_slice(&100_000u32.to_be_bytes());
        png.extend_from_slice(&[8,6,0,0,0,0,0,0,0]);
        assert!(decode_brush_bytes_with_format(&png,ImageFormat::Png).is_err());
    }

    #[test]
    fn round_tip_is_bounded_and_visible() {
        let t=round_tip(64,0.8);
        assert_eq!(t.data.len(),64*64);
        assert!(t.data.iter().any(|&a|a==255));
        assert!(t.data.iter().any(|&a|a==0));
    }
}


#[cfg(test)]
mod myb_zip_pack_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn myb_import_rejects_oversized_presets_before_parsing() {
        let bytes=vec![b' ';crate::hokusai_engine::MAX_MYB_BYTES as usize+1];
        let result=parse_myb_bytes(&bytes,Path::new("large.myb"));
        assert!(result.err().expect("oversized preset must fail").contains("4 MiB"));
    }

    #[test]
    fn myb_inside_zip_keeps_native_hokusai_source() {
        let json = r#"{"version":3,"settings":{"radius_logarithmic":{"base_value":1.5},"opaque":{"base_value":1.0}}}"#;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("MyPaint Set/Soft Pen.myb", zip::write::SimpleFileOptions::default())
            .expect("start .myb entry");
        writer.write_all(json.as_bytes()).expect("write .myb entry");
        let archive_bytes = writer.finish().expect("finish ZIP").into_inner();

        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let archive_path = std::env::temp_dir().join(format!("stick-myb-pack-test-{stamp}.zip"));
        fs::write(&archive_path, archive_bytes).expect("write test ZIP");

        let drafts = import_zip_brush_pack(&archive_path).expect("import ZIP brush pack");
        assert_eq!(drafts.len(), 1);
        let native_source = source_file_for_install(&drafts[0]);
        assert_eq!(native_source.extension().and_then(|e| e.to_str()), Some("myb"));
        assert!(crate::hokusai_engine::load_brush(native_source).is_ok());

        if let Some(staged) = drafts[0].auxiliary_resource_path.as_ref() {
            let _ = fs::remove_file(staged);
        }
        let _ = fs::remove_file(archive_path);
    }
}

#[cfg(test)]
mod pressure_curve_tests{
    use super::*;
    #[test]
    fn nonlinear_curves_interpolate_and_compose(){
        let c=PressureCurves{overall:vec![[0.,0.],[0.5,0.25],[1.,1.]],size:vec![[0.,0.],[0.25,0.75],[1.,1.]],opacity:vec![]};
        let (size,opacity)=c.response(0.5);
        assert!((size-0.75).abs()<0.0001);
        assert!((opacity-0.25).abs()<0.0001);
        let saved=serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<PressureCurves>(&saved).unwrap(),c);
    }
    #[test]
    fn invalid_curves_keep_linear_legacy_response(){
        for points in [vec![[0.,0.],[0.,1.]],vec![[0.,f32::NAN],[1.,1.]],vec![[0.,0.],[1.,2.]],vec![[0.,0.];65]]{
            assert_eq!(curve_value(&points,0.4),0.4);
        }
    }
    #[test]
    fn keyed_pressure_curve_resolves_nsobjects(){
        use plist::{Dictionary,Value,Uid};
        let dict=|pairs:Vec<(&str,Value)>|->Value{
            let mut d=Dictionary::new();for (k,v) in pairs{d.insert(k.into(),v);}Value::Dictionary(d)
        };
        let uid=|i|Value::Uid(Uid::new(i));
        let plist=dict(vec![("$archiver",Value::String("NSKeyedArchiver".into())),("$top",dict(vec![("root",uid(1))])),
            ("$objects",Value::Array(vec![Value::String("$null".into()),dict(vec![("dynamicsPressureSizeCurve",uid(2))]),
                dict(vec![("points",uid(3))]),dict(vec![("NS.objects",Value::Array(vec![uid(4),uid(5),uid(6)]))]),
                Value::String("{0, 0}".into()),Value::String("{0.5, 0.8}".into()),Value::String("{1, 1}".into())]))]);
        let p=KeyedPreset{plist};
        let curve=p.curve("dynamicsPressureSizeCurve");
        assert_eq!(curve,vec![[0.,0.],[0.5,0.8],[1.,1.]]);
        assert!((curve_value(&curve,0.25)-0.4).abs()<0.001);
    }
}


#[cfg(test)]
mod grain_tests{
    use super::*;
    #[test]
    fn depth_zero_preserves_tip_and_invert_reverses_grain(){
        let tip=TipMask{width:2,height:1,data:vec![200,100]};
        let grain=TipMask{width:2,height:1,data:vec![0,255]};
        let mut unchanged=tip.clone();apply_grain(&mut unchanged,&grain,1.0,0.0,false,GrainBlendMode::Multiply);
        assert_eq!(unchanged.data,tip.data);
        let mut normal=tip.clone();apply_grain(&mut normal,&grain,1.0,1.0,false,GrainBlendMode::Multiply);
        assert_eq!(normal.data,vec![0,100]);
        let mut inverse=tip.clone();apply_grain(&mut inverse,&grain,1.0,1.0,true,GrainBlendMode::Multiply);
        assert_eq!(inverse.data,vec![200,0]);
        let mut half=tip;apply_grain(&mut half,&grain,1.0,0.5,false,GrainBlendMode::Multiply);
        assert_eq!(half.data,vec![100,100]);
    }
    #[test]
    fn abr_grain_retains_embedded_resource(){
        use crate::procraft_abr::{AbrBrush,AbrTexture};
        let b=AbrBrush{name:"Grain test".into(),texture:Some(AbrTexture{
            name:"Paper".into(),width:2,height:1,pixels:vec![40,220],scale:Some(0.5),depth:Some(0.75),
            invert:true,min_depth:None,depth_control:0,depth_jitter:0.0,brightness:0,contrast:0,blend:None,each_tip:true,
        }),..Default::default()};
        let draft=map_abr_preset(b,Path::new("paper.abr")).unwrap();
        let g=draft.grain.unwrap();assert_eq!(g.mask.data,vec![40,220]);assert_eq!(g.scale,0.5);
        assert_eq!(g.depth,0.75);assert!(g.invert);
    }
    #[test]
    fn grain_depth_and_tone_are_bounded_and_preserve_raw_resource(){
        let d=GrainDynamics{depth_pressure:true,depth_min:0.2,depth_jitter:1.0,brightness:0.1,contrast:0.5,..Default::default()};
        assert!((d.depth_for(0.8,0.0,0.0)-0.2).abs()<1e-6);
        assert!((d.depth_for(0.8,1.0,0.0)-0.8).abs()<1e-6);
        assert!((d.depth_for(0.8,1.0,1.0)-0.2).abs()<1e-6);
        assert_eq!(d.depth_for(0.1,1.0,1.0),0.1);
        let mut g=grain_from_mask(TipMask{width:2,height:1,data:vec![0,128]},1.0,0.8,false).unwrap();
        g.dynamics=d;
        let raw=g.mask.data.clone();
        let mut tips=vec![round_tip(16,0.9)];
        let prepared=prepare_grain(g.clone(),&mut tips).unwrap();
        assert_eq!(g.mask.data,raw);
        assert_ne!(prepared.mask.data,raw);
        let a=grain_stamp_depth(Some(&prepared),0.7,17,4);
        assert_eq!(a,grain_stamp_depth(Some(&prepared),0.7,17,4));
        assert!((0.2..=0.8).contains(&a));
        assert_eq!(serde_json::from_str::<GrainDynamics>("{}").unwrap(),GrainDynamics::default());
    }
    #[test]
    fn dynamic_local_grain_changes_dab_coverage_and_preserves_dual_tip(){
        let mut g=grain_from_mask(TipMask{width:2,height:1,data:vec![0,255]},1.0,1.0,false).unwrap();
        g.dynamics.depth_pressure=true;
        let tip=TipMask{width:2,height:1,data:vec![255,255]};
        let low=grain_stamp_depth(Some(&g),0.0,1,0);
        let high=grain_stamp_depth(Some(&g),1.0,1,0);
        assert_eq!(stamp_grain_coverage(Some(&g),&tip,false,[0.5,0.5],[-0.5,0.0],low,1.0),1.0);
        assert_eq!(stamp_grain_coverage(Some(&g),&tip,false,[0.5,0.5],[-0.5,0.0],high,1.0),0.0);
        assert_eq!(stamp_grain_coverage(Some(&g),&tip,true,[0.5,0.5],[-0.5,0.0],high,1.0),1.0);
        g.canvas_fixed=true;
        assert_eq!(stamp_grain_coverage(Some(&g),&tip,true,[0.5,0.5],[0.5,0.0],high,1.0),0.0);
    }
    #[test]
    fn abr_grain_maps_supported_modulation(){
        use crate::procraft_abr::{AbrBrush,AbrTexture,BY_PRESSURE};
        let brush=AbrBrush{texture:Some(AbrTexture{name:"Paper".into(),width:2,height:1,pixels:vec![0,255],
            scale:Some(1.0),depth:Some(0.8),invert:false,min_depth:Some(0.2),depth_control:BY_PRESSURE,
            depth_jitter:0.4,brightness:75,contrast:-25,blend:Some("Mltp".into()),each_tip:true}),..Default::default()};
        let g=map_abr_preset(brush,Path::new("paper.abr")).unwrap().grain.unwrap();
        assert!(g.dynamics.depth_pressure);
        assert_eq!(g.dynamics.depth_min,0.2);assert_eq!(g.dynamics.depth_jitter,0.4);
        assert_eq!(g.dynamics.brightness,0.5);assert_eq!(g.dynamics.contrast,-0.25);
        assert_eq!(g.mask.data,vec![0,255]);
    }
    #[test]
    fn grain_blends_have_neutral_depth_and_preserve_tip_envelope(){
        use GrainBlendMode::*;
        let modes=[Multiply,Darken,Subtract,LinearBurn,Overlay,SoftLight,HardLight,ColorBurn,Difference];
        for mode in modes{
            assert_eq!(mode.apply(0.4,0.2,0.0),0.4);
            assert_eq!(mode.apply(0.0,0.9,1.0),0.0);
            for a in [0.1,0.4,0.8,1.0]{for b in [0.0,0.2,0.5,1.0]{
                assert!((0.0..=a).contains(&mode.apply(a,b,1.0)));
            }}
        }
        assert!((Multiply.apply(0.8,0.4,1.0)-0.32).abs()<1e-6);
        assert!((Darken.apply(0.8,0.4,1.0)-0.4).abs()<1e-6);
        assert!((LinearBurn.apply(0.8,0.4,1.0)-0.2).abs()<1e-6);
        assert!((LinearBurn.apply(0.8,0.4,0.5)-0.5).abs()<1e-6);
        assert_eq!(serde_json::from_str::<GrainDynamics>("{}").unwrap().blend_mode,Multiply);
    }
    #[test]
    fn static_and_dynamic_texture_blend_match_at_texel_centers(){
        let original=TipMask{width:2,height:1,data:vec![204,102]};
        let mut grain=grain_from_mask(TipMask{width:2,height:1,data:vec![102,51]},1.0,0.8,false).unwrap();
        for mode in [GrainBlendMode::Multiply,GrainBlendMode::Darken,GrainBlendMode::LinearBurn,GrainBlendMode::Overlay]{
            grain.dynamics.blend_mode=mode;
            let mut baked=original.clone();
            apply_grain(&mut baked,&grain.mask,1.0,0.8,false,mode);
            for (i,u) in [-0.5,0.5].into_iter().enumerate(){
                let c=stamp_grain_coverage(Some(&grain),&original,false,[0.0,0.0],[u,0.0],0.8,original.data[i] as f32/255.0);
                assert_eq!(baked.data[i],(c*255.0).round() as u8);
            }
        }
    }
    #[test]
    fn abr_texture_blend_maps_known_modes_and_reports_unknown(){
        use crate::procraft_abr::{AbrBrush,AbrTexture};
        for (key,mode,unsupported) in [("Ovrl",GrainBlendMode::Overlay,false),("Hght",GrainBlendMode::Multiply,true)]{
            let b=AbrBrush{texture:Some(AbrTexture{name:"Paper".into(),width:2,height:1,pixels:vec![0,255],
                scale:Some(1.0),depth:Some(1.0),invert:false,min_depth:None,depth_control:0,depth_jitter:0.0,
                brightness:0,contrast:0,blend:Some(key.into()),each_tip:true}),..Default::default()};
            let draft=map_abr_preset(b,Path::new("paper.abr")).unwrap();
            assert_eq!(draft.grain.unwrap().dynamics.blend_mode,mode);
            assert_eq!(draft.compatibility_note.contains("texture blend mode (Multiply fallback)"),unsupported);
        }
    }
    #[test]
    fn grain_metadata_round_trips(){
        let g=GrainMeta{dynamics:GrainDynamics{depth_pressure:true,depth_jitter:0.3,..Default::default()},canvas_fixed:false,path:"grain.png".into(),scale:0.4,depth:0.75,invert:true};
        assert_eq!(serde_json::from_str::<GrainMeta>(&serde_json::to_string(&g).unwrap()).unwrap(),g);
    }
}


#[cfg(test)]
mod dual_tests{
    use super::*;
    #[test]
    fn secondary_mask_intersects_and_strength_zero_preserves_tip(){
        let original=TipMask{width:2,height:2,data:vec![200,100,80,40]};
        let secondary=TipMask{width:2,height:2,data:vec![0,255,128,255]};
        let mut off=original.clone();apply_dual(&mut off,&secondary,1.0,0.0,0.0,"Mltp");
        assert_eq!(off.data,original.data);
        let mut on=original.clone();apply_dual(&mut on,&secondary,1.0,0.0,1.0,"Mltp");
        assert_eq!(on.data,vec![0,100,40,40]);
        let mut half=original;apply_dual(&mut half,&secondary,1.0,0.0,0.5,"Mltp");
        assert_eq!(half.data,vec![100,100,60,40]);
    }
    #[test]
    fn dual_blend_modes_combine_mask_coverage(){
        let (a,b)=(0.5,0.25);
        assert!((dual_blend_alpha(a,b,"Mltp")-0.125).abs()<0.001);
        assert!((dual_blend_alpha(a,b,"Scrn")-0.625).abs()<0.001);
        assert!((dual_blend_alpha(a,b,"Nrml")-0.625).abs()<0.001);
        assert!((dual_blend_alpha(a,b,"Drkn")-0.25).abs()<0.001);
        assert!((dual_blend_alpha(a,b,"Lghn")-0.5).abs()<0.001);
        assert!((dual_blend_alpha(a,b,"Sbtr")-0.25).abs()<0.001);
        assert!((dual_blend_alpha(a,b,"Ovrl")-0.25).abs()<0.001);
        assert!((dual_blend_alpha(a,b,"unknown")-0.125).abs()<0.001);
    }
    #[test]
    fn secondary_rotation_changes_coverage(){
        let secondary=TipMask{width:2,height:2,data:vec![255,0,0,0]};
        let mut tip=TipMask{width:2,height:2,data:vec![255;4]};
        apply_dual(&mut tip,&secondary,1.0,90.0,1.0,"Mltp");
        assert_eq!(tip.data,vec![0,255,0,0]);
    }
    #[test]
    fn abr_secondary_tip_and_source_mode_are_retained(){
        use crate::procraft_abr::{AbrBrush,AbrTip};
        use crate::procraft_abr::AbrScatter;
        let secondary=AbrBrush{diameter:Some(20.0),spacing:Some(0.20),
            scatter:Some(AbrScatter{amount:0.4,both_axes:true,control:crate::procraft_abr::BY_PRESSURE,count:3,count_jitter:0.5,count_control:crate::procraft_abr::BY_PRESSURE}),
            dynamics:crate::procraft_abr::AbrDynamics{size_jitter:0.2,angle_jitter:0.25,flip_x:true,flip_y:true,..Default::default()},
            tip:Some(AbrTip{name:"secondary".into(),spacing:None,width:2,height:1,pixels:vec![0,255]}),..Default::default()};
        let primary=AbrBrush{name:"Dual".into(),diameter:Some(40.0),spacing:Some(0.10),dual:Some(Box::new(secondary)),
            dual_mode:Some("Mltp".into()),..Default::default()};
        let draft=map_abr_preset(primary,Path::new("dual.abr")).unwrap();
        let dual=draft.dual.unwrap();assert_eq!(dual.scale,0.5);assert_eq!(dual.mask.data,vec![0,255]);
        assert_eq!(dual.source_mode,"Mltp");
        assert_eq!(dual.spacing,2.0);assert_eq!(dual.scatter,0.4);assert!(!dual.independent);
        assert_eq!(dual.scatter_count,3);assert_eq!(dual.count_jitter,0.5);assert!(dual.scatter_both_axes);
        assert!(dual.scatter_pressure);assert!(dual.count_pressure);assert_eq!(dual.size_jitter,0.2);
        assert_eq!(dual.angle_jitter,90.0);assert!(dual.flip_x&&dual.flip_y);
    }
    #[test]
    fn old_metadata_defaults_to_legacy_mask_and_new_metadata_round_trips(){
        let old=r#"{"path":"dual_tip.png","scale":0.5,"angle_deg":90.0,"strength":0.8,"source_mode":"Mltp"}"#;
        let legacy: DualMeta=serde_json::from_str(old).unwrap();
        assert!(!legacy.independent);assert_eq!(legacy.spacing,1.0);assert_eq!(legacy.scatter,0.0);
        assert_eq!(legacy.scatter_count,1);assert_eq!(legacy.count_jitter,0.0);assert!(!legacy.scatter_both_axes);
        assert!(!legacy.scatter_pressure);assert!(!legacy.count_pressure);assert_eq!(legacy.size_jitter,0.0);
        assert!(!legacy.flip_x);assert!(!legacy.flip_y);assert!(!legacy.follow_stroke);assert_eq!(legacy.angle_jitter,0.0);
        let d=DualMeta{independent:true,spacing:0.7,scatter:0.25,scatter_count:3,count_jitter:0.25,
            scatter_both_axes:true,scatter_pressure:true,count_pressure:true,size_jitter:0.2,flip_x:true,flip_y:false,
            follow_stroke:true,angle_jitter:12.0,path:"dual_tip.png".into(),scale:0.5,angle_deg:90.0,
            strength:0.8,source_mode:"Mltp".into()};
        assert_eq!(serde_json::from_str::<DualMeta>(&serde_json::to_string(&d).unwrap()).unwrap(),d);
    }
    pub(super) fn dual_test_meta(spacing:f32)->CustomBrushMeta{
        CustomBrushMeta{group:String::new(),favorite:false,
        primary_dynamics:PrimaryDynamics::default(),
        color_dynamics:ColorDynamics::default(),wet_mix:0.0,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,
            dual:Some(DualMeta{independent:true,spacing,scatter:0.4,scatter_count:1,count_jitter:0.0,
                scatter_both_axes:false,scatter_pressure:false,count_pressure:false,size_jitter:0.0,flip_x:false,flip_y:false,
                follow_stroke:true,angle_jitter:20.0,path:"dual.png".into(),scale:0.5,angle_deg:15.0,
                strength:0.8,source_mode:"Mltp".into()}),
            grain:None,pressure_curves:PressureCurves::default(),id:"dual-test".into(),name:"Dual test".into(),
            source_format:"test".into(),source_path:"dual.abr".into(),icon_path:"".into(),tip_paths:vec![],
            default_size:24.0,spacing:0.2,opacity:1.0,flow:1.0,size_pressure:0.0,opacity_pressure:0.0,
            angle_deg:0.0,follow_stroke:false,scatter:0.0,random_tip:false,tip_scale:1.0,
            render_mode:CustomBrushRenderMode::Stamp,engine_version:CUSTOM_BRUSH_ENGINE_VERSION,
            disabled_reason:String::new(),compatibility_note:String::new()}
    }
    pub(super) fn dual_test_stroke()->Stroke{
        Stroke{points:vec![crate::project::StrokePoint{pen:None,x:10.0,y:20.0,pressure:1.0},
            crate::project::StrokePoint{pen:None,x:70.0,y:20.0,pressure:1.0}],color:[30,80,150,255],fill_color:None,
            base_width:20.0,is_vector:false,brush_preset:crate::project::KritaBrushPreset::GPenInk,
            opacity:1.0,brush_texture_id:Some("custom:dual-test:fixed-seed".into()),
            tip_shape:crate::project::BrushTipShape::Round}
    }
    #[test]
    fn shared_masks_deduplicate_and_keep_independent_brush_lifetimes(){
        let root=std::env::temp_dir().join(format!("stick-mask-test-{}",pack_nonce().unwrap()));
        fs::create_dir(&root).unwrap();
        let a=TipMask{width:2,height:1,data:vec![20,255]};
        let b=TipMask{width:2,height:1,data:vec![21,255]};
        let first=store_shared_mask(&root,&a).unwrap();
        assert_eq!(first,store_shared_mask(&root,&a).unwrap());
        assert_ne!(first,store_shared_mask(&root,&b).unwrap());
        assert_eq!(fs::read_dir(root.join("shared_masks_v1")).unwrap().count(),2);
        let brush_a=root.join("brush_a");let brush_b=root.join("brush_b");
        fs::create_dir(&brush_a).unwrap();fs::create_dir(&brush_b).unwrap();
        fs::remove_dir_all(&brush_a).unwrap();
        assert_eq!(load_tip(&first).unwrap().data,a.data);
        fs::write(&first,b"corrupt").unwrap();
        assert!(store_shared_mask(&root,&a).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn immutable_runtime_masks_share_pixels_and_release_unused_allocations(){
        let mut table=MaskInternTable::new();
        let a=TipMask{width:2,height:1,data:vec![17,255]};
        let b=TipMask{width:1,height:2,data:a.data.clone()};
        let first=intern_mask_in(&mut table,a.clone());
        let same=intern_mask_in(&mut table,a.clone());
        let different=intern_mask_in(&mut table,b);
        assert!(Arc::ptr_eq(&first,&same));assert!(!Arc::ptr_eq(&first,&different));
        let weak=Arc::downgrade(&first);
        drop(first);drop(same);assert!(weak.upgrade().is_none());
        let new=intern_mask_in(&mut table,a);
        assert_eq!(new.data,vec![17,255]);
    }
    #[test]
    fn portable_pack_round_trips_resources_without_machine_paths(){
        let mut meta=dual_test_meta(1.0);meta.name="Charcoal".into();meta.group="Dry Media".into();
        meta.source_path="C:/private/user/source.abr".into();meta.icon_path="C:/private/icon.png".into();
        meta.tip_paths=vec!["C:/private/tip.png".into()];meta.favorite=true;
        meta.grain=Some(GrainMeta{dynamics:GrainDynamics::default(),canvas_fixed:true,path:"private.png".into(),scale:1.0,depth:0.5,invert:false});
        let mask=TipMask{width:2,height:1,data:vec![64,255]};
        let b=PortableBrush{meta,tips:vec![mask.clone()],grain:Some(mask.clone()),dual:Some(mask.clone()),
            icon:Some(IconImage{width:1,height:1,rgba:vec![1,2,3,255]})};
        let bytes=encode_portable(Cursor::new(Vec::new()),&[b]).unwrap().into_inner();
        let mut zip=zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let mut json=String::new();zip.by_name("manifest.json").unwrap().read_to_string(&mut json).unwrap();
        assert!(!json.contains("private"));assert!(!json.contains("dual-test"));
        let mut out=decode_portable(Cursor::new(bytes)).unwrap();
        let b=out.pop().unwrap();assert_eq!(b.meta.group,"Dry Media");assert!(!b.meta.favorite);
        assert_eq!(b.tips[0].data,mask.data);assert_eq!(b.grain.unwrap().data,mask.data);
        assert_eq!(b.dual.unwrap().data,mask.data);assert_eq!(b.icon.unwrap().rgba,vec![1,2,3,255]);
        assert_eq!(b.meta.dual.unwrap().scatter,0.4);
    }
    #[test]
    fn portable_pack_rejects_untrusted_references_and_bad_dimensions(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;meta.tip_paths=vec!["../../outside.png".into()];
        assert!(pack_expected_resources(&meta,0).is_err());
        assert!(pack_decode_pixels(pack_mask_bytes(513,1,&[0]),1,512).is_err());
        assert!(pack_decode_pixels(pack_mask_bytes(2,2,&[0]),1,512).is_err());
        let mut zip=zip::ZipWriter::new(Cursor::new(Vec::new()));
        use std::io::Write;
        zip.start_file("manifest.json",zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(&serde_json::to_vec(&PortableManifest{version:1,brushes:vec![meta]}).unwrap()).unwrap();
        let bytes=zip.finish().unwrap().into_inner();
        assert!(decode_portable(Cursor::new(bytes)).is_err());
    }
    #[test]
    fn library_group_and_favorite_edits_preserve_render_settings_and_legacy_defaults(){
        let original=dual_test_meta(1.0);
        let mut json=serde_json::to_value(&original).unwrap();
        json.as_object_mut().unwrap().remove("group");
        json.as_object_mut().unwrap().remove("favorite");
        assert_eq!(serde_json::from_value::<CustomBrushMeta>(json).unwrap(),original);
        let mut other=original.clone();other.id="other".into();other.name="Charcoal".into();
        other.source_format="Photoshop ABR".into();
        let mut list=vec![original.clone(),other];
        apply_library_edit(&mut list,&original.id,LibraryEdit::Group("  Dry  Media ".into())).unwrap();
        apply_library_edit(&mut list,"other",LibraryEdit::Group("dry media".into())).unwrap();
        apply_library_edit(&mut list,"other",LibraryEdit::Favorite(true)).unwrap();
        assert_eq!(library_groups(&list),vec!["Dry Media".to_owned()]);
        assert!(library_matches(&list[1],"CHARCOAL abr",Some("DRY MEDIA"),Some("Photoshop ABR"),true));
        assert!(!library_matches(&list[0],"",None,None,true));
        assert!(!library_matches(&list[1],"wet",None,None,false));
        assert!(!library_matches(&list[1],"",Some(""),None,false));
        let before=list.clone();
        assert!(apply_library_edit(&mut list,"other",LibraryEdit::Group("x".repeat(65))).is_err());
        assert_eq!(list,before);
        apply_library_edit(&mut list,&original.id,LibraryEdit::Group(String::new())).unwrap();
        assert_eq!(list[0],original);
        assert!(library_matches(&list[0],"",Some(""),None,false));
        assert!(library_formats(&list).contains(&"Photoshop ABR".to_owned()));
    }
    #[test]
    fn studio_resource_edits_are_session_owned_and_preserve_original(){
        let mut original=dual_test_meta(1.0);
        original.dual=None;
        original.tip_paths=vec!["original.png".into()];
        let mut edited=original.clone();
        let mut resources=StudioResources::default();
        let mask=|value|TipMask{width:2,height:1,data:vec![value,255]};
        resources.install_mask(&mut edited,StudioResourceKind::ReplaceTip(0),mask(32)).unwrap();
        resources.install_mask(&mut edited,StudioResourceKind::AddTip,mask(96)).unwrap();
        resources.install_mask(&mut edited,StudioResourceKind::Grain,mask(64)).unwrap();
        resources.install_mask(&mut edited,StudioResourceKind::Dual,mask(128)).unwrap();
        assert_eq!(resources.masks.len(),4);
        assert_eq!(original.tip_paths,vec!["original.png".to_owned()]);
        assert!(original.grain.is_none()&&original.dual.is_none());
        assert!(resources.move_tip(&mut edited,1,0));
        let draft=studio_draft(&edited,&resources).unwrap();
        assert_eq!(draft.tips[0].data,vec![96,255]);
        assert_eq!(draft.tips[1].data,vec![32,255]);
        assert_eq!(draft.grain.unwrap().mask.data,vec![64,255]);
        assert_eq!(draft.dual.unwrap().mask.data,vec![128,255]);
        let old=edited.grain.as_ref().unwrap().path.clone();
        edited.grain.as_mut().unwrap().depth=0.25;
        resources.install_mask(&mut edited,StudioResourceKind::Grain,mask(200)).unwrap();
        assert!(!resources.masks.contains_key(&old));
        assert_eq!(edited.grain.as_ref().unwrap().depth,0.25);
        assert!(resources.remove_tip(&mut edited,1));
        assert!(!resources.remove_tip(&mut edited,0));
        resources.remove_grain(&mut edited);resources.remove_dual(&mut edited);
        assert_eq!(resources.masks.len(),1);
        resources.retain_used(&original);
        assert!(resources.masks.is_empty());
    }
    #[test]
    fn studio_resource_limits_reject_invalid_edits_without_mutation(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;
        let mut resources=StudioResources::default();
        let mask=TipMask{width:1,height:1,data:vec![255]};
        for _ in 0..MAX_TIPS{resources.install_mask(&mut meta,StudioResourceKind::AddTip,mask.clone()).unwrap();}
        let before=meta.clone();
        assert!(resources.install_mask(&mut meta,StudioResourceKind::AddTip,mask.clone()).is_err());
        assert!(resources.install_mask(&mut meta,StudioResourceKind::ReplaceTip(MAX_TIPS),mask).is_err());
        assert!(resources.install_mask(&mut meta,StudioResourceKind::Grain,TipMask{width:0,height:1,data:vec![]}).is_err());
        assert_eq!(meta,before);assert_eq!(resources.masks.len(),MAX_TIPS);
    }
    #[test]
    fn primary_dynamics_preserve_legacy_defaults_and_round_trip(){
        assert_eq!(serde_json::from_str::<PrimaryDynamics>("{}").unwrap(),PrimaryDynamics::default());
        let d=PrimaryDynamics{size_jitter:0.4,angle_jitter:45.0,scatter_count:4,count_pressure:true,flip_x:true,..Default::default()};
        assert_eq!(serde_json::from_str::<PrimaryDynamics>(&serde_json::to_string(&d).unwrap()).unwrap(),d);
        assert_eq!(d.count(0.0,7,0),1);assert_eq!(d.count(1.0,7,0),4);
    }
    #[test]
    fn native_pen_pose_modulates_primary_stamps_with_neutral_mouse_fallback(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;meta.follow_stroke=false;meta.angle_deg=0.0;
        meta.primary_dynamics=PrimaryDynamics{tilt_size:1.0,tilt_roundness:1.0,barrel_rotation:true,..Default::default()};
        let brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let mut stroke=dual_test_stroke();
        let mut mouse=Vec::new();emit_stamps(&stroke,&brush,None,|s|mouse.push(s));
        for p in &mut stroke.points{p.pen=Some(crate::project::PenPose{tilt_x:Some(60.0),tilt_y:Some(0.0),rotation:Some(90.0),..Default::default()});}
        let mut pen=Vec::new();emit_stamps(&stroke,&brush,None,|s|pen.push(s));
        assert_eq!(pen.len(),mouse.len());
        assert!(pen[0].along[0].abs()<1e-5);
        assert!(pen[0].along[1]>mouse[0].along[0]);
        assert!(pen[0].across[0].abs()<mouse[0].across[1].abs());
    }
    #[test]
    fn velocity_dynamics_modify_stamps_and_missing_speed_is_neutral(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;
        meta.primary_dynamics=PrimaryDynamics{velocity_reference:1000.0,velocity_size:1.0,velocity_flow:0.5,..Default::default()};
        let brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let mut stroke=dual_test_stroke();
        let collect=|stroke:&Stroke|{let mut result=Vec::new();emit_stamps(stroke,&brush,None,|s|result.push(s));result};
        let original=collect(&stroke);
        for p in &mut stroke.points{p.pen=Some(crate::project::PenPose{speed_px_s:Some(1000.0),..Default::default()});}
        let fast=collect(&stroke);
        assert_eq!(fast.len(),original.len());
        assert!((fast[0].flow-original[0].flow*0.5).abs()<1e-5);
        assert!(fast[0].along[0].hypot(fast[0].along[1])<original[0].along[0].hypot(original[0].along[1]));
        let d=&brush.meta.primary_dynamics;
        assert_eq!(d.velocity_factors(None),(1.0,1.0));
        assert_eq!(d.velocity_factors(Some(f32::NAN)),(1.0,1.0));
        assert_eq!(PrimaryDynamics::default().velocity_factors(Some(1000.0)),(1.0,1.0));
    }
    #[test]
    fn tilt_direction_uses_measured_azimuth_with_neutral_fallback(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;meta.follow_stroke=false;meta.angle_deg=0.0;
        meta.primary_dynamics=PrimaryDynamics{tilt_direction:true,..Default::default()};
        let brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let mut stroke=dual_test_stroke();
        let mut first=None;emit_stamps(&stroke,&brush,None,|s|{if first.is_none(){first=Some(s);}});
        let mouse=first.unwrap();
        for p in &mut stroke.points{
            p.pen=Some(crate::project::PenPose{tilt_x:Some(0.0),tilt_y:Some(45.0),rotation:None,..Default::default()});
        }
        let mut first=None;emit_stamps(&stroke,&brush,None,|s|{if first.is_none(){first=Some(s);}});
        let pen=first.unwrap();
        assert!(mouse.along[0]>0.0&&mouse.along[1].abs()<1e-5);
        assert!(pen.along[0].abs()<1e-5&&pen.along[1]>0.0);
        assert!((pen.along[1]-mouse.along[0]).abs()<1e-5);
    }
    #[test]
    fn distance_fade_and_initial_direction_apply_to_actual_stamps(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;meta.follow_stroke=true;meta.angle_deg=0.0;
        meta.primary_dynamics=PrimaryDynamics{initial_direction:true,fade_distance:80.0,
            fade_size:0.75,fade_flow:1.0,..Default::default()};
        let mut stroke=dual_test_stroke();
        stroke.points[1].x=50.0;
        stroke.points.push(crate::project::StrokePoint{pen:None,x:50.0,y:60.0,pressure:1.0});
        let mut brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let mut stamps=Vec::new();emit_stamps(&stroke,&brush,Some(8000),|s|stamps.push(s));
        assert!(stamps.len()>2);
        let first=stamps.first().unwrap();let last=stamps.last().unwrap();
        assert!(first.along[1].abs()<1e-5&&last.along[1].abs()<1e-5);
        assert!(last.along[0].abs()<first.along[0].abs());
        assert_eq!(last.flow,0.0);
        brush.meta.primary_dynamics.initial_direction=false;
        let mut last=None;emit_stamps(&stroke,&brush,Some(8000),|s|last=Some(s));
        let last=last.unwrap();
        assert!(last.along[0].abs()<1e-5&&last.along[1]>0.0);
        let a=179.0_f32.to_radians();let b=(-179.0_f32).to_radians();
        assert!((smooth_direction(a,b,10.0,10.0)-a).abs()<3.0_f32.to_radians());
        assert_eq!(smooth_direction(a,b,10.0,0.0),b);
        assert_eq!(PrimaryDynamics::default().fade_factors(10_000.0),(1.0,1.0));
    }
    #[test]
    fn primary_stamp_count_and_jitter_are_deterministic_and_bounded(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;
        meta.primary_dynamics=PrimaryDynamics{scatter_count:4,..Default::default()};
        let mut brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let mut stroke=dual_test_stroke();
        let mut four=Vec::new();emit_stamps(&stroke,&brush,Some(8000),|s|four.push(s));
        brush.meta.primary_dynamics=PrimaryDynamics::default();
        let mut one=Vec::new();emit_stamps(&stroke,&brush,Some(8000),|s|one.push(s));
        assert_eq!(four.len(),one.len()*4);
        brush.meta.primary_dynamics=PrimaryDynamics{size_jitter:0.5,angle_jitter:60.0,scatter_count:16,flip_x:true,flip_y:true,..Default::default()};
        stroke.points[1].x=40_010.0;
        let collect=||{let mut stamps=Vec::new();emit_stamps(&stroke,&brush,Some(128),|s|stamps.push((s.center,s.along,s.across)));stamps};
        let a=collect();assert_eq!(a,collect());assert!(a.len()<=128);
        assert!((a.first().unwrap().0[0]-10.0).abs()<0.1);
        assert!((a.last().unwrap().0[0]-40_010.0).abs()<0.1);
        assert!(a.windows(2).any(|w|w[0].1!=w[1].1));
    }
    #[test]
    fn primary_abr_dynamics_map_supported_settings(){
        use crate::procraft_abr::{AbrBrush,AbrDynamics,AbrScatter,BY_PRESSURE};
        let b=AbrBrush{dynamics:AbrDynamics{tip:true,size_jitter:0.4,angle_jitter:0.25,flip_x:true,..Default::default()},
            scatter:Some(AbrScatter{amount:0.5,both_axes:true,control:BY_PRESSURE,count:7,count_jitter:0.3,count_control:BY_PRESSURE}),
            ..Default::default()};
        let draft=map_abr_preset(b,Path::new("primary.abr")).unwrap();
        let d=draft.primary_dynamics;
        assert_eq!(d.size_jitter,0.4);assert_eq!(d.angle_jitter,90.0);assert!(d.flip_x);
        assert_eq!(d.scatter_count,7);assert_eq!(d.count_jitter,0.3);
        assert!(d.scatter_both_axes&&d.scatter_pressure&&d.count_pressure);
    }
    #[test]
    fn primary_transfer_has_neutral_defaults_and_bounded_factors(){
        let default=PrimaryDynamics::default();
        assert_eq!(default.transfer_factor(0.3,0.0,0.9,0.9),0.3);
        assert_eq!(default.roundness_factor(0.0,0.9),1.0);
        let d=PrimaryDynamics{opacity_jitter:1.0,opacity_min:0.2,flow_jitter:1.0,flow_min:0.4,
            flow_pressure:true,roundness_jitter:1.0,roundness_min:0.25,roundness_pressure:true,..Default::default()};
        assert!((d.transfer_factor(1.0,1.0,1.0,1.0)-0.08).abs()<1e-5);
        assert!((d.transfer_factor(0.1,0.0,1.0,1.0)-0.04).abs()<1e-5);
        assert!((d.transfer_factor(1.0,0.0,0.0,0.0)-0.4).abs()<1e-5);
        assert_eq!(d.roundness_factor(0.0,0.0),0.25);
        assert_eq!(d.roundness_factor(1.0,0.0),1.0);
        assert_eq!(d.roundness_factor(1.0,1.0),0.25);
        assert_eq!(serde_json::from_str::<PrimaryDynamics>(&serde_json::to_string(&d).unwrap()).unwrap(),d);
        let invalid=PrimaryDynamics{flow_min:f32::NAN,opacity_jitter:3.0,roundness_min:-1.0,..Default::default()}.normalized();
        assert_eq!(invalid.flow_min,0.0);assert_eq!(invalid.opacity_jitter,1.0);assert_eq!(invalid.roundness_min,0.05);
    }
    #[test]
    fn transfer_dynamics_change_stamp_alpha_and_shape(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;
        let mut brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let stroke=dual_test_stroke();
        let mut old=Vec::new();emit_stamps(&stroke,&brush,None,|s|old.push((s.flow,s.across)));
        brush.meta.primary_dynamics=PrimaryDynamics{opacity_jitter:0.8,flow_jitter:0.8,roundness_jitter:0.8,..Default::default()};
        let collect=||{let mut v=Vec::new();emit_stamps(&stroke,&brush,None,|s|v.push((s.flow,s.across)));v};
        let new=collect();assert_eq!(new,collect());assert_eq!(new.len(),old.len());
        assert!(new.iter().zip(&old).any(|(n,o)|n.0<o.0));
        assert!(new.iter().zip(&old).any(|(n,o)|n.1[0].hypot(n.1[1])<o.1[0].hypot(o.1[1])));
        let mut low=stroke.clone();for p in &mut low.points{p.pressure=0.1;}
        brush.meta.primary_dynamics=PrimaryDynamics{flow_pressure:true,flow_min:0.2,roundness_pressure:true,roundness_min:0.2,..Default::default()};
        let mut high=Vec::new();emit_stamps(&stroke,&brush,None,|s|high.push(s));
        let mut low_stamps=Vec::new();emit_stamps(&low,&brush,None,|s|low_stamps.push(s));
        assert!(low_stamps[0].flow<high[0].flow);
        assert!(low_stamps[0].across[1].abs()<high[0].across[1].abs());
    }
    #[test]
    fn abr_transfer_and_relative_roundness_mapping(){
        use crate::procraft_abr::{AbrBrush,AbrDynamics,BY_PRESSURE};
        let b=AbrBrush{roundness:Some(0.5),dynamics:AbrDynamics{tip:true,roundness_control:BY_PRESSURE,
            roundness_jitter:0.4,min_roundness:0.25,paint:true,opacity_jitter:0.3,opacity_min:0.2,
            flow_control:BY_PRESSURE,flow_jitter:0.6,flow_min:0.1,..Default::default()},..Default::default()};
        let draft=map_abr_preset(b,Path::new("transfer.abr")).unwrap();
        let d=draft.primary_dynamics;
        assert!(d.flow_pressure&&d.roundness_pressure);
        assert_eq!(d.opacity_jitter,0.3);assert_eq!(d.opacity_min,0.2);
        assert_eq!(d.flow_jitter,0.6);assert_eq!(d.flow_min,0.1);
        assert_eq!(d.roundness_jitter,0.4);assert_eq!(d.roundness_min,0.5);
    }
    #[test]
    fn large_dry_raster_preserves_texture_and_project_extent_at_reduced_resolution(){
        let mut meta=dual_test_meta(1.0);meta.dual=None;
        let mut grain=grain_from_mask(TipMask{width:2,height:1,data:vec![64,64]},1.0,0.9,false).unwrap();
        grain.canvas_fixed=true;
        let mut brush=RuntimeBrush{fixed_grain:Some(grain),dual_tip:None,meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let mut stroke=dual_test_stroke();
        stroke.points[1].x=5010.0;
        let (textured,x,y,step)=dynamic_color_raster(&stroke,&brush,[30,80,150,255]).unwrap();
        assert!(step>1);assert!(textured.width()<=4096);
        assert!(u64::from(textured.width())*u64::from(textured.height())<=MAX_WET_PIXELS);
        assert!(x as f32+textured.width() as f32*step as f32>=5010.0);
        assert!(textured.pixels().iter().any(|p|p.alpha()>0));
        brush.fixed_grain=None;
        let (plain,px,py,ps)=dynamic_color_raster(&stroke,&brush,[30,80,150,255]).unwrap();
        assert_eq!((px,py,ps),(x,y,step));assert_ne!(textured.data(),plain.data());
        let transform=dynamic_raster_transform(11,23,2);
        let mut point=[tiny_skia::Point::from_xy(3.0,4.0)];
        transform.map_points(&mut point);
        assert_eq!((point[0].x,point[0].y),(17.0,31.0));
        assert_eq!(dynamic_raster_dimensions(100,100,&[]),Some((100,100,1)));
        assert!(dynamic_raster_dimensions(1_000_000,1_000_000,&[]).is_none());
    }
    #[test]
    fn independent_dual_raster_contains_primary_and_secondary_coverage(){
        let stroke=dual_test_stroke();
        let mut with_meta=dual_test_meta(1.0);
        let with_dual=RuntimeBrush{fixed_grain:None,dual_tip:Some(Arc::new(round_tip(12,0.9))),
            meta:with_meta.clone(),tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let (with_pix,_,_,_)=dynamic_color_raster(&stroke,&with_dual,[30,80,150,255]).unwrap();
        with_meta.dual=None;
        let primary=RuntimeBrush{fixed_grain:None,dual_tip:None,meta:with_meta,
            tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let (primary_pix,_,_,_)=dynamic_color_raster(&stroke,&primary,[30,80,150,255]).unwrap();
        assert_ne!(with_pix.data(),primary_pix.data(),
            "independent secondary stamps must change the rendered raster even when their coverage stays inside the primary tip");
    }
    #[test]
    fn secondary_spacing_scales_with_its_own_tip_size(){
        let mut meta=dual_test_meta(1.0);meta.spacing=0.2;
        let brush=RuntimeBrush{fixed_grain:None,dual_tip:Some(Arc::new(round_tip(12,0.9))),meta,
            tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        let dual=brush.meta.dual.as_ref().unwrap();
        assert!((dual_spacing_ratio(&brush,dual)-0.2).abs()<0.001);
    }
    #[test]
    fn independent_secondary_count_and_pressure_are_applied_deterministically(){
        let stroke=dual_test_stroke();
        let make=|pressure_count:bool,count:u8|{
            let mut meta=dual_test_meta(1.0);
            let d=meta.dual.as_mut().unwrap();d.scatter_count=count;d.count_jitter=0.0;d.count_pressure=pressure_count;
            RuntimeBrush{fixed_grain:None,dual_tip:Some(Arc::new(round_tip(12,0.9))),meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None}
        };
        let mut single=Vec::new();emit_dual_stamps(&stroke,&make(false,1),Some(8000),|s|single.push(s));
        let mut quadruple=Vec::new();emit_dual_stamps(&stroke,&make(false,4),Some(8000),|s|quadruple.push(s));
        assert_eq!(quadruple.len(),single.len()*4);
        let high_meta=make(true,4).meta.dual.unwrap();
        let low_meta=make(true,4).meta.dual.unwrap();
        let seed=hash_id(&stroke_cache_token(&stroke)).wrapping_add(hash_id("dual-test"));
        assert_eq!(dual_stamp_count(&high_meta,1.0,seed,0),4);
        assert_eq!(dual_stamp_count(&low_meta,0.1,seed,0),1);
        assert_eq!(dual_stamp_count(&high_meta,1.0,seed,0),
            dual_stamp_count(&high_meta,1.0,seed,0),"count jitter must be deterministic for a stable dab");
    }
    #[test]
    fn dense_secondary_stamps_preserve_both_ends_within_budget(){
        let mut stroke=dual_test_stroke();
        stroke.points[1].x=40_010.0;
        let mut meta=dual_test_meta(0.1);
        let dual=meta.dual.as_mut().unwrap();
        dual.scatter=0.0;
        dual.scatter_count=16;
        dual.count_jitter=0.0;
        let brush=RuntimeBrush{fixed_grain:None,dual_tip:Some(Arc::new(round_tip(12,0.9))),
            meta,tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None};
        for budget in [2usize,17,128,8000]{
            let mut stamps=Vec::new();
            emit_dual_stamps(&stroke,&brush,Some(budget),|s|stamps.push(s));
            assert!(!stamps.is_empty()&&stamps.len()<=budget);
            assert!((stamps.first().unwrap().center[0]-10.0).abs()<0.1);
            assert!((stamps.last().unwrap().center[0]-40_010.0).abs()<0.1);
        }
        let mut export=Vec::new();
        emit_dual_stamps(&stroke,&brush,None,|s|export.push(s));
        assert!(export.len()<=MAX_SECONDARY_EXPORT_STAMPS);
        assert!((export.last().unwrap().center[0]-40_010.0).abs()<0.1);
        let mut zero=0;
        emit_dual_stamps(&stroke,&brush,Some(0),|_|zero+=1);
        assert_eq!(zero,0);
    }
    #[test]
    fn independent_secondary_stream_has_own_spacing_and_stable_jitter(){
        let stroke=dual_test_stroke();
        let make=|spacing|{
            let mut meta=dual_test_meta(spacing);
            let d=meta.dual.as_mut().unwrap();d.size_jitter=0.25;d.scatter_both_axes=true;
            d.scatter_pressure=true;d.flip_x=true;d.flip_y=true;
            RuntimeBrush{fixed_grain:None,dual_tip:Some(Arc::new(round_tip(12,0.9))),meta,
                tips:vec![Arc::new(round_tip(24,0.9))],icon:None,hokusai:None}
        };
        let mut normal=Vec::new();emit_dual_stamps(&stroke,&make(1.0),Some(8000),|s|normal.push(s));
        let mut dense=Vec::new();emit_dual_stamps(&stroke,&make(0.5),Some(8000),|s|dense.push(s));
        assert!(!normal.is_empty());assert!(normal.iter().all(|s|s.is_dual));
        assert!(dense.len()>normal.len());
        let mut repeat=Vec::new();emit_dual_stamps(&stroke,&make(1.0),Some(8000),|s|repeat.push(s));
        assert_eq!(normal.len(),repeat.len());
        for (a,b) in normal.iter().zip(repeat.iter()){
            assert_eq!(a.center,b.center);assert_eq!(a.along,b.along);assert_eq!(a.across,b.across);
        }
    }
}


/// Destination-aware wet pickup; commit bakes an embedded raster patch.
pub fn wet_mix_for_stroke(stroke:&Stroke)->bool{
    let Some(id)=stroke_custom_id(stroke) else{return false;};
    runtime().read().ok().and_then(|m|m.get(id).map(|b|wet_enabled(&b.meta))).unwrap_or(false)
}
pub(crate) fn displacement_for_stroke(stroke:&Stroke)->Option<SmudgeSettings>{
    let id=stroke_custom_id(stroke)?;
    let brushes=runtime().read().ok()?;
    let meta=&brushes.get(id)?.meta;
    if meta.media.is_some(){return None;}
    meta.smudge.filter(|s|s.displacement).map(SmudgeSettings::normalized)
}
pub fn pure_smudge_for_stroke(stroke:&Stroke)->bool{
    let Some(id)=stroke_custom_id(stroke) else{return false;};
    runtime().read().ok().and_then(|m|m.get(id).map(|b|
        b.meta.media.is_none()&&b.meta.smudge.is_some_and(|s|s.normalized().mix==1.0))).unwrap_or(false)
}
fn wet_enabled(meta:&CustomBrushMeta)->bool{
    if meta.media.is_some(){return true;}
    if let Some(s)=meta.smudge.map(SmudgeSettings::normalized){s.displacement||s.mix>0.0}
    else{meta.wet_mix.is_finite()&&meta.wet_mix>0.01}
}
const MAX_WET_PIXELS:u64=4*1024*1024;
const MAX_WET_WORK:u64=24*1024*1024;
#[derive(Clone,Copy)]
struct WetBudget{
    pixels:u64,work:u64,points:usize,previous:usize,previous_points:usize,
}
const WET_COMMIT:WetBudget=WetBudget{pixels:MAX_WET_PIXELS,work:MAX_WET_WORK,
    points:20_000,previous:2048,previous_points:500_000};
// A conservative live budget. The full commit budget is unchanged.
const WET_PREVIEW:WetBudget=WetBudget{pixels:128*1024,work:512*1024,
    points:256,previous:32,previous_points:4096};
impl WetBudget{
    fn accepts_history(self,previous:&[Stroke])->bool{
        previous.len()<=self.previous&&previous.iter().fold(0usize,|n,s|n.saturating_add(s.points.len()))<=self.previous_points
    }
    fn accepts_crop(self,w:u32,h:u32,work:u64)->bool{
        w>0&&h>0&&u64::from(w)*u64::from(h)<=self.pixels&&work<=self.work
    }
}
#[derive(Clone,Copy)]
struct WetReservoir{
    paint:[f32;3],loaded:[f32;3],amount:f32,
    smudge:Option<SmudgeSettings>,load:f32,wet_color_model:WetColorModel,media:Option<MediaSettings>,
}
impl WetReservoir{
    fn new(paint:[f32;3],amount:f32)->Self{Self{paint,loaded:paint,amount,smudge:None,wet_color_model:WetColorModel::Rgb,media:None,load:0.0}}
    fn with_smudge(paint:[f32;3],amount:f32,smudge:Option<SmudgeSettings>)->Self{
        Self{smudge:smudge.map(SmudgeSettings::normalized),..Self::new(paint,amount)}
    }
    fn with_media(mut self,media:Option<MediaSettings>)->Self{
        self.media=media.map(MediaSettings::normalized);
        if let Some(m)=self.media{self.load=m.paint_load;}
        self
    }
    // Artistic, deterministic pigment transport per dab. Dilution
    // reduces pigment coverage; no persistent fluid or height field.
    fn media_deposit(&mut self,m:MediaSettings,sample:Option<([f32;3],f32)>,pressure:f32)->([f32;3],f32){
        let pressure=if pressure.is_finite(){pressure.clamp(0.0,1.0)}else{0.0};
        let (pickup_rate,transfer_rate,opacity_scale)=match m.kind{
            MediaKind::Oil=>(0.55,0.006,1.0),
            MediaKind::Watercolor=>(0.30,0.012,0.65),
            MediaKind::Ink=>(0.08,0.018,0.95),
        };
        let mobility=m.fluidity*(1.0-0.8*m.viscosity);
        if let Some((rgb,coverage))=sample{
            let pickup=(pickup_rate*mobility*coverage*pressure).clamp(0.0,1.0);
            let retained=self.load*(1.0-pickup);
            let total=retained+pickup;
            if total>0.0{
                self.loaded=self.wet_color_model.mix(self.loaded,rgb,pickup/total);
                self.load=total;
            }
        }
        let transfer=(0.25+0.75*pressure)*(0.35+0.65*mobility);
        let strength=(self.load*(1.0-m.dilution)*opacity_scale*
            (0.15+0.85*m.accumulation)*(0.4+0.6*transfer)).clamp(0.0,1.0);
        self.load=(self.load*(1.0-transfer_rate*transfer*(0.5+0.5*m.accumulation))).clamp(0.0,1.0);
        (self.loaded,strength)
    }
    fn dab(&mut self,sample:Option<[f32;3]>)->[f32;3]{
        if let Some(sample)=sample{self.loaded=self.wet_color_model.mix(self.loaded,sample,self.amount);}
        self.wet_color_model.mix(self.paint,self.loaded,self.amount)
    }
    // Load represents the amount of sampled paint carried by this tip.
    // Retention is per dab, not wall-clock drying. Pure smudge starts
    // empty, so it cannot paint the foreground color onto blank pixels.
    fn deposit(&mut self,sample:Option<([f32;3],f32)>,pressure:f32)->([f32;3],f32){
        if let Some(m)=self.media{return self.media_deposit(m,sample,pressure);}
        let Some(settings)=self.smudge else{return (self.dab(sample.map(|s|s.0)),1.0);};
        self.load*=settings.retention;
        if let Some((rgb,coverage))=sample{
            let response=if settings.pressure_pickup{
                if pressure.is_finite(){pressure.clamp(0.0,1.0)}else{0.0}
            }else{1.0};
            let pickup=(settings.pickup*coverage*response).clamp(0.0,1.0);
            let retained=self.load*(1.0-pickup);
            let total=retained+pickup;
            if total>0.0{
                self.loaded=self.wet_color_model.mix(self.loaded,rgb,pickup/total);
                self.load=total;
            }
        }
        let foreground=1.0-settings.mix;
        let carried=settings.mix*self.load;
        let strength=(foreground+carried).clamp(0.0,1.0);
        let rgb=if strength>0.0{self.wet_color_model.mix(self.paint,self.loaded,carried/strength)}else{self.paint};
        (rgb,strength)
    }
}
use crate::raster_tiles::RgbaTiles;

// Share the exact alpha-aware pickup math with dense reference tests.
trait WetPixels{
    fn width(&self)->u32;
    fn height(&self)->u32;
    fn pixel(&self,i:usize)->[u8;4];
}
impl WetPixels for RgbaTiles{
    fn width(&self)->u32{RgbaTiles::width(self)}
    fn height(&self)->u32{RgbaTiles::height(self)}
    fn pixel(&self,i:usize)->[u8;4]{RgbaTiles::pixel(self,i).unwrap_or([0;4])}
}
#[cfg(test)]
impl WetPixels for Pixmap{
    fn width(&self)->u32{Pixmap::width(self)}
    fn height(&self)->u32{Pixmap::height(self)}
    fn pixel(&self,i:usize)->[u8;4]{
        let p=&self.data()[i*4..i*4+4];[p[0],p[1],p[2],p[3]]
    }
}
#[cfg(test)]
fn pickup_color(back:&Pixmap,x:f32,y:f32)->Option<[f32;3]>{
    pickup_sample(back,x,y).map(|s|s.0)
}
fn pickup_sample(back:&impl WetPixels,x:f32,y:f32)->Option<([f32;3],f32)>{
    let mut accum=[0.0f32;3];let mut weight=0.0;
    for dy in -1..=1{for dx in -1..=1{
        let px=x.floor() as i32+dx;let py=y.floor() as i32+dy;
        if px<0||py<0||px>=back.width() as i32||py>=back.height() as i32{continue;}
        let i=py as usize*back.width() as usize+px as usize;
        let p=back.pixel(i);
        for k in 0..3{accum[k]+=p[k] as f32;}
        weight+=p[3] as f32;
    }}
    if weight<1.0{return None;}
    Some((accum.map(|x|(x/weight).clamp(0.0,1.0)),(weight/(9.0*255.0)).clamp(0.0,1.0)))
}
// Fixed-cost quadrature over the rotated and scaled tip footprint.
// Transparent mask regions do not contribute; pixels outside the canvas
// contribute no paint. Premultiplied RGB is divided by alpha weight.
// Local moisture map: low 8 bits are quantized moisture, upper 24
// bits store last update ordinal. Canonical dab budgets are far below
// 2^24. Initial history is dry. Lazy linear decay avoids whole-crop
// updates each dab and makes replay independent of frame rate.
#[derive(Clone)]
struct WetnessField{
    cells:crate::raster_tiles::TilePlane<u32>,
    settings:WetnessSettings,
}
impl WetnessField{
    fn new(w:u32,h:u32,settings:WetnessSettings)->Result<Self,String>{
        let count=u64::from(w)*u64::from(h);
        if count>MAX_WET_PIXELS{return Err("Moisture field exceeds crop budget".into());}
        let cells=crate::raster_tiles::TilePlane::new(w,h,0,count)?;
        Ok(Self{cells,settings:settings.normalized()})
    }
    fn moisture(&self,i:usize,ordinal:u32)->f32{
        let cell=self.cells.get_linear(i).unwrap_or(0);
        moisture_value(cell,ordinal,self.settings.drying)
    }
    fn deposit(&mut self,i:usize,ordinal:u32,alpha:f32)->Result<(),String>{
        let old=self.moisture(i,ordinal);
        let added=(alpha*self.settings.moisture).clamp(0.,1.);
        let wet=old+(1.-old)*added;
        let quantized=(wet*255.).round() as u32;
        // Zero moisture has no useful age and does not require a tile.
        let cell=if quantized==0{0}else{(ordinal.min(0x00ff_ffff)<<8)|quantized};
        self.cells.replace_linear(i,cell)?;
        Ok(())
    }
    fn pickup(&self,back:&impl WetPixels,x:f32,y:f32,ordinal:u32)->Option<([f32;3],f32)>{
        let mut rgb=[0.0f32;3];let mut weight=0.0;
        for dy in -1..=1{for dx in -1..=1{
            let px=x.floor() as i32+dx;let py=y.floor() as i32+dy;
            if px<0||py<0||px>=back.width() as i32||py>=back.height() as i32{continue;}
            let i=py as usize*back.width() as usize+px as usize;
            let wet=self.moisture(i,ordinal);
            let available=self.settings.rewet+(1.-self.settings.rewet)*wet;
            let p=back.pixel(i);
            for k in 0..3{rgb[k]+=p[k] as f32*available;}
            weight+=p[3] as f32*available;
        }}
        if weight<1.0{return None;}
        Some((rgb.map(|v|(v/weight).clamp(0.,1.)),(weight/(9.*255.)).clamp(0.,1.)))
    }
}
fn moisture_value(cell:u32,ordinal:u32,drying:f32)->f32{
    let age=ordinal.saturating_sub(cell>>8) as f32;
    ((cell&255) as f32/255.-age*drying*0.04).clamp(0.,1.)
}

// One active session, keyed by exact committed history and authored layer/frame.
// Optional saved state lives outside the drawing/network payload.
const SESSION_MOISTURE_CELLS:u64=512*1024;
const SESSION_HISTORY_BYTES:usize=2*1024*1024;
type WetContext=(usize,usize,u32,u32);
pub(crate) struct SessionMoisture{
    canvas:(u32,u32),settings:WetnessSettings,next_ordinal:u32,generation:u64,
    cells:crate::raster_tiles::TilePlane<u32>,
}
impl SessionMoisture{
    fn compatible(&self,canvas:(u32,u32),settings:WetnessSettings,generation:u64)->bool{
        self.canvas==canvas&&self.settings==settings&&settings.persistent&&self.generation==generation&&
            self.next_ordinal<=0x00ff_ffff-8000
    }
    fn seed_crop(&self,field:&mut WetnessField,crop:(u32,u32,u32,u32))->Result<(),String>{
        let (ox,oy,w,h)=crop;
        // The local crop is independently bounded by the wet render budget.
        // Only copy live cells from allocated session tiles.
        self.cells.visit_nondefault(|x,y,value|->Result<(),String>{
            if x>=ox&&y>=oy&&x-ox<w&&y-oy<h&&moisture_value(value,self.next_ordinal,self.settings.drying)>0.{
                field.cells.replace_linear((y-oy) as usize*w as usize+(x-ox) as usize,value)?;
            }
            Ok(())
        })
    }
    fn merge(previous:Option<&Self>,field:&WetnessField,canvas:(u32,u32),
        crop:(u32,u32,u32,u32),next_ordinal:u32,generation:u64)->Result<Self,String>{
        if next_ordinal>0x00ff_ffff-8000{return Err("Moisture clock limit".into());}
        let mut cells=crate::raster_tiles::TilePlane::new(canvas.0,canvas.1,0,SESSION_MOISTURE_CELLS)?;
        let (ox,oy,w,h)=crop;
        let drying=field.settings.drying;
        // Retain live cells outside the current crop and replace the
        // complete crop with the authoritative final local moisture.
        if let Some(old)=previous{
            old.cells.visit_nondefault(|x,y,value|->Result<(),String>{
                if !(x>=ox&&y>=oy&&x-ox<w&&y-oy<h)&&moisture_value(value,next_ordinal,drying)>0.{
                    cells.replace_linear(y as usize*canvas.0 as usize+x as usize,value)?;
                }
                Ok(())
            })?;
        }
        field.cells.visit_nondefault(|x,y,value|->Result<(),String>{
            if moisture_value(value,next_ordinal,drying)>0.{
                cells.replace_linear((y+oy) as usize*canvas.0 as usize+(x+ox) as usize,value)?;
            }
            Ok(())
        })?;
        Ok(Self{canvas,settings:field.settings,next_ordinal,generation,cells})
    }
}
// Optional file-envelope metadata, never a network operation.
mod moisture_archive{
    use super::*;
    use sha2::{Digest,Sha256};
    const MAGIC:&[u8;8]=b"STMOIST1";
    const HEADER:usize=8+4*8+32;
    const CHECKSUM:usize=32;
    pub(super) const MAX_ARCHIVE:usize=HEADER+SESSION_MOISTURE_CELLS as usize*8+CHECKSUM;
    fn history_digest(context:WetContext,history:&[Stroke])->Result<[u8;32],String>{
        // Restrict portable replay to baked patches, not live external
        // brush resources whose definitions could change after reopening.
        if history.len()>2048||history.iter().any(|s|!crate::raster_patch::is_patch(s)){
            return Err("Portable moisture requires bounded baked raster history".into());
        }
        struct BoundedHash{hash:Sha256,bytes:usize}
        impl std::io::Write for BoundedHash{
            fn write(&mut self,buf:&[u8])->std::io::Result<usize>{
                let next=self.bytes.saturating_add(buf.len());
                if next>SESSION_HISTORY_BYTES{
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData,"Moisture history exceeds serialized byte limit"));
                }
                self.hash.update(buf);self.bytes=next;Ok(buf.len())
            }
            fn flush(&mut self)->std::io::Result<()>{Ok(())}
        }
        let mut sink=BoundedHash{hash:Sha256::new(),bytes:0};
        sink.hash.update(b"stick-moisture-history-v1");
        for value in [context.0 as u64,context.1 as u64,u64::from(context.2),u64::from(context.3)]{
            sink.hash.update(value.to_le_bytes());
        }
        serde_json::to_writer(&mut sink,history).map_err(|e|e.to_string())?;
        Ok(sink.hash.finalize().into())
    }
    fn read(bytes:&[u8],offset:usize)->Result<u32,String>{
        Ok(u32::from_le_bytes(bytes.get(offset..offset+4).ok_or("Truncated moisture archive")?
            .try_into().map_err(|_|"Invalid moisture integer")?))
    }
    fn valid_context(context:WetContext)->bool{
        context.1>0&&context.2>0&&context.3>0&&context.2<=8192&&context.3<=8192
    }
    pub(super) fn encode(context:WetContext,history:&[Stroke],state:&SessionMoisture)->Result<Vec<u8>,String>{
        if !valid_context(context)||!state.compatible((context.2,context.3),state.settings,state.generation)||
            state.settings!=state.settings.normalized()||state.next_ordinal==0{
            return Err("Invalid portable moisture state".into());
        }
        let digest=history_digest(context,history)?;
        let mut records=Vec::<(u32,u32)>::new();
        state.cells.visit_nondefault(|x,y,value|->Result<(),String>{
            if x>=context.2||y>=context.3||value&255==0||value>>8>=state.next_ordinal{
                return Err("Invalid moisture cell".into());
            }
            if moisture_value(value,state.next_ordinal,state.settings.drying)>0.{
                if records.len()>=SESSION_MOISTURE_CELLS as usize{return Err("Too many moisture cells".into());}
                records.try_reserve(1).map_err(|_|"Could not allocate moisture records")?;
                records.push((y*context.2+x,value));
            }
            Ok(())
        })?;
        records.sort_unstable_by_key(|r|r.0);
        let mut out=Vec::new();
        out.try_reserve_exact(HEADER+records.len()*8+CHECKSUM).map_err(|_|"Could not allocate moisture archive")?;
        out.extend_from_slice(MAGIC);
        for value in [context.2,context.3,state.next_ordinal,state.settings.moisture.to_bits(),
            state.settings.drying.to_bits(),state.settings.rewet.to_bits(),records.len() as u32,0]{
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&digest);
        for (index,value) in records{
            out.extend_from_slice(&index.to_le_bytes());out.extend_from_slice(&value.to_le_bytes());
        }
        let checksum=Sha256::digest(&out);
        out.extend_from_slice(&checksum);
        Ok(out)
    }
    pub(super) fn decode(bytes:&[u8],context:WetContext,history:&[Stroke],generation:u64)->Result<SessionMoisture,String>{
        if !valid_context(context)||bytes.len()<HEADER+CHECKSUM||bytes.len()>MAX_ARCHIVE||
            bytes.get(..8)!=Some(MAGIC.as_slice()){
            return Err("Invalid moisture archive header or size".into());
        }
        let (w,h,next)=(read(bytes,8)?,read(bytes,12)?,read(bytes,16)?);
        let settings=WetnessSettings{moisture:f32::from_bits(read(bytes,20)?),
            drying:f32::from_bits(read(bytes,24)?),rewet:f32::from_bits(read(bytes,28)?),persistent:true};
        let count=read(bytes,32)? as usize;
        if (w,h)!=(context.2,context.3)||next==0||next>0x00ff_ffff-8000||
            settings!=settings.normalized()||count>SESSION_MOISTURE_CELLS as usize||
            read(bytes,36)?!=0||bytes.len()!=HEADER+count*8+CHECKSUM{
            return Err("Invalid moisture archive metadata".into());
        }
        let body=bytes.len()-CHECKSUM;
        if Sha256::digest(&bytes[..body]).as_slice()!=&bytes[body..]{
            return Err("Moisture archive checksum mismatch".into());
        }
        if bytes[40..HEADER]!=history_digest(context,history)?{
            return Err("Moisture archive belongs to a different raster history".into());
        }
        let mut cells=crate::raster_tiles::TilePlane::new(w,h,0,SESSION_MOISTURE_CELLS)?;
        let mut previous=None;
        for i in 0..count{
            let index=read(bytes,HEADER+i*8)?;
            let value=read(bytes,HEADER+i*8+4)?;
            if u64::from(index)>=u64::from(w)*u64::from(h)||previous.is_some_and(|p|index<=p)||
                value&255==0||value>>8>=next||moisture_value(value,next,settings.drying)<=0.{
                return Err("Invalid moisture record".into());
            }
            cells.replace_linear(index as usize,value)?;
            previous=Some(index);
        }
        Ok(SessionMoisture{canvas:(w,h),settings,next_ordinal:next,generation,cells})
    }
    #[cfg(test)]
    fn resign(bytes:&mut [u8]){
        let body=bytes.len()-CHECKSUM;
        let checksum=Sha256::digest(&bytes[..body]);
        bytes[body..].copy_from_slice(&checksum);
    }
    #[test]
    fn portable_moisture_round_trip_and_history_binding(){
        let context=(0,1,7680,4320);
        let settings=WetnessSettings{persistent:true,drying:0.1,..Default::default()};
        let mut field=WetnessField::new(4,4,settings).unwrap();
        field.deposit(0,0,1.).unwrap();field.deposit(15,1,1.).unwrap();
        let state=SessionMoisture::merge(None,&field,(context.2,context.3),(127,127,4,4),2,7).unwrap();
        let mut p=Pixmap::new(4,4).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(200,80,40,255));
        let history=vec![crate::raster_patch::from_pixmap_tiled(&p,(127,127)).unwrap()];
        let bytes=encode(context,&history,&state).unwrap();
        let reopened=decode(&bytes,context,&history,19).unwrap();
        assert_eq!(reopened.generation,19);
        assert_eq!(reopened.next_ordinal,2);
        assert_eq!(reopened.settings,settings);
        assert_eq!(encode(context,&history,&reopened).unwrap(),bytes);
        let mut altered=history.clone();altered[0].opacity=0.5;
        assert!(decode(&bytes,context,&altered,19).is_err());
        assert!(decode(&bytes,(1,1,7680,4320),&history,19).is_err());
        assert!(decode(&bytes,context,&[],19).is_err());
    }
    #[test]
    fn portable_moisture_rejects_malformed_records_and_limits(){
        let context=(0,1,256,256);
        let settings=WetnessSettings{persistent:true,drying:0.,..Default::default()};
        let mut field=WetnessField::new(4,4,settings).unwrap();
        field.deposit(0,0,1.).unwrap();field.deposit(1,0,1.).unwrap();
        let state=SessionMoisture::merge(None,&field,(256,256),(0,0,4,4),1,0).unwrap();
        let bytes=encode(context,&[],&state).unwrap();
        assert!(decode(&bytes,context,&[],0).is_ok());
        assert!(decode(&bytes[..bytes.len()-1],context,&[],0).is_err());
        let mut corrupt=bytes.clone();corrupt[HEADER]^=1;
        assert!(decode(&corrupt,context,&[],0).is_err());
        // Recompute the checksum to ensure structural validation is
        // independently exercised, not just checksum rejection.
        for (offset,value) in [(8,257),(16,0),(20,f32::NAN.to_bits()),(32,u32::MAX),(36,1),
            (HEADER+8,0),(HEADER,65_536),(HEADER+4,256|255),(HEADER+4,0)]{
            let mut bad=bytes.clone();bad[offset..offset+4].copy_from_slice(&value.to_le_bytes());
            resign(&mut bad);
            assert!(decode(&bad,context,&[],0).is_err(),"bad field {offset}");
        }
    }
}
/// One optional archive per local project envelope. Never serialized in AniProject.
#[derive(Debug,Clone,Serialize,Deserialize)]
pub(crate) struct SavedMoisture{
    layer:usize,
    frame:usize,
    data:String,
}
impl SavedMoisture{
    const MAX_ENCODED:usize=((moisture_archive::MAX_ARCHIVE+2)/3)*4;

    fn context(&self,project:&crate::project::AniProject)->WetContext{
        (self.layer,self.frame,project.width,project.height)
    }

    fn history(project:&crate::project::AniProject,context:WetContext)->Option<&[Stroke]>{
        if (context.2,context.3)!=(project.width,project.height)||
            context.1==0||context.1>project.total_frames{return None;}
        let layer=project.layers.get(context.0)?;
        let frame=layer.keyframes.get(&context.1)?;
        if !layer.visible||layer.locked||layer.is_guide||layer.is_pose_rig||layer.background.is_some()||
            layer.effect!=crate::project::LayerEffectPreset::None||
            !frame.media_items.is_empty()||!frame.text_items.is_empty()||!frame.symbol_instances.is_empty()||
            frame.motion_tween||frame.tween_mode!=crate::project::TweenMode::None||
            frame.strokes.is_empty(){return None;}
        Some(&frame.strokes)
    }

    fn decoded(&self,project:&crate::project::AniProject)->Option<SessionMoisture>{
        if self.data.len()>Self::MAX_ENCODED{return None;}
        let context=self.context(project);
        let history=Self::history(project,context)?;
        let bytes=base64::engine::general_purpose::STANDARD.decode(&self.data).ok()?;
        moisture_archive::decode(&bytes,context,history,runtime_generation()).ok()
    }

    pub(crate) fn valid_for_project(&self,project:&crate::project::AniProject)->bool{
        self.decoded(project).is_some()
    }
}

/// A history entry already owns the exact project strokes. Retain only
/// the immutable moisture field and context, not another history copy.
/// Restoring is allowed only against that entry's paired project snapshot.
pub(crate) struct MoistureHistorySnapshot{
    context:WetContext,
    state:Arc<SessionMoisture>,
}
impl MoistureHistorySnapshot{
    pub(crate) fn logical_payload_bytes(&self)->u64{
        self.state.cells.logical_payload_bytes()
    }
}
#[derive(Default)]
pub(crate) struct WetSession{
    entry:Option<(WetContext,Vec<Stroke>,Arc<SessionMoisture>)>,
}
impl WetSession{
    pub(crate) fn clear(&mut self){self.entry=None;}
    pub(crate) fn retain(&mut self,context:Option<WetContext>,history:Option<&[Stroke]>){
        if self.entry.as_ref().is_some_and(|(c,h,state)|
            Some(*c)!=context||Some(h.as_slice())!=history||state.generation!=runtime_generation()){
            self.clear();
        }
    }
    fn seed(&self,context:WetContext,history:&[Stroke],settings:WetnessSettings,generation:u64)->Option<Arc<SessionMoisture>>{
        let (c,h,seed)=self.entry.as_ref()?;
        (*c==context&&h==history&&seed.compatible((context.2,context.3),settings,generation)).then(||seed.clone())
    }
    fn snapshot_at_generation(&self,context:WetContext,history:&[Stroke],generation:u64)->Option<MoistureHistorySnapshot>{
        let (c,h,state)=self.entry.as_ref()?;
        (*c==context&&h==history&&state.compatible((context.2,context.3),state.settings,generation))
            .then(||MoistureHistorySnapshot{context,state:state.clone()})
    }
    pub(crate) fn history_snapshot(&self,context:WetContext,history:&[Stroke])->Option<MoistureHistorySnapshot>{
        self.snapshot_at_generation(context,history,runtime_generation())
    }
    pub(crate) fn restore_history(&mut self,snapshot:Option<MoistureHistorySnapshot>,context:Option<WetContext>,history:Option<&[Stroke]>){
        self.clear();
        let (Some(snapshot),Some(context),Some(history))=(snapshot,context,history) else{return;};
        if snapshot.context==context&&snapshot.state.compatible((context.2,context.3),snapshot.state.settings,runtime_generation()){
            self.remember(context,history,Some(snapshot.state));
        }
    }
    pub(crate) fn archive_for_project(&self,project:&crate::project::AniProject,context:WetContext)->Option<SavedMoisture>{
        let history=SavedMoisture::history(project,context)?;
        let snapshot=self.history_snapshot(context,history)?;
        let bytes=moisture_archive::encode(context,history,&snapshot.state).ok()?;
        let data=base64::engine::general_purpose::STANDARD.encode(bytes);
        (data.len()<=SavedMoisture::MAX_ENCODED).then_some(SavedMoisture{layer:context.0,frame:context.1,data})
    }

    pub(crate) fn restore_archive(&mut self,project:&crate::project::AniProject,archive:&SavedMoisture)->Option<WetContext>{
        self.clear();
        let context=archive.context(project);
        let history=SavedMoisture::history(project,context)?;
        let state=Arc::new(archive.decoded(project)?);
        self.remember(context,history,Some(state));
        self.entry.as_ref().map(|_|context)
    }

    pub(crate) fn remember(&mut self,context:WetContext,history:&[Stroke],state:Option<Arc<SessionMoisture>>){
        self.clear();
        let Some(state)=state else{return;};
        // Bound the exact-history copy, including points and embedded
        // patch strings. It is a logical payload estimate, not process RSS.
        let bytes=history.iter().fold(0usize,|n,s|n.saturating_add(std::mem::size_of::<Stroke>())
            .saturating_add(s.points.len().saturating_mul(std::mem::size_of::<crate::project::StrokePoint>()))
            .saturating_add(s.brush_texture_id.as_ref().map_or(0,|id|id.len())));
        if history.len()<=2048&&bytes<=SESSION_HISTORY_BYTES&&state.generation==runtime_generation(){
            self.entry=Some((context,history.to_vec(),state));
        }
    }
}
#[cfg(test)]
pub(crate) fn test_moisture_history_snapshot(context:WetContext)->MoistureHistorySnapshot{
    let settings=WetnessSettings{persistent:true,drying:0.,..Default::default()};
    let mut cells=crate::raster_tiles::TilePlane::new(context.2,context.3,0,SESSION_MOISTURE_CELLS).unwrap();
    // Touch each of the 32 tiles to fill the full logical payload budget.
    for y in (0..context.3).step_by(128){
        for x in (0..context.2).step_by(128){
            cells.replace_linear(y as usize*context.2 as usize+x as usize,255).unwrap();
        }
    }
    MoistureHistorySnapshot{context,state:Arc::new(SessionMoisture{
        canvas:(context.2,context.3),settings,next_ordinal:1,generation:runtime_generation(),cells,
    })}
}
const FOOTPRINT_SAMPLES:u64=25;
fn pickup_footprint(back:&impl WetPixels,cx:f32,cy:f32,stamp:&Stamp,tip:&TipMask)->Option<([f32;3],f32)>{
    let mut rgb=[0.0f32;3];let mut alpha=0.0f32;let mut total=0.0f32;
    for iy in -2..=2{for ix in -2..=2{
        let u=ix as f32*0.4;let v=iy as f32*0.4;
        let weight=sample_mask(tip,(u+1.0)*0.5*tip.width as f32-0.5,
            (v+1.0)*0.5*tip.height as f32-0.5);
        if weight<=0.0{continue;}
        total+=weight;
        let x=(cx+u*stamp.along[0]+v*stamp.across[0]).floor();
        let y=(cy+u*stamp.along[1]+v*stamp.across[1]).floor();
        if !x.is_finite()||!y.is_finite()||x<0.0||y<0.0||x>=back.width() as f32||y>=back.height() as f32{continue;}
        let i=y as usize*back.width() as usize+x as usize;
        let p=back.pixel(i);
        for k in 0..3{rgb[k]+=p[k] as f32*weight;}
        alpha+=p[3] as f32*weight;
    }}
    if alpha<=0.0||total<=0.0{return None;}
    Some((rgb.map(|v|(v/alpha).clamp(0.0,1.0)),(alpha/(255.0*total)).clamp(0.0,1.0)))
}
fn mix_rgb(a:[f32;3],b:[f32;3],amount:f32)->[f32;3]{
    std::array::from_fn(|i|a[i]+(b[i]-a[i])*amount)
}
// Stick-owned artistic hue remapping. RGB yellow (60°) maps to 120°
// on a traditional RYB wheel; green (120°) maps to 180°. Red, blue
// and violet keep their anchors. The inverse is piecewise linear.
const RGB_HUE_ANCHORS:[f32;6]=[0.,60.,120.,240.,300.,360.];
const RYB_HUE_ANCHORS:[f32;6]=[0.,120.,180.,240.,300.,360.];
fn remap_hue(h:f32,from:&[f32;6],to:&[f32;6])->f32{
    let h=h.rem_euclid(360.0);
    for i in 0..5{
        if h<from[i+1]{
            return to[i]+(to[i+1]-to[i])*(h-from[i])/(from[i+1]-from[i]);
        }
    }
    0.0
}
fn artistic_color_encode(rgb:[f32;3])->[f32;3]{
    let [r,g,b]=rgb;
    let value=r.max(g).max(b);
    let chroma=value-r.min(g).min(b);
    if chroma<=1e-7{return [0.,0.,value];}
    let h=if value==r{60.0*((g-b)/chroma).rem_euclid(6.0)}
        else if value==g{60.0*((b-r)/chroma+2.0)}
        else{60.0*((r-g)/chroma+4.0)};
    let angle=remap_hue(h,&RGB_HUE_ANCHORS,&RYB_HUE_ANCHORS).to_radians();
    let (sin,cos)=angle.sin_cos();
    [chroma*cos,chroma*sin,value]
}
fn artistic_color_decode([x,y,value]:[f32;3])->[f32;3]{
    let value=value.clamp(0.0,1.0);
    let c=x.hypot(y).clamp(0.0,value);
    if c<=1e-7{return [value;3];}
    let h=remap_hue(y.atan2(x).to_degrees(),&RYB_HUE_ANCHORS,&RGB_HUE_ANCHORS)/60.0;
    let z=c*(1.0-(h.rem_euclid(2.0)-1.0).abs());
    let rgb=match h.floor() as i32{0=>[c,z,0.],1=>[z,c,0.],2=>[0.,c,z],
        3=>[0.,z,c],4=>[z,0.,c],_=>[c,0.,z]};
    rgb.map(|v|(v+value-c).clamp(0.0,1.0))
}
fn mix_ryb_artistic(a:[f32;3],b:[f32;3],amount:f32)->[f32;3]{
    let clean=|rgb:[f32;3]|rgb.map(|v|if v.is_finite(){v.clamp(0.,1.)}else{0.});
    let (a,b)=(clean(a),clean(b));
    let t=if amount.is_finite(){amount.clamp(0.,1.)}else{0.};
    // Preserve endpoints and identical inputs exactly; neutral colors
    // have zero chroma, so their hue is not invented during mixing.
    if t==0.0||a==b{return a;}
    if t==1.0{return b;}
    artistic_color_decode(mix_rgb(artistic_color_encode(a),artistic_color_encode(b),t))
}
fn over_pixel(pixel:&mut [u8],rgb:[f32;3],alpha:f32){
    let keep=1.0-alpha;
    for i in 0..3{pixel[i]=(rgb[i]*255.0*alpha+pixel[i] as f32*keep).round().clamp(0.0,255.0) as u8;}
    pixel[3]=(255.0*alpha+pixel[3] as f32*keep).round().clamp(0.0,255.0) as u8;
}
fn over_tile_pixel(tiles:&mut RgbaTiles,i:usize,rgb:[f32;3],alpha:f32)->Result<(),String>{
    let mut p=tiles.pixel(i).ok_or("Wet tile coordinate out of bounds")?;
    over_pixel(&mut p,rgb,alpha);
    tiles.replace(i,p)?;
    Ok(())
}
pub fn wet_mix_patch(stroke:&Stroke,previous:&[Stroke],w:u32,h:u32)->Result<Option<Stroke>,String>{
    let (overlay,origin)=wet_mix_render(stroke,previous,w,h,WET_COMMIT)?;
    // An empty pickup is normal (especially pure smudge on a blank layer).
    // Distinguish it from failure to encode a nonempty patch.
    wet_overlay_patch(&overlay,origin)
}
fn wet_overlay_patch(overlay:&Pixmap,origin:(u32,u32))->Result<Option<Stroke>,String>{
    if overlay.data().chunks_exact(4).all(|p|p[3]==0){return Ok(None);}
    crate::raster_patch::from_pixmap_tiled(overlay,origin).map(Some).ok_or_else(||"Could not encode wet stroke".into())
}
/// Cache one transient wet contact, never serialized with the document.
/// Exact history equality is intentional: edits, undo, collaboration and
/// keyframe changes must not accidentally reuse an obsolete backdrop.
#[derive(Default)]
pub struct WetPreviewCache{
    entry:Option<WetPreviewEntry>,
    stream:Option<WetDabStream>,
    seed:Option<Arc<SessionMoisture>>,
    #[cfg(test)]
    reused_dabs:usize,
}
impl WetPreviewCache{
    pub fn clear(&mut self){
        self.entry=None;self.stream=None;self.seed=None;
        #[cfg(test)]
        {self.reused_dabs=0;}
    }
    fn set_seed(&mut self,seed:Option<Arc<SessionMoisture>>){
        let same=match (&self.seed,&seed){
            (Some(a),Some(b))=>Arc::ptr_eq(a,b),(None,None)=>true,_=>false,
        };
        if !same{self.clear();self.seed=seed;}
    }
    fn capture_session(&self)->Option<Arc<SessionMoisture>>{
        let e=self.entry.as_ref()?;
        let field=e.moisture.as_ref()?;
        if !field.settings.persistent{return None;}
        let seed=self.seed.as_deref().filter(|s|s.compatible(e.key.canvas,field.settings,e.generation));
        let next=seed.map_or(0,|s|s.next_ordinal).checked_add(e.stamps.len() as u32)?;
        SessionMoisture::merge(seed,field,e.key.canvas,e.key.crop,next,e.generation).ok().map(Arc::new)
    }
}
// Primary and secondary geometry are streamed independently. Output
// remains primary-first, exactly like the canonical generator.
struct WetDabStream{
    generation:u64,id:String,width:f32,ratio:f32,seed:u32,centers:usize,
    geometry:crate::brush_engine::DenseDabStream,stable:Vec<Stamp>,
    processed:usize,dynamic:DynamicStampState,
    secondary:Option<WetSecondaryStream>,
}
struct WetSecondaryStream{
    ratio:f32,centers:usize,geometry:crate::brush_engine::DenseDabStream,
    stable:Vec<Stamp>,processed:usize,state:DualStampState,
}
impl WetSecondaryStream{
    fn new(width:f32,ratio:f32,centers:usize)->Option<Self>{
        Some(Self{ratio,centers,geometry:crate::brush_engine::DenseDabStream::new(width,ratio,centers)?,
            stable:Vec::new(),processed:0,state:Default::default()})
    }
    fn append(&mut self,stroke:&Stroke,brush:&RuntimeBrush,dual:&DualMeta,tip:&TipMask,
        budget:usize,copies:usize,seed:u32,output:&mut Vec<Stamp>)->Option<()>{
        if !self.geometry.append(&stroke.points){return None;}
        for sample in self.geometry.stable().iter().copied().skip(self.processed){
            self.state.paint(stroke,brush,dual,tip,budget,copies,seed,sample.0,sample.1,|s|self.stable.push(s));
        }
        self.processed=self.geometry.stable().len();
        output.extend_from_slice(&self.stable);
        if let Some(sample)=self.geometry.endpoint(){
            let mut provisional=self.state;
            provisional.paint(stroke,brush,dual,tip,budget,copies,seed,sample.0,sample.1,|s|output.push(s));
        }
        Some(())
    }
}
impl WetDabStream{
    fn generate(slot:&mut Option<Self>,stroke:&Stroke,brush:&RuntimeBrush,generation:u64)->Option<Vec<Stamp>>{
        if brush.tips.is_empty(){*slot=None;return None;}
        let secondary=brush.meta.dual.as_ref().filter(|d|d.independent);
        let secondary_tip=if secondary.is_some(){
            match brush.dual_tip.as_deref().filter(|tip|grain_mask_valid(tip)){
                Some(tip)=>Some(tip),None=>{*slot=None;return None;}
            }
        }else{None};
        let dynamics=brush.meta.primary_dynamics.clone().normalized();
        let dynamic=dynamics!=PrimaryDynamics::default();
        // Legacy dynamic seeds hash the full path and change on append.
        // Only stable per-contact tokens can use this streaming path.
        if (dynamic||secondary.is_some())&&stroke.brush_texture_id.as_deref().and_then(|v|v.strip_prefix("custom:"))
            .and_then(|v|v.split_once(':')).is_none(){
            *slot=None;return None;
        }
        let spacing=match brush.meta.render_mode{
            CustomBrushRenderMode::Continuous=>brush.meta.spacing.clamp(0.04,0.35),
            CustomBrushRenderMode::Stamp=>brush.meta.spacing,
        };
        let ratio=(spacing*2.0*brush.meta.tip_scale).clamp(0.01,2.0);
        let budget=8000usize;
        let copies=if dynamic{(dynamics.scatter_count as usize).min((budget/2).max(1))}else{1};
        let centers=(budget/copies).max(2);
        let seed=if dynamic||secondary.is_some(){hash_id(&stroke_cache_token(stroke)).wrapping_add(hash_id(&brush.meta.id))}else{0};
        let secondary_spec=secondary.map(|d|{
            let copies=(d.scatter_count.clamp(1,16) as usize).min((budget/2).max(1));
            (dual_spacing_ratio(brush,d),(budget/copies).max(2),copies)
        });
        let compatible=slot.as_ref().is_some_and(|s|s.generation==generation&&s.id==brush.meta.id&&
            s.width==stroke.base_width&&s.ratio==ratio&&s.centers==centers&&s.seed==seed&&
            s.secondary.as_ref().map(|v|(v.ratio,v.centers))==secondary_spec.map(|(r,c,_)|(r,c)));
        if !compatible{*slot=None;}
        if slot.as_mut().is_some_and(|s|!s.geometry.append(&stroke.points)){*slot=None;}
        if slot.is_none(){
            let mut geometry=crate::brush_engine::DenseDabStream::new(stroke.base_width,ratio,centers)?;
            if !geometry.append(&stroke.points){return None;}
            *slot=Some(Self{generation,id:brush.meta.id.clone(),width:stroke.base_width,ratio,seed,centers,
                geometry,stable:Vec::new(),processed:0,dynamic:Default::default(),
                secondary:match secondary_spec{
                    Some((r,c,_))=>Some(WetSecondaryStream::new(stroke.base_width,r,c)?),None=>None
                }});
        }
        let stream=slot.as_mut()?;
        for (i,sample) in stream.geometry.stable().iter().copied().enumerate().skip(stream.processed){
            if dynamic{
                stream.dynamic.paint(stroke,brush,&dynamics,budget,copies,seed,sample,|stamp|stream.stable.push(stamp));
            }else{
                stream.stable.push(basic_stamp(stroke,brush,sample.0,sample.1,i as u32));
            }
        }
        stream.processed=stream.geometry.stable().len();
        let mut stamps=stream.stable.clone();
        if let Some(sample)=stream.geometry.endpoint(){
            if dynamic{
                let mut provisional=stream.dynamic;
                provisional.paint(stroke,brush,&dynamics,budget,copies,seed,sample,|stamp|stamps.push(stamp));
            }else{
                stamps.push(basic_stamp(stroke,brush,sample.0,sample.1,stamps.len() as u32));
            }
        }
        if let (Some(dual),Some(tip),Some((_,_,copies)))=(secondary,secondary_tip,secondary_spec){
            let appended=stream.secondary.as_mut()?.append(stroke,brush,dual,tip,budget,copies,seed,&mut stamps);
            if appended.is_none(){
                // Either sampler can hit its own budget or reject edited
                // input. Never combine partial streams with stale geometry.
                *slot=None;return None;
            }
        }
        Some(stamps)
    }
}
struct WetPreviewEntry{
    generation:u64, history:Vec<Stroke>, key:WetRenderKey, stamps:Vec<Stamp>,
    input:Stroke,
    // Unmodified history crop is needed to prove overlap parity when a
    // larger crop is replayed. All three surfaces obey the preview cap.
    baseline:Pixmap, back:RgbaTiles, overlay:RgbaTiles, reservoir:WetReservoir,
    moisture:Option<WetnessField>,
    checkpoints:Vec<WetCheckpoint>,
}
const MAX_WET_CHECKPOINTS:usize=2;
// Conservative per-cache snapshot payload ceiling; shared tiles are
// counted once per snapshot. Active surfaces and dense baseline are separate.
const MAX_WET_CHECKPOINT_BYTES:u64=2*1024*1024;
struct WetCheckpoint{
    count:usize,back:RgbaTiles,overlay:RgbaTiles,reservoir:WetReservoir,moisture:Option<WetnessField>,
}
fn common_stamp_prefix(old:&[Stamp],new:&[Stamp])->usize{
    old.iter().zip(new).take_while(|(a,b)|a==b).count()
}
fn checkpoint_targets(count:usize)->[usize;2]{
    [count.saturating_sub(32),count.saturating_sub(1)]
}
fn wet_snapshot_bytes(back:&RgbaTiles,overlay:&RgbaTiles,moisture:Option<&WetnessField>)->u64{
    back.logical_payload_bytes().saturating_add(overlay.logical_payload_bytes())
        .saturating_add(moisture.map_or(0,|f|f.cells.logical_payload_bytes()))
}
fn remember_wet_checkpoint(checkpoints:&mut Vec<WetCheckpoint>,count:usize,
    back:&RgbaTiles,overlay:&RgbaTiles,reservoir:WetReservoir,moisture:Option<&WetnessField>){
    if count==0||checkpoints.iter().any(|c|c.count==count){return;}
    // Keep newest eligible snapshots within the conservative logical
    // payload limit. Missing checkpoints simply trigger full replay.
    let bytes=wet_snapshot_bytes(back,overlay,moisture);
    if bytes>MAX_WET_CHECKPOINT_BYTES{return;}
    while checkpoints.len()>=MAX_WET_CHECKPOINTS||
        checkpoints.iter().fold(bytes,|n,c|n.saturating_add(wet_snapshot_bytes(&c.back,&c.overlay,c.moisture.as_ref())))>MAX_WET_CHECKPOINT_BYTES{
        checkpoints.remove(0);
    }
    checkpoints.push(WetCheckpoint{count,back:back.clone(),overlay:overlay.clone(),reservoir,moisture:moisture.cloned()});
}
#[derive(Clone,PartialEq)]
struct WetRenderKey{
    canvas:(u32,u32),crop:(u32,u32,u32,u32),brush_id:String,
    paint:[f32;3],amount:f32,alpha:f32,seed:u32,smudge:Option<SmudgeSettings>,wet_color_model:WetColorModel,media:Option<MediaSettings>,
}
#[cfg(test)]
fn reusable_prefix(old:&[Stamp],new:&[Stamp])->Option<usize>{
    new.starts_with(old).then_some(old.len())
}
impl WetRenderKey{
    fn same_inputs(&self,other:&Self)->bool{
        self.canvas==other.canvas&&self.brush_id==other.brush_id&&self.paint==other.paint&&
            self.amount==other.amount&&self.alpha==other.alpha&&self.seed==other.seed&&self.smudge==other.smudge&&
            self.wet_color_model==other.wet_color_model&&self.media==other.media
    }
    fn can_expand_to(&self,new:&Self)->bool{
        // Shrinking would remove some of the earlier pickup history.
        self.same_inputs(new)&&new.crop.0<=self.crop.0&&new.crop.1<=self.crop.1&&
            u64::from(new.crop.0)+u64::from(new.crop.2)>=u64::from(self.crop.0)+u64::from(self.crop.2)&&
            u64::from(new.crop.1)+u64::from(new.crop.3)>=u64::from(self.crop.1)+u64::from(self.crop.3)
    }
}
// Verify that the prefix reads/writes identical document pixels after
// changing the local origin. Equal shifted centers guarantee the same
// half-pixel delta; equal clipped bounds guarantee no newly exposed
// pickup or coverage pixels. Keep coordinates in an exactly representable
// integer/half-integer range for f32 grain and coverage expressions.
fn wet_axis_rebase_safe(center:f32,radius:f32,old:(u32,u32),new:(u32,u32))->bool{
    if !center.is_finite()||!radius.is_finite()||radius<0.0||
        u64::from(old.0)+u64::from(old.1)>1_048_576||
        u64::from(new.0)+u64::from(new.1)>1_048_576{return false;}
    let a=center-old.0 as f32;let b=center-new.0 as f32;
    if a.abs()>1_048_576.0||b.abs()>1_048_576.0{return false;}
    if f64::from(a)+f64::from(old.0)!=f64::from(b)+f64::from(new.0){return false;}
    let intervals=|c:f32,(origin,extent):(u32,u32)|{
        let clip=|p:f32|u64::from(origin)+u64::from(p.clamp(0.0,extent as f32) as u32);
        [clip((c-radius).floor()),clip((c+radius).ceil()),
            clip(c.floor()-1.0),clip(c.floor()+2.0)]
    };
    intervals(a,old)==intervals(b,new)
}
fn wet_prefix_rebase_safe(stamps:&[Stamp],old:(u32,u32,u32,u32),new:(u32,u32,u32,u32))->bool{
    if old==new{return true;}
    stamps.iter().all(|s|
        wet_axis_rebase_safe(s.center[0],s.along[0].abs()+s.across[0].abs(),(old.0,old.2),(new.0,new.2))&&
        wet_axis_rebase_safe(s.center[1],s.along[1].abs()+s.across[1].abs(),(old.1,old.3),(new.1,new.3)))
}
fn pixmap_overlap_fits(old:&Pixmap,new:&Pixmap,offset:(u32,u32))->bool{
    u64::from(offset.0)+u64::from(old.width())<=u64::from(new.width())&&
    u64::from(offset.1)+u64::from(old.height())<=u64::from(new.height())
}
fn pixmap_region_equal(old:&Pixmap,new:&Pixmap,offset:(u32,u32))->bool{
    if !pixmap_overlap_fits(old,new,offset){return false;}
    let row=old.width() as usize*4;let stride=new.width() as usize*4;
    let x=offset.0 as usize*4;
    old.data().chunks_exact(row).zip(new.data().chunks_exact(stride).skip(offset.1 as usize))
        .all(|(a,b)|a==&b[x..x+row])
}
fn copy_pixmap_region(old:&Pixmap,new:&mut Pixmap,offset:(u32,u32))->bool{
    if !pixmap_overlap_fits(old,new,offset){return false;}
    let row=old.width() as usize*4;let stride=new.width() as usize*4;
    let x=offset.0 as usize*4;
    for (a,b) in old.data().chunks_exact(row).zip(new.data_mut().chunks_exact_mut(stride).skip(offset.1 as usize)){
        b[x..x+row].copy_from_slice(a);
    }
    true
}
#[cfg(test)]
fn pixmap_prefix_equal(old:&Pixmap,new:&Pixmap)->bool{pixmap_region_equal(old,new,(0,0))}
#[cfg(test)]
fn copy_pixmap_prefix(old:&Pixmap,new:&mut Pixmap)->bool{copy_pixmap_region(old,new,(0,0))}
fn replay_wet_history(previous:&[Stroke],crop:(u32,u32,u32,u32))->Result<Pixmap,String>{
    let (x,y,w,h)=crop;
    let mut back=Pixmap::new(w,h).ok_or("Could not allocate wet backdrop")?;
    let ts=Transform::from_translate(-(x as f32),-(y as f32));
    for old in previous{crate::exporter::draw_skia_stroke(&mut back,old,ts);}
    Ok(back)
}
/// Preview uses the same evaluator as commit; cache hits reuse the actual
/// premultiplied surfaces and the reservoir, not an encoded image.
pub fn wet_mix_preview(cache:&mut WetPreviewCache,stroke:&Stroke,previous:&[Stroke],w:u32,h:u32)->Option<(Pixmap,(u32,u32))>{
    let result=wet_mix_preview_inner(cache,stroke,previous,w,h);
    if result.is_none(){cache.clear();}
    result
}
pub(crate) fn wet_mix_session_preview(cache:&mut WetPreviewCache,session:&WetSession,context:Option<WetContext>,
    stroke:&Stroke,previous:&[Stroke],w:u32,h:u32)->Option<(Pixmap,(u32,u32))>{
    let seed=context.and_then(|context|{
        let id=stroke_custom_id(stroke)?;
        let map=runtime().read().ok()?;
        let settings=map.get(id)?.meta.media?.wetness?.normalized();
        session.seed(context,previous,settings,runtime_generation())
    });
    cache.set_seed(seed);
    wet_mix_preview(cache,stroke,previous,w,h)
}
pub(crate) fn wet_mix_session_patch(session:&WetSession,context:WetContext,stroke:&Stroke,previous:&[Stroke],w:u32,h:u32)
    ->Result<(Option<Stroke>,Option<Arc<SessionMoisture>>),String>{
    let id=stroke_custom_id(stroke).ok_or("Missing wet brush")?;
    let (brush,generation)={
        let map=runtime().read().map_err(|_|"Wet brush unavailable")?;
        (map.get(id).cloned().ok_or("Wet brush unavailable")?,runtime_generation())
    };
    let Some(settings)=brush.meta.media.and_then(|m|m.wetness).map(WetnessSettings::normalized).filter(|s|s.persistent) else{
        return wet_mix_patch(stroke,previous,w,h).map(|p|(p,None));
    };
    let mut cache=WetPreviewCache::default();
    cache.set_seed(session.seed(context,previous,settings,generation));
    let (pix,origin)=render_wet_dabs(stroke,previous,w,h,WET_COMMIT,&brush,Some((&mut cache,generation)))?;
    if runtime_generation()!=generation{return Err("Wet brush changed during stroke".into());}
    let patch=wet_overlay_patch(&pix,origin)?;
    let state=if patch.is_some(){cache.capture_session()}else{None};
    Ok((patch,state))
}
fn wet_mix_preview_inner(cache:&mut WetPreviewCache,stroke:&Stroke,previous:&[Stroke],w:u32,h:u32)->Option<(Pixmap,(u32,u32))>{
    if !WET_PREVIEW.accepts_history(previous){return None;}
    // Replaying compressed patches and complex imported strokes can cost
    // substantially more than their point counts imply. Bound live history.
    let mut replay_pixels=0u64;
    let mut replay_encoded=0usize;
    let mut replay_work=0u64;
    for s in previous{
        if crate::raster_patch::is_patch(s){
            replay_pixels=replay_pixels.saturating_add(crate::raster_patch::preview_patch_pixels(s)?);
            replay_encoded=replay_encoded.saturating_add(s.brush_texture_id.as_ref()?.len());
            if replay_pixels>512*1024||replay_encoded>2*1024*1024{return None;}
        }else{
            if s.brush_texture_id.is_some()||!s.base_width.is_finite()||s.base_width.abs()>128.0||
                s.points.iter().any(|p|!p.x.is_finite()||!p.y.is_finite()){return None;}
            let length=s.points.windows(2).try_fold(0.0f64,|n,p|{
                let v=n+f64::from(p[1].x-p[0].x).hypot(f64::from(p[1].y-p[0].y));
                v.is_finite().then_some(v)
            })?;
            replay_work=replay_work.saturating_add(((length+1.0)*(f64::from(s.base_width.abs())+2.0)*8.0) as u64);
            if replay_work>1024*1024{return None;}
        }
    }
    let id=stroke_custom_id(stroke)?;
    // Snapshot brush and generation under the same read lock.
    let (brush,generation)={
        let map=runtime().read().ok()?;
        (map.get(id)?.clone(),runtime_generation())
    };
    let result=render_wet_dabs(stroke,previous,w,h,WET_PREVIEW,&brush,Some((cache,generation))).ok();
    // Keep the generation check at the runtime boundary; the evaluator is
    // also used by deterministic tests with independent brush fixtures.
    if runtime_generation()!=generation{cache.clear();return None;}
    result
}
fn wet_mix_render(stroke:&Stroke,previous:&[Stroke],w:u32,h:u32,budget:WetBudget)->Result<(Pixmap,(u32,u32)),String>{
    let id=stroke_custom_id(stroke).ok_or("Missing wet brush")?;
    // Clone before replaying: export also takes the runtime lock.
    let brush=runtime().read().ok().and_then(|m|m.get(id).cloned()).ok_or("Wet brush unavailable")?;
    render_wet_dabs(stroke,previous,w,h,budget,&brush,None)
}
fn render_wet_dabs(stroke:&Stroke,previous:&[Stroke],w:u32,h:u32,budget:WetBudget,brush:&RuntimeBrush,
    mut cache:Option<(&mut WetPreviewCache,u64)>)->Result<(Pixmap,(u32,u32)),String>{
    if !wet_enabled(&brush.meta)||brush.tips.is_empty(){return Err("No wet brush coverage".into());}
    if stroke.points.is_empty()||stroke.points.len()>budget.points||!stroke.base_width.is_finite()||
        !(0.25..=2000.0).contains(&stroke.base_width)||
        stroke.points.iter().any(|p|!p.x.is_finite()||!p.y.is_finite()||!p.pressure.is_finite()||p.x.abs()>1e6||p.y.abs()>1e6){
        return Err("Invalid wet stroke".into());
    }
    if !budget.accepts_history(previous){
        return Err("Wet mix layer exceeds replay budget".into());
    }
    // An unchanged input stroke and matching brush generation cannot
    // change its generated stamps. Avoid regenerating on idle UI frames.
    // Basic append-only input uses the streaming subset below.
    let identical=cache.as_ref().and_then(|(cache,generation)|{
        let entry=cache.entry.as_ref()?;
        (entry.generation==*generation&&entry.input==*stroke&&entry.key.brush_id==brush.meta.id)
            .then(||entry.stamps.clone())
    });
    let streamed=if identical.is_none(){
        cache.as_mut().and_then(|(cache,generation)|WetDabStream::generate(&mut cache.stream,stroke,brush,*generation))
    }else{None};
    let stamps=identical.or(streamed).unwrap_or_else(||{
        let mut stamps=Vec::new();
        // Keep the same stamp count/spacing as commit.
        emit_all_stamps(stroke,brush,Some(8000),|stamp|stamps.push(stamp));
        stamps
    });
    render_wet_stamps(stroke,previous,w,h,budget,brush,cache,stamps)
}
// Snapshot one padded dab before depositing. A symmetric four-neighbor
// flux redistributes newly deposited pigment coverage, conserving its sum
// before artistic edge concentration and alpha compositing. No scan-order
// dependence: all neighbor reads use the immutable pre-deposit scratch.
const MAX_MEDIA_DAB_CELLS:usize=256*1024;
#[derive(Default)]
struct MediaDabScratch{
    w:usize,h:usize,cells:Vec<[f32;2]>,
}
impl MediaDabScratch{
    fn reset(&mut self,w:u32,h:u32)->Result<(),String>{
        let n=(w as usize).checked_mul(h as usize).ok_or("Media scratch overflow")?;
        if n>MAX_MEDIA_DAB_CELLS{return Err("Media dab exceeds 2 MiB scratch budget".into());}
        if n>self.cells.len(){self.cells.try_reserve_exact(n-self.cells.len()).map_err(|_|"Could not allocate media scratch")?;}
        self.cells.resize(n,[0.;2]);self.cells.fill([0.;2]);
        self.w=w as usize;self.h=h as usize;Ok(())
    }
    fn relief_gradient(&self,x:usize,y:usize)->(f32,f32){
        let i=y*self.w+x;
        // Outside the local dab is zero height; use one-sided zero
        // neighbors at clipped document edges without reading out of bounds.
        let left=if x>0{self.cells[i-1][1]}else{0.};
        let right=if x+1<self.w{self.cells[i+1][1]}else{0.};
        let top=if y>0{self.cells[i-self.w][1]}else{0.};
        let bottom=if y+1<self.h{self.cells[i+self.w][1]}else{0.};
        ((right-left)*0.5,(bottom-top)*0.5)
    }
    fn transport(&self,x:usize,y:usize,mobility:f32,edge:f32)->f32{
        let i=y*self.w+x;let [center,wet]=self.cells[i];
        let neighbors=[
            if x>0{Some(i-1)}else{None},
            if x+1<self.w{Some(i+1)}else{None},
            if y>0{Some(i-self.w)}else{None},
            if y+1<self.h{Some(i+self.w)}else{None},
        ];
        let mut transported=center;let mut lowest=center;
        for n in neighbors.into_iter().flatten(){
            let [other,other_wet]=self.cells[n];
            // Symmetric pair coefficient <= 0.18; even four wet neighbors
            // leave a nonnegative central contribution. Canvas edges have no flux.
            let k=0.18*mobility*(0.25+0.75*(wet+other_wet)*0.5);
            transported+=k*(other-center);
            lowest=lowest.min(other);
        }
        // Artistic edge pooling: concentrate at falling coverage boundaries,
        // not uniformly over solid interiors. This is not conserved pigment mass.
        let rim=if center>0.{((center-lowest)/center).clamp(0.,1.)}else{0.};
        (transported*(1.+0.35*edge*rim)).clamp(0.,1.)
    }
}

// A single authoritative deposition path for ordinary and spread pixels.
// Paper modifies coverage and newly retained moisture only. The existing
// premultiplied source-over path remains unchanged when it is disabled.
fn deposit_media_pixel(back:&mut RgbaTiles,overlay:&mut RgbaTiles,moisture:Option<&mut WetnessField>,
    i:usize,rgb:[f32;3],alpha:f32,clock:u32,paper:Option<PaperSettings>,doc:(u32,u32))->Result<(),String>{
    let (alpha,water)=if let Some(p)=paper{
        let prior=back.pixel(i).ok_or("Paper pixel out of bounds")?[3] as f32/255.;
        let wet=moisture.as_ref().map_or(0.,|f|f.moisture(i,clock));
        p.deposit(alpha,prior,wet,doc.0,doc.1)
    }else{(alpha,alpha)};
    over_tile_pixel(back,i,rgb,alpha)?;
    over_tile_pixel(overlay,i,rgb,alpha)?;
    if let Some(field)=moisture{field.deposit(i,clock,water)?;}
    Ok(())
}

fn render_wet_stamps(stroke:&Stroke,previous:&[Stroke],w:u32,h:u32,budget:WetBudget,brush:&RuntimeBrush,
    mut cache:Option<(&mut WetPreviewCache,u64)>,stamps:Vec<Stamp>)->Result<(Pixmap,(u32,u32)),String>{
    let media=brush.meta.media.map(MediaSettings::normalized);
    let wetness=media.and_then(|m|m.wetness);
    let paper=media.and_then(|m|m.paper);
    let impasto=media.and_then(|m|m.impasto.map(|s|(s,m.viscosity)));
    let light=impasto.map(|(s,_)|{
        let (sin,cos)=s.light_angle.to_radians().sin_cos();
        [cos,sin]
    }).unwrap_or([1.,0.]);
    let transport=media.and_then(|m|{
        let (spread,edge)=if let Some(s)=m.watercolor{
            (s.diffusion*m.fluidity*(1.-0.8*m.viscosity)*(0.4+0.6*m.dilution),s.edge_darkening)
        }else if m.kind==MediaKind::Ink{
            (paper.map_or(0.,|p|p.ink_bleed)*m.fluidity*(1.-0.8*m.viscosity),0.)
        }else{(0.,0.)};
        // Paper absorption restricts lateral mobility; watercolor without
        // paper uses the exact previous coefficient and edge setting.
        let spread=paper.map_or(spread,|p|p.mobility(spread));
        // Keep the old watercolor scratch path for enabled watercolor
        // even when its effective mobility is zero.
        (m.watercolor.is_some()||spread>0.||edge>0.).then_some((spread,edge))
    });
    let session_seed=cache.as_ref().and_then(|(cache,generation)|cache.seed.as_ref()
        .filter(|s|wetness.is_some_and(|settings|s.compatible((w,h),settings,*generation))).cloned());
    let moisture_base=session_seed.as_ref().map_or(0,|s|s.next_ordinal);
    let smudge=if media.is_some(){None}else{brush.meta.smudge.map(SmudgeSettings::normalized)};
    let amount=if smudge.is_some()||media.is_some(){0.0}else{brush.meta.wet_mix.clamp(0.0,1.0)};
    if stamps.is_empty(){return Err("Empty wet stroke".into());}
    let (mut min_x,mut min_y,mut max_x,mut max_y)=(f32::INFINITY,f32::INFINITY,f32::NEG_INFINITY,f32::NEG_INFINITY);
    let mut work=0u64;
    for stamp in &stamps{
        let rx=stamp.along[0].abs()+stamp.across[0].abs();
        let ry=stamp.along[1].abs()+stamp.across[1].abs();
        if !rx.is_finite()||!ry.is_finite()||stamp.center.iter().any(|v|!v.is_finite()){return Err("Invalid wet stamp".into());}
        min_x=min_x.min(stamp.center[0]-rx);max_x=max_x.max(stamp.center[0]+rx);
        min_y=min_y.min(stamp.center[1]-ry);max_y=max_y.max(stamp.center[1]+ry);
        work=work.saturating_add(((rx*2.0+2.0).ceil() as u64).saturating_mul((ry*2.0+2.0).ceil() as u64));
        if transport.is_some(){
            let padded=((rx*2.+4.).ceil() as u64).saturating_mul((ry*2.+4.).ceil() as u64);
            // Two snapshot/deposit passes and up to four flux reads.
            work=work.saturating_add(padded.saturating_mul(12));
        }
        if paper.is_some(){
            let cells=((rx*2.+4.).ceil() as u64).saturating_mul((ry*2.+4.).ceil() as u64);
            work=work.saturating_add(cells.saturating_mul(8));
        }
        if impasto.is_some(){
            let cells=((rx*2.+4.).ceil() as u64).saturating_mul((ry*2.+4.).ceil() as u64);
            work=work.saturating_add(cells.saturating_mul(24));
        }
    }
    if smudge.is_some_and(|s|s.footprint){
        work=work.saturating_add((stamps.len() as u64).saturating_mul(FOOTPRINT_SAMPLES));
    }
    // Charge a fixed conservative allowance for at most two color-space
    // conversions per dab. Existing RGB budgets are unchanged.
    let wet_color_model=brush.meta.wet_color_model;
    if wet_color_model==WetColorModel::RybArtistic{
        work=work.saturating_add((stamps.len() as u64).saturating_mul(64));
    }
    if media.is_some(){work=work.saturating_add((stamps.len() as u64).saturating_mul(24));}
    // Charge extra per-pixel moisture updates and per-dab weighted pickup.
    if wetness.is_some(){work=work.saturating_mul(2).saturating_add((stamps.len() as u64).saturating_mul(36));}
    if work>budget.work{return Err("Wet stroke exceeds pixel work budget".into());}
    let x0=(min_x-2.0).floor().clamp(0.0,w as f32) as u32;
    let y0=(min_y-2.0).floor().clamp(0.0,h as f32) as u32;
    let x1=(max_x+2.0).ceil().clamp(0.0,w as f32) as u32;
    let y1=(max_y+2.0).ceil().clamp(0.0,h as f32) as u32;
    let (cw,ch)=(x1.saturating_sub(x0),y1.saturating_sub(y0));
    if !budget.accepts_crop(cw,ch,work){return Err("Wet mix crop exceeds bounds".into());}
    let paint=[stroke.color[0],stroke.color[1],stroke.color[2]].map(|v|v as f32/255.0);
    let alpha=stroke.color[3] as f32/255.0*stroke.opacity.clamp(0.0,1.0);
    let seed=hash_id(&stroke_cache_token(stroke));
    let key=WetRenderKey{canvas:(w,h),crop:(x0,y0,cw,ch),brush_id:brush.meta.id.clone(),paint,amount,alpha,seed,smudge,wet_color_model,media};
    let candidate=cache.as_mut().and_then(|(cache,generation)|{
        let entry=cache.entry.take()?;
        if entry.generation!=*generation||!entry.key.can_expand_to(&key)||entry.history!=previous{return None;}
        let common=common_stamp_prefix(&entry.stamps,&stamps);
        let start=if common==entry.stamps.len(){common}else{
            entry.checkpoints.iter().rev().find(|c|c.count<=common)?.count
        };
        // Footprint samples use additional fractional local coordinates.
        // Until their rebase parity is proven, replay on crop changes.
        if (smudge.is_some_and(|s|s.footprint)||wetness.is_some()||transport.is_some()||paper.is_some()||impasto.is_some())&&entry.key.crop!=key.crop{return None;}
        if !wet_prefix_rebase_safe(&stamps[..start],entry.key.crop,key.crop){return None;}
        Some((entry,start))
    });
    // Replay the enlarged background once, compare its overlap to the
    // original baseline, and copy only verified previous wet work. If the
    // renderer produced different overlap pixels, discard the checkpoint.
    let mut fresh_baseline=None;
    let cached=if let Some((mut entry,start))=candidate{
        // The final state is also a checkpoint. If a tail changed,
        // take the newest saved state at or before the common prefix.
        let (saved_back,saved_overlay,saved_reservoir,saved_moisture)=if start==entry.stamps.len(){
            (entry.back,entry.overlay,entry.reservoir,entry.moisture)
        }else{
            let i=entry.checkpoints.iter().position(|c|c.count==start)
                .ok_or("Missing wet rollback checkpoint")?;
            let checkpoint=entry.checkpoints.remove(i);
            (checkpoint.back,checkpoint.overlay,checkpoint.reservoir,checkpoint.moisture)
        };
        entry.checkpoints.retain(|c|c.count<start);
        if entry.key.crop==key.crop{
            Some((saved_back,saved_overlay,saved_reservoir,saved_moisture,start,entry.history,
                Some(entry.baseline),entry.checkpoints))
        }else{
            let baseline=replay_wet_history(previous,key.crop)?;
            let offset=(entry.key.crop.0-key.crop.0,entry.key.crop.1-key.crop.1);
            if pixmap_region_equal(&entry.baseline,&baseline,offset){
                let mut back=baseline.clone();
                let mut overlay=Pixmap::new(cw,ch).ok_or("Could not allocate wet overlay")?;
                // Dense transfer is retained only for crop rebasing. It
                // copies transparent pixels too, not just source-over color.
                if !copy_pixmap_region(&saved_back.to_pixmap()?,&mut back,offset)||
                    !copy_pixmap_region(&saved_overlay.to_pixmap()?,&mut overlay,offset){
                    return Err("Invalid wet checkpoint dimensions".into());
                }
                let back=RgbaTiles::from_pixmap(&back)?;
                let overlay=RgbaTiles::from_pixmap(&overlay)?;
                // Old snapshots have smaller surfaces; discard them rather
                // than multiplying the memory/replay cost on crop growth.
                Some((back,overlay,saved_reservoir,None,start,entry.history,Some(baseline),Vec::new()))
            }else{
                fresh_baseline=Some(baseline);None
            }
        }
    }else{None};
    let (mut back,mut overlay,mut reservoir,mut moisture,start,history,baseline,mut checkpoints)=if let Some(cached)=cached{cached}else{
        let dense=match fresh_baseline{Some(p)=>p,None=>replay_wet_history(previous,key.crop)?};
        let back=RgbaTiles::from_pixmap(&dense)?;
        let overlay=RgbaTiles::new(cw,ch)?;
        let baseline=cache.is_some().then_some(dense);
        let mut moisture=wetness.map(|settings|WetnessField::new(cw,ch,settings)).transpose()?;
        if let (Some(field),Some(seed))=(moisture.as_mut(),session_seed.as_ref()){
            seed.seed_crop(field,key.crop)?;
        }
        (back,overlay,WetReservoir{wet_color_model,..WetReservoir::with_smudge(paint,amount,smudge).with_media(media)},moisture,0,
            if cache.is_some(){previous.to_vec()}else{Vec::new()},baseline,Vec::new())
    };
    let mut targets=checkpoint_targets(stamps.len());
    // For primary-first dual rendering, new primary dabs invalidate the
    // preceding frame's secondary tail. Prefer a checkpoint before the
    // provisional primary endpoint when a verified stream is available.
    if let Some((cache,_))=cache.as_ref(){
        if let Some(stream)=cache.stream.as_ref().filter(|s|s.secondary.is_some()){
            let count=stream.stable.len();
            if count>0&&count<stamps.len()&&stamps.starts_with(&stream.stable){
                targets[0]=count;
            }
        }
    }
    let mut media_dab=MediaDabScratch::default();
    for (ordinal,stamp) in stamps.iter().copied().enumerate().skip(start){
        // Snapshots are taken BEFORE the dab; count is precisely the
        // number already rendered, including the reservoir state.
        if cache.is_some()&&targets.contains(&ordinal){
            remember_wet_checkpoint(&mut checkpoints,ordinal,&back,&overlay,reservoir,moisture.as_ref());
        }
        let depth=grain_stamp_depth(brush.fixed_grain.as_ref(),stamp.pressure,seed,ordinal as u32);
        let cx=stamp.center[0]-x0 as f32;let cy=stamp.center[1]-y0 as f32;
        let tip=if stamp.is_dual{brush.dual_tip.as_ref().ok_or("Missing secondary brush tip")?}
            else{brush.tips.get(stamp.tip_index).ok_or("Missing primary brush tip")?};
        let sample=if let Some(field)=moisture.as_ref(){field.pickup(&back,cx,cy,moisture_base.saturating_add(ordinal as u32))}
            else if smudge.is_some_and(|s|s.footprint){pickup_footprint(&back,cx,cy,&stamp,tip)}
            else{pickup_sample(&back,cx,cy)};
        let (rgb,deposit)=reservoir.deposit(sample,stamp.pressure);
        let [ax,ay]=stamp.along;let [bx,by]=stamp.across;
        let det=ax*by-ay*bx;if det.abs()<1e-6{continue;}
        let rx=ax.abs()+bx.abs();let ry=ay.abs()+by.abs();
        let left=(cx-rx).floor().clamp(0.0,cw as f32) as u32;
        let right=(cx+rx).ceil().clamp(0.0,cw as f32) as u32;
        let top=(cy-ry).floor().clamp(0.0,ch as f32) as u32;
        let bottom=(cy+ry).ceil().clamp(0.0,ch as f32) as u32;
        if left>=right||top>=bottom{continue;}
        let (dl,dt,dr,db)=(left.saturating_sub(1),top.saturating_sub(1),(right+1).min(cw),(bottom+1).min(ch));
        let clock=moisture_base.saturating_add(ordinal as u32);
        if transport.is_some()||impasto.is_some(){
            media_dab.reset(dr-dl,db-dt)?;
        }
        if transport.is_some(){
            if let Some(field)=moisture.as_ref(){
                for y in dt..db{for x in dl..dr{
                    let local=(y-dt) as usize*media_dab.w+(x-dl) as usize;
                    media_dab.cells[local][1]=field.moisture(y as usize*cw as usize+x as usize,clock);
                }}
            }
        }
        for y in top..bottom{for x in left..right{
            let dx=x as f32+0.5-cx;let dy=y as f32+0.5-cy;
            let u=(dx*by-dy*bx)/det;let v=(ax*dy-ay*dx)/det;
            if u.abs()>1.0||v.abs()>1.0{continue;}
            let cov=sample_mask(tip,(u+1.0)*0.5*tip.width as f32-0.5,(v+1.0)*0.5*tip.height as f32-0.5);
            let coverage=stamp_grain_coverage(brush.fixed_grain.as_ref(),tip,stamp.is_dual,
                [x0 as f32+x as f32+0.5,y0 as f32+y as f32+0.5],[u,v],depth,cov);
            let a=(alpha*stamp.flow*coverage*deposit).clamp(0.0,1.0);
            if a<=0.0{continue;}
            if let Some((settings,viscosity))=impasto{
                let local=(y-dt) as usize*media_dab.w+(x-dl) as usize;
                let i=y as usize*cw as usize+x as usize;
                let prior=back.pixel(i).ok_or("Impasto pixel out of bounds")?[3] as f32/255.;
                let pressure=if stamp.pressure.is_finite(){stamp.pressure.clamp(0.,1.)}else{0.};
                media_dab.cells[local]=[a,settings.height(a,pressure,viscosity,prior,v)];
            }else if transport.is_some(){
                let local=(y-dt) as usize*media_dab.w+(x-dl) as usize;
                media_dab.cells[local][0]=a;
            }else{
                let i=y as usize*cw as usize+x as usize;
                deposit_media_pixel(&mut back,&mut overlay,moisture.as_mut(),i,rgb,a,clock,paper,(x0+x,y0+y))?;
            }
        }}
        if let Some((settings,_))=impasto{
            // Read only the completed dab height snapshot; the order of
            // color deposition cannot affect the relief of this dab.
            for y in top..bottom{for x in left..right{
                let (lx,ly)=((x-dl) as usize,(y-dt) as usize);
                let a=media_dab.cells[ly*media_dab.w+lx][0];
                if a<=0.{continue;}
                let (dx,dy)=media_dab.relief_gradient(lx,ly);
                let shaded=settings.shade(rgb,dx,dy,light);
                let i=y as usize*cw as usize+x as usize;
                deposit_media_pixel(&mut back,&mut overlay,moisture.as_mut(),i,shaded,a,clock,None,(x0+x,y0+y))?;
            }}
        }else if let Some((mobility,edge))=transport{
            for y in dt..db{for x in dl..dr{
                let a=media_dab.transport((x-dl) as usize,(y-dt) as usize,mobility,edge);
                if a<=0.{continue;}
                let i=y as usize*cw as usize+x as usize;
                deposit_media_pixel(&mut back,&mut overlay,moisture.as_mut(),i,rgb,a,clock,paper,(x0+x,y0+y))?;
            }}
        }
    }
    let output=overlay.to_pixmap()?;
    if let Some((cache,generation))=cache{
        let baseline=baseline.ok_or("Missing wet checkpoint baseline")?;
        cache.entry=Some(WetPreviewEntry{generation,history,key,stamps,input:stroke.clone(),baseline,back,
            overlay,reservoir,moisture,checkpoints});
        #[cfg(test)]
        {cache.reused_dabs=start;}
    }
    Ok((output,(x0,y0)))
}
#[cfg(test)]
mod wet_mix_tests{
    use super::*;
    fn wet_fixture()->(Stroke,RuntimeBrush,Vec<Stroke>){
        let mut meta=super::dual_tests::dual_test_meta(0.2);
        meta.wet_mix=0.65;meta.dual=None;
        let brush=RuntimeBrush{fixed_grain:None,dual_tip:None,meta,
            tips:vec![Arc::new(round_tip(16,0.8))],icon:None,hokusai:None};
        let stroke=super::dual_tests::dual_test_stroke();
        let mut background=Pixmap::new(64,64).unwrap();
        background.fill(tiny_skia::Color::from_rgba8(220,90,40,190));
        let history=vec![crate::raster_patch::from_pixmap(&background,(0,0)).unwrap()];
        (stroke,brush,history)
    }
    fn wet_test_stamp(x:f32,y:f32)->Stamp{
        Stamp{center:[x,y],along:[4.,0.],across:[0.,4.],flow:0.65,pressure:1.,
            tip_index:0,is_dual:false}
    }
    fn assert_wet_pixel_parity(cache:&mut WetPreviewCache,stroke:&Stroke,brush:&RuntimeBrush,
        history:&[Stroke],stamps:&[Stamp],generation:u64,expected_reuse:usize){
        let (incremental,io)=render_wet_stamps(stroke,history,64,64,WET_PREVIEW,brush,
            Some((cache,generation)),stamps.to_vec()).unwrap();
        let (full,fo)=render_wet_stamps(stroke,history,64,64,WET_COMMIT,brush,None,stamps.to_vec()).unwrap();
        assert_eq!(cache.reused_dabs,expected_reuse);
        assert_eq!(io,fo);assert_eq!(incremental.width(),full.width());
        assert_eq!(incremental.height(),full.height());
        assert_eq!(incremental.data(),full.data());
        assert!(incremental.data().chunks_exact(4).any(|p|p[3]>0));
    }
    #[test]
    fn moisture_history_snapshot_validates_context_history_and_generation(){
        let (stroke,_,_)=wet_fixture();
        let context=(2,7,512,512);
        let settings=WetnessSettings{persistent:true,moisture:1.,drying:0.,..Default::default()};
        let mut field=WetnessField::new(8,8,settings).unwrap();
        field.deposit(0,0,1.).unwrap();
        let state=Arc::new(SessionMoisture::merge(None,&field,(512,512),(128,128,8,8),1,9).unwrap());
        let mut session=WetSession{entry:Some((context,vec![stroke.clone()],state.clone()))};
        assert!(session.snapshot_at_generation(context,&[],9).is_none());
        assert!(session.snapshot_at_generation((2,8,512,512),&[stroke.clone()],9).is_none());
        assert!(session.snapshot_at_generation(context,&[stroke.clone()],10).is_none());
        let snap=session.snapshot_at_generation(context,&[stroke],9).unwrap();
        assert!(Arc::ptr_eq(&state,&snap.state));
        assert_eq!(snap.logical_payload_bytes(),128*128*4);
        session.clear();
        assert_eq!(snap.state.cells.get_linear(128*512+128),Some(255));
    }
    #[test]
    fn persistent_moisture_keeps_distant_live_cells_and_dries_by_dab_order(){
        let settings=WetnessSettings{moisture:1.,drying:0.25,rewet:0.,persistent:true};
        let mut local=WetnessField::new(8,8,settings).unwrap();
        local.deposit(2*8+2,0,1.).unwrap();
        let first=SessionMoisture::merge(None,&local,(512,512),(126,126,8,8),1,0).unwrap();
        let mut second=WetnessField::new(8,8,settings).unwrap();
        first.seed_crop(&mut second,(128,128,8,8)).unwrap();
        assert!((second.moisture(0,1)-0.99).abs()<0.01);
        let mut distant=WetnessField::new(8,8,settings).unwrap();
        distant.deposit(0,1,1.).unwrap();
        let merged=SessionMoisture::merge(Some(&first),&distant,(512,512),(400,400,8,8),2,0).unwrap();
        assert!(merged.cells.get_linear(128*512+128).unwrap()>0);
        assert!(merged.cells.get_linear(400*512+400).unwrap()>0);
        let dried=SessionMoisture::merge(Some(&merged),&distant,(512,512),(400,400,8,8),200,0).unwrap();
        assert_eq!(dried.cells.logical_payload_bytes(),0);
        assert!(!first.compatible((512,512),WetnessSettings{persistent:false,..settings},0));
        assert!(!first.compatible((512,512),settings,1));
    }
    #[test]
    fn persistent_wet_seed_changes_pickup_and_preview_matches_commit(){
        let (mut stroke,mut brush,_)=wet_fixture();
        let mut media=MediaSettings::preset(MediaKind::Watercolor);
        media.wetness=Some(WetnessSettings{moisture:1.,drying:0.,rewet:0.,persistent:true});
        media.dilution=0.;media.accumulation=1.;media.fluidity=1.;
        brush.meta.media=Some(media);
        stroke.color=[255,0,0,255];
        let a=wet_test_stamp(12.,12.);
        let mut first=WetPreviewCache::default();
        let (pix,origin)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,Some((&mut first,0)),vec![a]).unwrap();
        let patch=wet_overlay_patch(&pix,origin).unwrap().unwrap();
        let seed=first.capture_session().unwrap();
        let history=vec![patch];
        stroke.color=[0,0,255,255];
        let mut preview=WetPreviewCache::default();
        preview.set_seed(Some(seed.clone()));
        let mut commit=WetPreviewCache::default();
        commit.set_seed(Some(seed));
        let (p,po)=render_wet_stamps(&stroke,&history,64,64,WET_PREVIEW,&brush,Some((&mut preview,0)),vec![a]).unwrap();
        let (q,qo)=render_wet_stamps(&stroke,&history,64,64,WET_COMMIT,&brush,Some((&mut commit,0)),vec![a]).unwrap();
        assert_eq!(po,qo);assert_eq!(p.data(),q.data());
        let (dry,_)=render_wet_stamps(&stroke,&history,64,64,WET_COMMIT,&brush,None,vec![a]).unwrap();
        assert_ne!(p.data(),dry.data());
        preview.set_seed(None);assert!(preview.entry.is_none());
    }
    #[test]
    fn incremental_wet_pixels_match_full_replay_for_growing_crop(){
        let (stroke,brush,history)=wet_fixture();
        let mut cache=WetPreviewCache::default();
        let a=wet_test_stamp(12.,12.);let b=wet_test_stamp(16.,14.);
        let c=wet_test_stamp(24.,18.);let d=wet_test_stamp(28.,30.);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b],1,0);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b,c],1,2);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b,c,d],1,3);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b,c,d],1,4);
    }
    #[test]
    fn wet_pixels_match_after_endpoint_history_and_origin_changes(){
        let (stroke,brush,history)=wet_fixture();
        let mut cache=WetPreviewCache::default();
        let a=wet_test_stamp(12.,12.);let b=wet_test_stamp(16.,14.);
        let c=wet_test_stamp(24.,18.);let left=wet_test_stamp(6.,18.);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b],1,0);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,c],1,1);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,c,left],1,2);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&[],&[a,c,left],1,0);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&[],&[a,c,left],2,0);
    }
    #[test]
    fn wet_checkpoint_budget_evicts_oldest_and_rejects_oversize(){
        let mut dense=Pixmap::new(512,256).unwrap();
        dense.fill(tiny_skia::Color::from_rgba8(100,80,40,255));
        let back=RgbaTiles::from_pixmap(&dense).unwrap();
        let overlay=RgbaTiles::from_pixmap(&dense).unwrap();
        let mut moisture=WetnessField::new(512,256,WetnessSettings::default()).unwrap();
        // Allocate all eight moisture tiles while touching only one cell each.
        for y in [0,128]{for x in [0,128,256,384]{
            moisture.deposit(y*512+x,1,1.).unwrap();
        }}
        let reservoir=WetReservoir::with_smudge([1.,0.,0.],0.5,None);
        let mut snapshots=Vec::new();
        remember_wet_checkpoint(&mut snapshots,1,&back,&overlay,reservoir,Some(&moisture));
        assert_eq!(snapshots.len(),1);
        remember_wet_checkpoint(&mut snapshots,2,&back,&overlay,reservoir,Some(&moisture));
        assert_eq!(snapshots.iter().map(|c|c.count).collect::<Vec<_>>(),vec![2]);
        let big=RgbaTiles::from_pixmap(&{
            let mut p=Pixmap::new(1024,768).unwrap();
            p.fill(tiny_skia::Color::from_rgba8(1,2,3,255));p
        }).unwrap();
        remember_wet_checkpoint(&mut snapshots,3,&big,&overlay,reservoir,None);
        assert_eq!(snapshots.iter().map(|c|c.count).collect::<Vec<_>>(),vec![2]);
    }
    #[test]
    fn wet_rollback_reuses_nearest_valid_checkpoint_and_matches_pixels(){
        let (stroke,brush,history)=wet_fixture();
        let mut cache=WetPreviewCache::default();
        // Fixed bounding dabs keep the crop identical even as the tail changes.
        let mut stamps=vec![wet_test_stamp(6.,6.),wet_test_stamp(40.,40.)];
        stamps.extend((0..38).map(|i|wet_test_stamp(12.+(i%7) as f32,18.+(i%5) as f32)));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        assert_eq!(cache.entry.as_ref().unwrap().checkpoints.iter().map(|c|c.count).collect::<Vec<_>>(),vec![8,39]);
        stamps[39].flow=0.3;
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,39);
        stamps[20].pressure=0.4;
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,8);
        stamps[2].flow=0.2;
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        assert!(cache.entry.as_ref().unwrap().checkpoints.len()<=MAX_WET_CHECKPOINTS);
    }
    #[test]
    fn wet_rollback_expands_crop_and_rejects_shorter_origin_shift(){
        let (stroke,brush,history)=wet_fixture();
        let mut cache=WetPreviewCache::default();
        let a=wet_test_stamp(12.,12.);let b=wet_test_stamp(16.,14.);
        let c=wet_test_stamp(24.,18.);let d=wet_test_stamp(30.,22.);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b,c],1,0);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b,d],1,2);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b],1,0);
        cache.clear();
        assert!(cache.entry.is_none());
    }
    #[test]
    fn wet_rebase_checks_pickup_bounds_and_exact_local_coordinates(){
        assert!(wet_axis_rebase_safe(12.25,4.0,(6,16),(0,30)));
        // A previously clipped sample would see newly exposed pixels.
        assert!(!wet_axis_rebase_safe(6.0,0.1,(6,16),(0,30)));
        // Shifting to a distant origin may round a fractional center.
        assert!(!wet_axis_rebase_safe(0.00001,4.0,(0,16),(1000,16)));
        let mut a=Pixmap::new(2,2).unwrap();
        a.fill(tiny_skia::Color::from_rgba8(80,90,100,200));
        let mut b=Pixmap::new(4,4).unwrap();
        assert!(!pixmap_region_equal(&a,&b,(1,1)));
        assert!(copy_pixmap_region(&a,&mut b,(1,1)));
        assert!(pixmap_region_equal(&a,&b,(1,1)));
        assert!(!copy_pixmap_region(&a,&mut b,(3,3)));
    }
    #[test]
    fn wet_pixels_match_for_upward_and_leftward_growth(){
        let (stroke,brush,history)=wet_fixture();
        let mut cache=WetPreviewCache::default();
        let a=wet_test_stamp(24.25,24.5);let b=wet_test_stamp(30.5,28.25);
        let left=wet_test_stamp(10.5,26.25);let up=wet_test_stamp(18.25,8.5);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b],1,0);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b,left],1,2);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&[a,b,left,up],1,3);
    }
    #[test]
    fn streamed_basic_stamps_preserve_scatter_pressure_tip_and_direction(){
        let (mut stroke,mut brush,_)=wet_fixture();
        brush.meta.scatter=0.5;brush.meta.follow_stroke=true;brush.meta.random_tip=true;
        brush.meta.size_pressure=0.8;brush.meta.opacity_pressure=0.6;
        brush.tips.push(Arc::new(round_tip(8,0.5)));
        stroke.base_width=8.0;stroke.points.clear();
        let mut stream=None;
        for (x,y,p) in [(12.,12.,0.2),(12.,12.,0.8),(25.,15.,0.7),(32.,30.,1.0),(10.,20.,0.5)]{
            stroke.points.push(crate::project::StrokePoint{pen:None,x,y,pressure:p});
            let actual=WetDabStream::generate(&mut stream,&stroke,&brush,1).unwrap();
            let mut expected=Vec::new();
            emit_all_stamps(&stroke,&brush,Some(8000),|s|expected.push(s));
            assert!(actual==expected);
        }
        stroke.points[0].pressure=0.9;
        let actual=WetDabStream::generate(&mut stream,&stroke,&brush,1).unwrap();
        let mut expected=Vec::new();
        emit_all_stamps(&stroke,&brush,Some(8000),|s|expected.push(s));
        assert!(actual==expected);
        brush.meta.dual=super::dual_tests::dual_test_meta(0.4).dual;
        assert!(WetDabStream::generate(&mut stream,&stroke,&brush,2).is_none());
        assert!(stream.is_none());
    }
    #[test]
    fn streamed_dynamic_stamps_and_pixels_match_canonical_with_pose(){
        let (mut stroke,mut brush,history)=wet_fixture();
        let d=&mut brush.meta.primary_dynamics;
        d.size_jitter=0.15;d.angle_jitter=12.;d.direction_smoothing=8.;
        d.tilt_size=0.4;d.tilt_roundness=0.25;d.tilt_direction=true;d.barrel_rotation=true;
        d.velocity_size=0.2;d.velocity_flow=0.3;d.scatter_count=3;d.count_pressure=true;
        d.count_jitter=0.2;d.fade_distance=100.;d.fade_flow=0.3;d.flip_x=true;
        brush.meta.scatter=0.2;brush.meta.follow_stroke=true;
        brush.tips.push(Arc::new(round_tip(8,0.5)));
        stroke.base_width=6.;stroke.points.clear();
        let mut stream=None;let mut cache=WetPreviewCache::default();
        for (x,y,p,rotation) in [(12.,12.,0.2,350.),(12.,12.,0.7,355.),(25.,15.,0.9,10.),
            (32.,30.,1.,90.),(10.,20.,0.5,180.)]{
            stroke.points.push(crate::project::StrokePoint{pen:Some(crate::project::PenPose{
                tilt_x:Some(x),tilt_y:Some(y),rotation:Some(rotation),speed_px_s:Some(x*20.)}),x,y,pressure:p});
            let actual=WetDabStream::generate(&mut stream,&stroke,&brush,1).unwrap();
            let mut expected=Vec::new();emit_all_stamps(&stroke,&brush,Some(8000),|s|expected.push(s));
            assert!(actual==expected);
            let (a,ao)=render_wet_dabs(&stroke,&history,64,64,WET_PREVIEW,&brush,Some((&mut cache,1))).unwrap();
            let (b,bo)=render_wet_dabs(&stroke,&history,64,64,WET_COMMIT,&brush,None).unwrap();
            assert_eq!(ao,bo);assert_eq!(a.data(),b.data());
        }
        stroke.brush_texture_id=Some("custom:dual-test".into());
        assert!(WetDabStream::generate(&mut stream,&stroke,&brush,1).is_none());
    }
    #[test]
    fn streamed_dual_brush_preserves_primary_first_order_and_pixels(){
        let (mut stroke,mut brush,history)=wet_fixture();
        let mut dual=super::dual_tests::dual_test_meta(0.8).dual.unwrap();
        dual.scatter_count=3;dual.count_pressure=true;dual.count_jitter=0.2;
        dual.size_jitter=0.2;dual.scatter_pressure=true;dual.scatter_both_axes=true;
        dual.flip_x=true;dual.flip_y=true;
        brush.meta.dual=Some(dual);brush.dual_tip=Some(Arc::new(round_tip(12,0.8)));
        brush.meta.primary_dynamics.size_jitter=0.1;
        stroke.base_width=6.;stroke.points.clear();
        let mut stream=None;let mut cache=WetPreviewCache::default();
        for (x,y,p) in [(12.,12.,0.2),(12.,12.,0.8),(25.,15.,0.7),(32.,30.,1.0),(10.,20.,0.5)]{
            stroke.points.push(crate::project::StrokePoint{pen:None,x,y,pressure:p});
            let actual=WetDabStream::generate(&mut stream,&stroke,&brush,1).unwrap();
            let mut expected=Vec::new();emit_all_stamps(&stroke,&brush,Some(8000),|s|expected.push(s));
            assert!(actual==expected);
            let split=actual.iter().position(|s|s.is_dual).unwrap();
            assert!(split>0&&actual[split..].iter().all(|s|s.is_dual));
            let (a,ao)=render_wet_dabs(&stroke,&history,64,64,WET_PREVIEW,&brush,Some((&mut cache,1))).unwrap();
            let (b,bo)=render_wet_dabs(&stroke,&history,64,64,WET_COMMIT,&brush,None).unwrap();
            assert_eq!(ao,bo);assert_eq!(a.data(),b.data());
            assert!(cache.stream.as_ref().unwrap().secondary.is_some());
        }
    }
    #[test]
    fn secondary_stream_rejects_legacy_seed_and_independent_budget_stretch(){
        let (mut stroke,mut brush,_)=wet_fixture();
        let mut dual=super::dual_tests::dual_test_meta(0.8).dual.unwrap();
        dual.scatter_count=16;
        brush.meta.dual=Some(dual);brush.dual_tip=Some(Arc::new(round_tip(12,0.8)));
        stroke.points.truncate(1);
        let mut stream=None;
        assert!(WetDabStream::generate(&mut stream,&stroke,&brush,1).is_some());
        stroke.points.push(crate::project::StrokePoint{pen:None,x:210.,y:20.,pressure:1.});
        // Primary budget permits 200px, secondary center budget permits ~100px.
        assert!(WetDabStream::generate(&mut stream,&stroke,&brush,1).is_none());
        assert!(stream.is_none());
        stroke.points.truncate(1);stroke.brush_texture_id=Some("custom:dual-test".into());
        assert!(WetDabStream::generate(&mut stream,&stroke,&brush,1).is_none());
    }
    #[test]
    fn generated_wet_strokes_match_uncached_pixels_across_edits(){
        let (mut stroke,mut brush,history)=wet_fixture();
        stroke.base_width=8.0;
        for dual in [false,true]{
            if dual{
                brush.meta.dual=super::dual_tests::dual_test_meta(0.4).dual;
                brush.dual_tip=Some(Arc::new(round_tip(12,0.8)));
                brush.meta.primary_dynamics.size_jitter=0.15;
            }
            let mut cache=WetPreviewCache::default();
            stroke.points.clear();
            for (x,y,p) in [(25.,25.,0.7),(35.,31.,0.9),(18.,18.,0.5),(9.,12.,1.0),(45.,43.,0.8)]{
                stroke.points.push(crate::project::StrokePoint{pen:None,x,y,pressure:p});
                let (a,ao)=render_wet_dabs(&stroke,&history,64,64,WET_PREVIEW,&brush,Some((&mut cache,1))).unwrap();
                let (b,bo)=render_wet_dabs(&stroke,&history,64,64,WET_COMMIT,&brush,None).unwrap();
                assert_eq!(ao,bo);assert_eq!(a.data(),b.data());
                let (again,_)=render_wet_dabs(&stroke,&history,64,64,WET_PREVIEW,&brush,Some((&mut cache,1))).unwrap();
                assert_eq!(again.data(),b.data());
                assert_eq!(cache.reused_dabs,cache.entry.as_ref().unwrap().stamps.len());
            }
        }
    }
    #[test]
    fn wet_crop_overlap_rejects_different_baseline_and_copies_rows(){
        let mut old=Pixmap::new(2,2).unwrap();
        old.fill(tiny_skia::Color::from_rgba8(100,0,0,255));
        let mut new=Pixmap::new(3,3).unwrap();
        assert!(!pixmap_prefix_equal(&old,&new));
        assert!(copy_pixmap_prefix(&old,&mut new));
        assert!(pixmap_prefix_equal(&old,&new));
        assert_eq!(&new.data()[8..12],&[0,0,0,0]);
        assert_eq!(&new.data()[24..],&[0;12]);
        assert!(!copy_pixmap_prefix(&new,&mut old));
    }
    #[test]
    fn wet_cache_reuses_only_an_exact_dab_prefix(){
        let a=Stamp{center:[2.,3.],along:[1.,0.],across:[0.,1.],
            flow:0.5,pressure:1.,tip_index:0,is_dual:false};
        let b=Stamp{center:[4.,3.],..a};
        assert_eq!(reusable_prefix(&[a],&[a,b]),Some(1));
        assert_eq!(reusable_prefix(&[a,b],&[a,b]),Some(2));
        assert_eq!(reusable_prefix(&[a,b],&[a]),None);
        assert_eq!(reusable_prefix(&[a],&[Stamp{flow:0.7,..a},b]),None);
        assert_eq!(reusable_prefix(&[a],&[Stamp{is_dual:true,..a}]),None);
    }
    #[test]
    fn reservoir_checkpoint_continues_exactly(){
        let samples=[Some([0.,0.,1.]),None,Some([0.,1.,0.]),Some([1.,0.,0.])];
        let mut full=WetReservoir::new([1.,0.,0.],0.6);
        let all:Vec<_>=samples.into_iter().map(|s|full.dab(s)).collect();
        let mut prefix=WetReservoir::new([1.,0.,0.],0.6);
        prefix.dab(samples[0]);prefix.dab(samples[1]);
        let mut restored=prefix;
        assert_eq!(restored.dab(samples[2]),all[2]);
        assert_eq!(restored.dab(samples[3]),all[3]);
    }
    #[test]
    fn footprint_pickup_reaches_off_center_and_respects_mask_and_alpha(){
        let mut p=Pixmap::new(32,32).unwrap();
        // A blue stripe outside the center 3x3, inside the wide tip.
        for y in 8usize..24{for x in 20usize..24{
            let i=(y*32+x)*4;p.data_mut()[i..i+4].copy_from_slice(&[0,0,128,128]);
        }}
        let stamp=Stamp{center:[16.,16.],along:[10.,0.],across:[0.,4.],flow:1.,pressure:1.,tip_index:0,is_dual:false};
        let tip=TipMask{width:8,height:8,data:vec![255;64]};
        assert!(pickup_sample(&p,16.,16.).is_none());
        let (rgb,a)=pickup_footprint(&p,16.,16.,&stamp,&tip).unwrap();
        assert_eq!(rgb,[0.,0.,1.]);assert!(a>0.0&&a<0.5);
        let vertical=Stamp{along:[0.,10.],across:[-2.,0.],..stamp};
        assert!(pickup_footprint(&p,16.,16.,&vertical,&tip).is_none());
        let empty=TipMask{width:8,height:8,data:vec![0;64]};
        assert!(pickup_footprint(&p,16.,16.,&stamp,&empty).is_none());
    }
    #[test]
    fn pressure_pickup_and_old_smudge_fields_are_backward_compatible(){
        let old:SmudgeSettings=serde_json::from_str(r#"{"pickup":1.0,"retention":1.0,"mix":1.0}"#).unwrap();
        assert!(!old.footprint&&!old.pressure_pickup);
        let mut low=WetReservoir::with_smudge([1.,0.,0.],0.,Some(SmudgeSettings{pressure_pickup:true,..old}));
        let mut legacy=WetReservoir::with_smudge([1.,0.,0.],0.,Some(old));
        assert_eq!(low.deposit(Some(([0.,0.,1.],1.)),0.25).1,0.25);
        assert_eq!(legacy.deposit(Some(([0.,0.,1.],1.)),0.25).1,1.0);
    }
    #[test]
    fn empty_wet_overlay_is_noop_and_nonempty_is_a_patch(){
        let mut p=Pixmap::new(8,8).unwrap();
        assert!(wet_overlay_patch(&p,(0,0)).unwrap().is_none());
        p.data_mut()[..4].copy_from_slice(&[20,40,80,128]);
        assert!(crate::raster_patch::is_patch(&wet_overlay_patch(&p,(0,0)).unwrap().unwrap()));
    }
    #[test]
    fn smudge_reservoir_starts_empty_and_carries_sample_without_foreground(){
        let settings=SmudgeSettings{pickup:1.,retention:0.5,mix:1.,..Default::default()};
        let mut r=WetReservoir::with_smudge([1.,0.,0.],0.,Some(settings));
        assert_eq!(r.deposit(None,1.0).1,0.);
        let (rgb,a)=r.deposit(Some(([0.,0.,1.],1.)),1.0);
        assert_eq!(rgb,[0.,0.,1.]);assert_eq!(a,1.);
        let (rgb,a)=r.deposit(None,1.0);
        assert_eq!(rgb,[0.,0.,1.]);assert_eq!(a,0.5);
        let (_,a)=r.deposit(None,1.0);assert_eq!(a,0.25);
    }
    #[test]
    fn smudge_metadata_migrates_and_normalizes(){
        let mut meta=super::dual_tests::dual_test_meta(1.);
        let legacy=serde_json::to_string(&meta).unwrap();
        assert!(!legacy.contains("smudge"));
        assert_eq!(serde_json::from_str::<CustomBrushMeta>(&legacy).unwrap().smudge,None);
        let s=SmudgeSettings{pickup:2.,retention:f32::NAN,mix:-1.,..Default::default()}.normalized();
        assert_eq!(s,SmudgeSettings{pickup:1.,retention:0.,mix:0.,..Default::default()});
        meta.smudge=Some(SmudgeSettings::default());
        assert_eq!(serde_json::from_str::<CustomBrushMeta>(&serde_json::to_string(&meta).unwrap()).unwrap(),meta);
    }
    #[test]
    fn smudge_pixels_match_full_replay_and_blank_layer_stays_blank(){
        let (mut stroke,mut brush,history)=wet_fixture();
        brush.meta.wet_mix=0.;brush.meta.smudge=Some(SmudgeSettings{pickup:1.,retention:0.8,mix:1.,footprint:true,pressure_pickup:true,displacement:false});
        stroke.base_width=6.;
        let (blank,_)=render_wet_dabs(&stroke,&[],96,64,WET_COMMIT,&brush,None).unwrap();
        assert!(blank.data().iter().all(|v|*v==0));
        let mut cache=WetPreviewCache::default();
        stroke.points.truncate(1);
        for (x,y) in [(20.,20.),(32.,20.),(42.,22.)]{
            stroke.points.push(crate::project::StrokePoint{pen:None,x,y,pressure:1.});
            let (a,ao)=render_wet_dabs(&stroke,&history,96,64,WET_PREVIEW,&brush,Some((&mut cache,1))).unwrap();
            let (b,bo)=render_wet_dabs(&stroke,&history,96,64,WET_COMMIT,&brush,None).unwrap();
            assert_eq!(ao,bo);assert_eq!(a.data(),b.data());assert!(a.data().chunks_exact(4).any(|p|p[3]>0));
        }
    }
    #[test]
    fn artistic_pigment_mixes_primaries_and_preserves_endpoints(){
        let (r,y,b)=([1.,0.,0.],[1.,1.,0.],[0.,0.,1.]);
        let green=mix_ryb_artistic(y,b,0.5);
        assert!(green[1]>green[0]+0.2&&green[1]>green[2]+0.2);
        let orange=mix_ryb_artistic(r,y,0.5);
        assert!(orange[0]>orange[1]&&orange[1]>orange[2]);
        let purple=mix_ryb_artistic(b,r,0.5);
        assert!(purple[0]>purple[1]&&purple[2]>purple[1]);
        assert_eq!(mix_ryb_artistic(y,b,0.),y);
        assert_eq!(mix_ryb_artistic(y,b,1.),b);
        assert_eq!(mix_ryb_artistic(y,y,0.5),y);
        assert_eq!(mix_ryb_artistic([0.;3],[1.;3],0.5),[0.5;3]);
        for (a,b) in mix_ryb_artistic(y,b,0.5).into_iter().zip(mix_ryb_artistic(b,y,0.5)){
            assert!((a-b).abs()<1e-6);
        }
        for a in [r,y,b,[0.2,0.6,0.8],[0.;3],[1.;3]]{
            for b in [r,y,b,[0.6,0.1,0.3],[0.;3],[1.;3]]{
                for t in [0.,0.01,0.25,0.5,0.75,0.99,1.]{
                    assert!(mix_ryb_artistic(a,b,t).iter().all(|v|v.is_finite()&&(0.0..=1.0).contains(v)));
                }
            }
        }
    }
    #[test]
    fn pigment_model_defaults_and_round_trips_in_brush_metadata(){
        let mut meta=super::dual_tests::dual_test_meta(1.);
        let old=serde_json::to_string(&meta).unwrap();
        assert!(!old.contains("wet_color_model"));
        assert_eq!(serde_json::from_str::<CustomBrushMeta>(&old).unwrap().wet_color_model,WetColorModel::Rgb);
        meta.wet_color_model=WetColorModel::RybArtistic;
        assert_eq!(serde_json::from_str::<CustomBrushMeta>(&serde_json::to_string(&meta).unwrap()).unwrap(),meta);
    }
    #[test]
    fn pigment_wet_and_smudge_use_same_color_model_and_invalidate_old_checkpoint(){
        let (mut stroke,mut brush,_)=wet_fixture();
        stroke.color=[0,0,255,255];stroke.base_width=6.;
        let mut yellow=Pixmap::new(64,64).unwrap();
        yellow.fill(tiny_skia::Color::from_rgba8(255,255,0,255));
        let history=vec![crate::raster_patch::from_pixmap(&yellow,(0,0)).unwrap()];
        let mut cache=WetPreviewCache::default();
        stroke.points.truncate(1);
        stroke.points[0].x=20.;stroke.points[0].y=20.;
        let (legacy,_)=render_wet_dabs(&stroke,&history,64,64,WET_PREVIEW,&brush,Some((&mut cache,1))).unwrap();
        brush.meta.wet_color_model=WetColorModel::RybArtistic;
        let (pigment,_)=render_wet_dabs(&stroke,&history,64,64,WET_PREVIEW,&brush,Some((&mut cache,1))).unwrap();
        assert_ne!(legacy.data(),pigment.data());assert_eq!(cache.reused_dabs,0);
        assert!(pigment.data().chunks_exact(4).any(|p|p[3]>0&&p[1]>p[0]));
        for explicit in [false,true]{
            if explicit{brush.meta.smudge=Some(SmudgeSettings{pickup:0.75,retention:0.9,mix:0.65,..Default::default()});}
            cache.clear();
            stroke.points.truncate(1);
            for (x,y) in [(25.,20.),(32.,24.),(40.,28.)]{
                stroke.points.push(crate::project::StrokePoint{pen:None,x,y,pressure:0.8});
                let (a,ao)=render_wet_dabs(&stroke,&history,64,64,WET_PREVIEW,&brush,Some((&mut cache,1))).unwrap();
                let (b,bo)=render_wet_dabs(&stroke,&history,64,64,WET_COMMIT,&brush,None).unwrap();
                assert_eq!(ao,bo);assert_eq!(a.data(),b.data());
            }
        }
    }
    #[test]
    fn media_metadata_is_opt_in_and_normalized(){
        let mut meta=super::dual_tests::dual_test_meta(1.);
        let old=serde_json::to_string(&meta).unwrap();
        assert!(!old.contains("\"media\""));
        assert_eq!(serde_json::from_str::<CustomBrushMeta>(&old).unwrap().media,None);
        let mut m=MediaSettings::preset(MediaKind::Watercolor);
        m.viscosity=f32::NAN;m.fluidity=3.;m.dilution=-1.;
        let m=m.normalized();
        assert_eq!((m.viscosity,m.fluidity,m.dilution),(0.,1.,0.));
        meta.media=Some(m);
        assert_eq!(serde_json::from_str::<CustomBrushMeta>(&serde_json::to_string(&meta).unwrap()).unwrap(),meta);
        assert!(wet_enabled(&meta));
    }
    #[test]
    fn watercolor_transport_conserves_coverage_and_responds_to_wet_neighbors(){
        let mut dab=MediaDabScratch::default();dab.reset(3,3).unwrap();
        dab.cells[4]=[0.5,0.5];dab.cells[5][1]=1.;
        let total=(0..3).flat_map(|y|(0..3).map(move |x|(x,y)))
            .map(|(x,y)|dab.transport(x,y,1.,0.)).sum::<f32>();
        assert!((total-0.5).abs()<1e-6);
        assert!(dab.transport(2,1,1.,0.)>dab.transport(0,1,1.,0.));
        assert_eq!(dab.transport(0,0,1.,0.),0.);
        assert_eq!(dab.transport(1,1,0.,0.),0.5);
        assert!(dab.transport(1,1,0.,1.)>0.5);
        dab.cells.fill([0.5,1.]);
        assert_eq!(dab.transport(1,1,1.,1.),0.5);
        assert_eq!(dab.transport(0,0,1.,1.),0.5);
        assert!(dab.reset(1024,1024).is_err());
        dab.reset(1,1).unwrap();assert_eq!(dab.transport(0,0,1.,1.),0.);
    }

    #[test]
    fn watercolor_metadata_is_opt_in_and_legacy_presets_are_unchanged(){
        let old=MediaSettings::preset(MediaKind::Watercolor);
        let json=serde_json::to_string(&old).unwrap();assert!(!json.contains("\"watercolor\""));
        assert_eq!(serde_json::from_str::<MediaSettings>(&json).unwrap(),old);
        let enabled=MediaSettings{watercolor:Some(WatercolorSettings{diffusion:4.,edge_darkening:f32::NAN}),..old}.normalized();
        assert_eq!(enabled.watercolor,Some(WatercolorSettings{diffusion:1.,edge_darkening:0.}));
        assert_eq!(serde_json::from_str::<MediaSettings>(&serde_json::to_string(&enabled).unwrap()).unwrap(),enabled);
        assert!(MediaSettings{kind:MediaKind::Oil,..enabled}.normalized().watercolor.is_none());
        assert!(MediaSettings{watercolor:Some(WatercolorSettings{diffusion:0.,edge_darkening:0.}),..old}.normalized().watercolor.is_none());
    }

    #[test]
    fn watercolor_render_halo_edge_and_cache_match_full_replay(){
        let (mut stroke,mut brush,history)=wet_fixture();
        stroke.color=[20,40,180,255];stroke.opacity=1.;
        let mut media=MediaSettings::preset(MediaKind::Watercolor);
        media.fluidity=1.;media.viscosity=0.;media.paint_load=1.;media.dilution=0.15;media.accumulation=1.;
        media.wetness=Some(WetnessSettings{moisture:1.,drying:0.,rewet:0.,persistent:false});
        let stamp=wet_test_stamp(20.,20.);
        brush.meta.media=Some(media);
        let (legacy,origin)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        media.watercolor=Some(WatercolorSettings{diffusion:1.,edge_darkening:0.});
        brush.meta.media=Some(media);
        let (diffused,other)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        assert_eq!(origin,other);
        assert!(legacy.data().chunks_exact(4).zip(diffused.data().chunks_exact(4))
            .any(|(a,b)|a[3]==0&&b[3]>0));
        media.watercolor.as_mut().unwrap().edge_darkening=1.;
        brush.meta.media=Some(media);
        let (rim,_)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        assert!(rim.data().chunks_exact(4).zip(diffused.data().chunks_exact(4)).any(|(a,b)|a[3]>b[3]));
        assert!(rim.data().chunks_exact(4).all(|p|p[..3].iter().all(|&v|v<=p[3])));
        let mut cache=WetPreviewCache::default();
        let mut stamps=vec![stamp,wet_test_stamp(24.,20.),wet_test_stamp(22.,20.)];
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        stamps.push(wet_test_stamp(21.,20.));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,3);
        stamps[3]=wet_test_stamp(23.,20.);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,3);
        stamps.push(wet_test_stamp(32.,20.));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        media.watercolor.as_mut().unwrap().diffusion=0.2;brush.meta.media=Some(media);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
    }

    #[test]
    fn paper_metadata_normalizes_by_media_and_omits_legacy_defaults(){
        let ink=MediaSettings::preset(MediaKind::Ink);
        assert!(!serde_json::to_string(&ink).unwrap().contains("\"paper\""));
        let p=PaperSettings{absorption:f32::NAN,grain:2.,pigment_buildup:-1.,ink_bleed:0.8};
        let enabled=MediaSettings{paper:Some(p),..ink}.normalized();
        assert_eq!(enabled.paper,Some(PaperSettings{absorption:0.,grain:1.,pigment_buildup:0.,ink_bleed:0.8}));
        assert_eq!(serde_json::from_str::<MediaSettings>(&serde_json::to_string(&enabled).unwrap()).unwrap(),enabled);
        assert_eq!(MediaSettings{kind:MediaKind::Watercolor,..enabled}.normalized().paper.unwrap().ink_bleed,0.);
        assert!(MediaSettings{kind:MediaKind::Oil,..enabled}.normalized().paper.is_none());
        assert!(MediaSettings{paper:Some(PaperSettings{absorption:0.,grain:0.,pigment_buildup:0.,ink_bleed:0.}),..ink}.normalized().paper.is_none());
    }

    #[test]
    fn paper_absorption_buildup_and_tooth_are_bounded_and_independent(){
        let zero=PaperSettings{absorption:0.,grain:0.,pigment_buildup:0.,ink_bleed:0.};
        assert_eq!(zero.deposit(0.4,0.5,0.5,12,5),(0.4,0.4));
        let absorb=PaperSettings{absorption:1.,..zero};
        let dry=absorb.deposit(0.4,0.,0.,12,5);
        let wet=absorb.deposit(0.4,0.,1.,12,5);
        assert_eq!(dry.0,wet.0);assert!(dry.1<wet.1);
        assert!(absorb.mobility(1.)<zero.mobility(1.));
        let buildup=PaperSettings{pigment_buildup:1.,..zero};
        assert_eq!(buildup.deposit(0.4,0.,0.,12,5).0,0.4);
        assert!(buildup.deposit(0.4,0.8,0.,12,5).0>0.4);
        assert_eq!(buildup.deposit(0.,1.,1.,12,5),(0.,0.));
        let grain=PaperSettings{grain:1.,..zero};
        assert_eq!(grain.deposit(0.4,0.,0.,12,5),grain.deposit(0.4,0.,0.,12,5));
        assert!((0..16).any(|x|grain.deposit(0.4,0.,0.,x,5)!=grain.deposit(0.4,0.,0.,12,5)));
        for x in 0..16{let (a,w)=PaperSettings{absorption:1.,grain:1.,pigment_buildup:1.,ink_bleed:1.}.deposit(0.9,1.,0.4,x,5);
            assert!((0.0..=1.0).contains(&a)&&w>=0.&&w<=a);}
    }

    #[test]
    fn ink_bleed_paper_and_moisture_match_full_replay(){
        let (mut stroke,mut brush,history)=wet_fixture();
        stroke.color=[10,20,30,255];stroke.opacity=1.;
        let mut media=MediaSettings::preset(MediaKind::Ink);
        media.fluidity=1.;media.viscosity=0.;media.paint_load=1.;media.dilution=0.05;media.accumulation=1.;
        media.wetness=Some(WetnessSettings{moisture:1.,drying:0.,rewet:0.,persistent:false});
        let stamp=wet_test_stamp(20.,20.);
        brush.meta.media=Some(media);
        let (old,origin)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        let mut p=PaperSettings{absorption:0.,grain:0.,pigment_buildup:0.,ink_bleed:1.};
        media.paper=Some(p);brush.meta.media=Some(media);
        let (bleed,new_origin)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        assert_eq!(origin,new_origin);
        assert!(old.data().chunks_exact(4).zip(bleed.data().chunks_exact(4)).any(|(a,b)|a[3]==0&&b[3]>0));
        // Absorption modifies retained water, not raw pigment coverage.
        p.ink_bleed=0.;p.absorption=1.;media.paper=Some(p);brush.meta.media=Some(media);
        let mut cache=WetPreviewCache::default();
        let (absorbed,_)=render_wet_stamps(&stroke,&[],64,64,WET_PREVIEW,&brush,Some((&mut cache,1)),vec![stamp]).unwrap();
        assert_eq!(old.data(),absorbed.data());
        let center=(20-origin.1) as usize*absorbed.width() as usize+(20-origin.0) as usize;
        let dry=cache.entry.as_ref().unwrap().moisture.as_ref().unwrap().moisture(center,1);
        media.paper=None;brush.meta.media=Some(media);
        render_wet_stamps(&stroke,&[],64,64,WET_PREVIEW,&brush,Some((&mut cache,1)),vec![stamp]).unwrap();
        let unabsorbed=cache.entry.as_ref().unwrap().moisture.as_ref().unwrap().moisture(center,1);
        assert!(dry<unabsorbed);
        p.absorption=0.3;p.grain=0.5;p.pigment_buildup=0.8;p.ink_bleed=1.;
        media.paper=Some(p);brush.meta.media=Some(media);
        let mut stamps=vec![stamp,wet_test_stamp(24.,20.),wet_test_stamp(22.,20.)];
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        stamps.push(wet_test_stamp(21.,20.));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,3);
        stamps[3]=wet_test_stamp(23.,20.);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,3);
        stamps.push(wet_test_stamp(32.,20.));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        media.paper.as_mut().unwrap().grain=0.2;brush.meta.media=Some(media);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        // Watercolor reuses the same paper response without enabling ink bleed.
        media.kind=MediaKind::Watercolor;
        media.watercolor=Some(WatercolorSettings::default());brush.meta.media=Some(media);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
    }

    #[test]
    fn impasto_metadata_is_optional_normalized_and_oil_only(){
        let old=MediaSettings::preset(MediaKind::Oil);
        let json=serde_json::to_string(&old).unwrap();assert!(!json.contains("\"impasto\""));
        assert_eq!(serde_json::from_str::<MediaSettings>(&json).unwrap(),old);
        let s=ImpastoSettings{thickness:3.,bristle_ridges:-1.,lighting:0.8,gloss:f32::NAN,light_angle:500.};
        let enabled=MediaSettings{impasto:Some(s),..old}.normalized();
        assert_eq!(enabled.impasto,Some(ImpastoSettings{thickness:1.,bristle_ridges:0.,lighting:0.8,gloss:0.,light_angle:360.}));
        assert_eq!(serde_json::from_str::<MediaSettings>(&serde_json::to_string(&enabled).unwrap()).unwrap(),enabled);
        for kind in [MediaKind::Ink,MediaKind::Watercolor]{
            assert!(MediaSettings{kind,..enabled}.normalized().impasto.is_none());
        }
        assert!(MediaSettings{impasto:Some(ImpastoSettings{thickness:0.,..s}),..old}.normalized().impasto.is_none());
    }

    #[test]
    fn impasto_height_and_directional_shading_are_bounded(){
        let s=ImpastoSettings{thickness:1.,bristle_ridges:0.8,lighting:1.,gloss:0.5,light_angle:0.};
        assert_eq!(s.height(0.,1.,1.,1.,0.),0.);
        assert!(s.height(0.8,1.,1.,1.,0.)>s.height(0.8,0.2,1.,1.,0.));
        assert!(s.height(0.8,1.,1.,1.,0.)<s.height(0.8,1.,1.,1.,1./12.));
        let rgb=[0.2,0.4,0.6];
        let flat=s.shade(rgb,0.,0.,[1.,0.]);
        assert!(flat.iter().zip(rgb).all(|(a,b)|(*a-b).abs()<1e-6));
        let lit=s.shade(rgb,-0.15,0.,[1.,0.]);
        let shadow=s.shade(rgb,0.15,0.,[1.,0.]);
        assert!(lit[0]>rgb[0]&&shadow[0]<rgb[0]);
        assert_eq!(lit,s.shade(rgb,0.15,0.,[-1.,0.]));
        assert!(lit.into_iter().chain(shadow).all(|v|(0.0..=1.0).contains(&v)));
        let mut scratch=MediaDabScratch::default();scratch.reset(3,3).unwrap();
        scratch.cells[3][1]=0.5;
        assert_eq!(scratch.relief_gradient(1,1),(-0.25,0.));
        scratch.reset(1,1).unwrap();assert_eq!(scratch.relief_gradient(0,0),(0.,0.));
        assert!(scratch.reset(1024,1024).is_err());
    }

    #[test]
    fn impasto_changes_rgb_not_alpha_and_matches_full_replay(){
        let (mut stroke,mut brush,history)=wet_fixture();
        stroke.color=[70,120,190,255];stroke.opacity=1.;
        let mut media=MediaSettings::preset(MediaKind::Oil);
        media.paint_load=1.;media.dilution=0.;media.accumulation=1.;
        brush.meta.media=Some(media);
        let stamp=wet_test_stamp(20.,20.);
        let (plain,origin)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        let mut s=ImpastoSettings{thickness:1.,bristle_ridges:0.8,lighting:1.,gloss:0.5,light_angle:0.};
        media.impasto=Some(s);brush.meta.media=Some(media);
        let (relief,other)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        assert_eq!(origin,other);
        assert_ne!(plain.data(),relief.data());
        assert!(plain.data().chunks_exact(4).zip(relief.data().chunks_exact(4)).all(|(a,b)|a[3]==b[3]));
        assert!(relief.data().chunks_exact(4).all(|p|p[..3].iter().all(|&v|v<=p[3])));
        s.light_angle=180.;media.impasto=Some(s);brush.meta.media=Some(media);
        let (reversed,_)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        assert_ne!(relief.data(),reversed.data());
        s.thickness=0.;media.impasto=Some(s);brush.meta.media=Some(media);
        let (disabled,_)=render_wet_stamps(&stroke,&[],64,64,WET_COMMIT,&brush,None,vec![stamp]).unwrap();
        assert_eq!(plain.data(),disabled.data());
        s.thickness=1.;media.impasto=Some(s);
        media.wetness=Some(WetnessSettings{moisture:1.,drying:0.1,rewet:0.2,persistent:false});
        brush.meta.media=Some(media);
        let mut cache=WetPreviewCache::default();
        let mut stamps=vec![stamp,wet_test_stamp(24.,20.),wet_test_stamp(22.,20.)];
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        stamps.push(wet_test_stamp(21.,20.));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,3);
        stamps[3]=wet_test_stamp(23.,20.);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,3);
        stamps.push(wet_test_stamp(32.,20.));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        media.impasto.as_mut().unwrap().light_angle=90.;brush.meta.media=Some(media);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
    }

    #[test]
    fn media_deposition_responds_to_controls_and_load(){
        let paint=[0.,0.,1.];
        let m=MediaSettings::preset(MediaKind::Oil);
        let strength=|m|WetReservoir::new(paint,0.).with_media(Some(m)).deposit(None,1.).1;
        assert_eq!(strength(MediaSettings{paint_load:0.,..m}),0.);
        assert_eq!(strength(MediaSettings{dilution:1.,..m}),0.);
        assert!(strength(MediaSettings{accumulation:0.,..m})<strength(m));
        let mut r=WetReservoir::new(paint,0.).with_media(Some(m));
        let first=r.deposit(None,1.).1;
        for _ in 0..64{r.deposit(None,1.);}
        assert!(r.deposit(None,1.).1<first);
        let sample=Some(([1.,0.,0.],1.));
        let mut thick=WetReservoir::new(paint,0.).with_media(Some(MediaSettings{viscosity:1.,fluidity:1.,..m}));
        let mut thin=WetReservoir::new(paint,0.).with_media(Some(MediaSettings{viscosity:0.,fluidity:1.,..m}));
        assert!(thin.deposit(sample,1.).0[0]>thick.deposit(sample,1.).0[0]);
        assert!(strength(MediaSettings::preset(MediaKind::Watercolor))<strength(m));
    }
    #[test]
    fn media_modes_match_full_replay_and_invalidate_checkpoints(){
        let (stroke,mut brush,history)=wet_fixture();
        let mut cache=WetPreviewCache::default();
        for kind in [MediaKind::Oil,MediaKind::Watercolor,MediaKind::Ink]{
            brush.meta.media=Some(MediaSettings::preset(kind));
            let stamps=vec![wet_test_stamp(20.,20.),wet_test_stamp(24.,20.)];
            assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
            assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,2);
            let mut changed=brush.meta.media.unwrap();changed.dilution*=0.5;
            brush.meta.media=Some(changed);
            assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
            let mut appended=stamps;appended.push(wet_test_stamp(22.,20.));
            assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&appended,1,2);
        }
    }
    #[test]
    fn moisture_is_local_bounded_and_rewets_dry_history(){
        let settings=WetnessSettings{moisture:1.,drying:1.,rewet:0.,persistent:false};
        let mut field=WetnessField::new(3,3,settings).unwrap();
        let mut back=Pixmap::new(3,3).unwrap();
        back.fill(tiny_skia::Color::from_rgba8(255,0,0,255));
        assert!(field.pickup(&back,1.,1.,0).is_none());
        field.deposit(4,2,1.).unwrap();
        assert_eq!(field.moisture(4,2),1.);
        assert_eq!(field.moisture(3,2),0.);
        assert!(field.pickup(&back,1.,1.,3).unwrap().1>0.);
        assert!(field.pickup(&back,1.,1.,30).is_none());
        field.deposit(4,30,0.5).unwrap();
        assert!((field.moisture(4,30)-0.5).abs()<0.005);
        let rewet=WetnessField::new(3,3,WetnessSettings{rewet:1.,..settings}).unwrap();
        assert_eq!(rewet.pickup(&back,1.,1.,0),pickup_sample(&back,1.,1.));
        assert!(WetnessField::new(4096,4096,settings).is_err());
    }
    #[test]
    fn wetness_metadata_defaults_to_disabled_and_normalizes(){
        let m=MediaSettings::preset(MediaKind::Oil);
        let serialized=serde_json::to_string(&m).unwrap();
        assert!(!serialized.contains("wetness"));
        assert_eq!(serde_json::from_str::<MediaSettings>(&serialized).unwrap(),m);
        let m=MediaSettings{wetness:Some(WetnessSettings{moisture:f32::NAN,drying:5.,rewet:-1.,persistent:false}),..m}.normalized();
        assert_eq!(m.wetness,Some(WetnessSettings{moisture:0.,drying:1.,rewet:0.,persistent:false}));
        assert_eq!(serde_json::from_str::<MediaSettings>(&serde_json::to_string(&m).unwrap()).unwrap(),m);
    }
    #[test]
    fn moisture_checkpoint_rollback_and_crop_growth_match_full_render(){
        let (stroke,mut brush,history)=wet_fixture();
        let mut media=MediaSettings::preset(MediaKind::Watercolor);
        media.wetness=Some(WetnessSettings{moisture:1.,drying:0.4,rewet:0.1,persistent:false});
        brush.meta.media=Some(media);
        let mut cache=WetPreviewCache::default();
        let mut stamps=vec![wet_test_stamp(20.,20.),wet_test_stamp(24.,20.),wet_test_stamp(22.,20.)];
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        stamps.push(wet_test_stamp(21.,20.));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,3);
        stamps[3]=wet_test_stamp(23.,20.);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,3);
        stamps.push(wet_test_stamp(30.,20.));
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
        media.wetness.as_mut().unwrap().drying=0.;
        brush.meta.media=Some(media);
        assert_wet_pixel_parity(&mut cache,&stroke,&brush,&history,&stamps,1,0);
    }
    #[test]
    fn wet_reservoir_keeps_legacy_pickup_and_retention(){
        let mut r=WetReservoir::new([1.,0.,0.],0.5);
        assert_eq!(r.dab(None),[1.,0.,0.]);
        assert_eq!(r.dab(Some([0.,0.,1.])),[0.75,0.,0.25]);
        assert_eq!(r.dab(None),[0.75,0.,0.25]);
        assert_eq!(r.dab(Some([0.,0.,1.])),[0.625,0.,0.375]);
    }
    #[test]
    fn preview_budget_is_strict_without_reducing_commit_limits(){
        assert!(WET_PREVIEW.accepts_crop(256,512,512*1024));
        assert!(!WET_PREVIEW.accepts_crop(257,512,512*1024));
        assert!(!WET_PREVIEW.accepts_crop(256,512,512*1024+1));
        assert!(!WET_PREVIEW.accepts_crop(0,512,1));
        assert!(WET_COMMIT.accepts_crop(1024,1024,1024*1024));
        assert!(WET_PREVIEW.accepts_history(&[]));
    }
    #[test]
    fn pickup_uses_premultiplied_alpha_and_ignores_empty_pixels(){
        let mut p=Pixmap::new(3,3).unwrap();
        assert!(pickup_color(&p,1.0,1.0).is_none());
        p.data_mut()[16..20].copy_from_slice(&[0,0,128,128]);
        let c=pickup_color(&p,1.0,1.0).unwrap();
        assert_eq!(c,[0.,0.,1.]);
        assert_eq!(mix_rgb([1.,0.,0.],c,0.5),[0.5,0.,0.5]);
    }
    #[test]
    fn tiled_rgba_blending_and_pickup_match_dense_reference(){
        let mut dense=Pixmap::new(257,132).unwrap();
        dense.fill(tiny_skia::Color::from_rgba8(20,100,180,190));
        let mut tiled=RgbaTiles::from_pixmap(&dense).unwrap();
        let stamp=wet_test_stamp(128.,128.);
        let tip=round_tip(16,0.8);
        for (x,y,rgb,a) in [(127,127,[1.,0.,0.],0.5),(128,128,[0.,1.,0.],0.4),
            (128,127,[0.,0.,1.],0.8),(256,131,[0.3,0.4,0.5],1.)]{
            let i=y*257+x;
            over_pixel(&mut dense.data_mut()[i*4..i*4+4],rgb,a);
            over_tile_pixel(&mut tiled,i,rgb,a).unwrap();
            assert_eq!(pickup_sample(&dense,128.,128.),pickup_sample(&tiled,128.,128.));
            assert_eq!(pickup_footprint(&dense,128.,128.,&stamp,&tip),pickup_footprint(&tiled,128.,128.,&stamp,&tip));
        }
        assert_eq!(tiled.to_pixmap().unwrap().data(),dense.data());
        let mut field=WetnessField::new(257,132,WetnessSettings::default()).unwrap();
        field.deposit(128*257+128,0,0.8).unwrap();
        assert_eq!(field.pickup(&dense,128.,128.,1),field.pickup(&tiled,128.,128.,1));
    }
    #[test]
    fn source_over_overlay_matches_sequential_composite(){
        let mut back=[0,0,255,255];
        let mut overlay=[0;4];
        for (rgb,a) in [([1.,0.,0.],0.5),([0.,1.,0.],0.4)]{
            over_pixel(&mut back,rgb,a);over_pixel(&mut overlay,rgb,a);
        }
        let keep=1.0-overlay[3] as f32/255.0;
        let composed=[overlay[0],overlay[1],(overlay[2] as f32+255.0*keep).round() as u8,255];
        assert!(back.iter().zip(composed).all(|(a,b)|a.abs_diff(b)<=1));
    }
}

#[cfg(test)]
mod color_dynamics_tests{
    use super::*;
    #[test]
    fn legacy_preserves_rgb_and_invalid_amplitudes_are_sanitized(){
        let base=[30,120,220];
        assert_eq!(ColorDynamics::default().rgb(base,5,8),base);
        let c=ColorDynamics{stroke:[f32::NAN,2.0,-1.0],dab:[0.;3]}.normalized();
        assert_eq!(c.stroke,[0.,1.,0.]);
    }
    #[test]
    fn dab_and_stroke_variation_are_deterministic(){
        let base=[120,70,30];let c=ColorDynamics{stroke:[0.;3],dab:[0.7,0.2,0.2]};
        assert_eq!(c.rgb(base,42,7),c.rgb(base,42,7));
        assert_ne!(c.rgb(base,42,7),c.rgb(base,42,8));
        let c=ColorDynamics{stroke:[0.7,0.2,0.2],dab:[0.;3]};
        assert_eq!(c.rgb(base,42,7),c.rgb(base,42,8));
        assert_ne!(c.rgb(base,42,7),c.rgb(base,43,7));
        assert_eq!(serde_json::from_str::<ColorDynamics>(&serde_json::to_string(&c).unwrap()).unwrap(),c);
    }
    #[test]
    fn abr_color_jitter_maps_per_tip_or_per_stroke(){
        use crate::procraft_abr::{AbrBrush,AbrColor};
        for per_tip in [true,false]{
            let b=AbrBrush{color:Some(AbrColor{hue:0.2,saturation:0.4,brightness:0.3,background:0.,per_tip}),..Default::default()};
            let d=map_abr_preset(b,Path::new("color.abr")).unwrap();
            assert_eq!(if per_tip{d.color_dynamics.dab}else{d.color_dynamics.stroke},[0.2,0.4,0.3]);
        }
    }
}

/// Studio edits normalized stamp presets only. Native Hokusai settings
/// require a separate editor; never pretend these sliders modify its engine.
pub fn studio_supported(meta:&CustomBrushMeta)->bool{
    meta.disabled_reason.is_empty() && !Path::new(&meta.source_path).extension()
        .and_then(|e|e.to_str()).is_some_and(|e|e.eq_ignore_ascii_case("myb"))
}
/// Session-owned normalized image masks. No staging files and no writes
/// to the original brush. Save resolves these keys into owned PNG resources.
#[derive(Default)]
pub struct StudioResources{
    masks:HashMap<String,TipMask>,
    next:u64,
}
#[derive(Clone,Copy)]
pub enum StudioResourceKind{AddTip,ReplaceTip(usize),Grain,Dual}
impl StudioResources{
    pub fn max_tips()->usize{MAX_TIPS}
    fn read(&self,path:&str)->Option<TipMask>{
        if path.starts_with("studio-resource:"){self.masks.get(path).cloned()}
        else{load_tip(Path::new(path))}
    }
    pub fn retain_used(&mut self,meta:&CustomBrushMeta){
        self.masks.retain(|key,_|meta.tip_paths.contains(key)||
            meta.grain.as_ref().is_some_and(|g|g.path==*key)||
            meta.dual.as_ref().is_some_and(|d|d.path==*key));
    }
    pub fn import(&mut self,meta:&mut CustomBrushMeta,kind:StudioResourceKind,path:&Path)->Result<(),String>{
        let ext=path.extension().and_then(|e|e.to_str()).unwrap_or("").to_ascii_lowercase();
        if tip_image_format(&ext).is_none(){return Err("Unsupported image format".into());}
        // Read at most the limit plus one byte, even if the file changes
        // after selection. Use the same dimension/decoder limits as import.
        let mut bytes=Vec::new();
        fs::File::open(path).map_err(|e|e.to_string())?.take(64*1024*1024+1)
            .read_to_end(&mut bytes).map_err(|e|e.to_string())?;
        let image=decode_brush_bytes(&bytes)?;
        let mask=if matches!(kind,StudioResourceKind::Grain){
            let gray=image.to_luma8();
            downsample_tip(TipMask{width:gray.width(),height:gray.height(),data:gray.into_raw()})
        }else{tip_from_image(&image)};
        self.install_mask(meta,kind,mask)
    }
    fn install_mask(&mut self,meta:&mut CustomBrushMeta,kind:StudioResourceKind,mask:TipMask)->Result<(),String>{
        if !grain_mask_valid(&mask){return Err("Invalid brush resource".into());}
        match kind{
            StudioResourceKind::AddTip if meta.tip_paths.len()>=MAX_TIPS=>return Err("Maximum 32 brush tips".into()),
            StudioResourceKind::ReplaceTip(i) if i>=meta.tip_paths.len()=>return Err("Select a valid tip".into()),
            _=>{}
        }
        self.next=self.next.checked_add(1).ok_or("Resource counter exhausted")?;
        let key=format!("studio-resource:{}",self.next);
        match kind{
            StudioResourceKind::AddTip=>{meta.tip_paths.push(key.clone());meta.icon_path.clear();}
            StudioResourceKind::ReplaceTip(i)=>{meta.tip_paths[i]=key.clone();meta.icon_path.clear();}
            StudioResourceKind::Grain=>{
                if let Some(g)=&mut meta.grain{g.path=key.clone();}
                else{meta.grain=Some(GrainMeta{dynamics:GrainDynamics::default(),canvas_fixed:false,
                    path:key.clone(),scale:1.0,depth:1.0,invert:false});}
            }
            StudioResourceKind::Dual=>{
                if let Some(d)=&mut meta.dual{d.path=key.clone();}
                else{meta.dual=Some(DualMeta{independent:false,spacing:1.0,scatter:0.0,scatter_count:1,
                    count_jitter:0.0,scatter_both_axes:false,scatter_pressure:false,count_pressure:false,
                    size_jitter:0.0,flip_x:false,flip_y:false,follow_stroke:false,angle_jitter:0.0,
                    path:key.clone(),scale:1.0,angle_deg:0.0,strength:1.0,source_mode:"Mltp".into()});}
            }
        }
        self.masks.insert(key,mask);
        self.retain_used(meta);
        Ok(())
    }
    pub fn remove_tip(&mut self,meta:&mut CustomBrushMeta,index:usize)->bool{
        if meta.tip_paths.len()<=1||index>=meta.tip_paths.len(){return false;}
        meta.tip_paths.remove(index);
        meta.icon_path.clear();
        self.retain_used(meta);
        true
    }
    pub fn move_tip(&mut self,meta:&mut CustomBrushMeta,from:usize,to:usize)->bool{
        if from>=meta.tip_paths.len()||to>=meta.tip_paths.len()||from==to{return false;}
        meta.tip_paths.swap(from,to);
        meta.icon_path.clear();
        true
    }
    pub fn remove_grain(&mut self,meta:&mut CustomBrushMeta){meta.grain=None;self.retain_used(meta);}
    pub fn remove_dual(&mut self,meta:&mut CustomBrushMeta){meta.dual=None;self.retain_used(meta);}
    pub fn tip_name(&self,path:&str)->String{
        if let Some(mask)=self.masks.get(path){format!("New image · {} × {}",mask.width,mask.height)}
        else{Path::new(path).file_name().and_then(|n|n.to_str()).unwrap_or("Tip").to_owned()}
    }
}
fn studio_draft(meta:&CustomBrushMeta,resources:&StudioResources)->Result<ImportedBrushDraft,String>{
    if !studio_supported(meta){return Err("Native MyPaint editing is not yet supported.".into());}
    let mut tips=Vec::new();
    for path in meta.tip_paths.iter().take(MAX_TIPS){
        let tip=resources.read(path).ok_or("Brush tip missing")?;
        if !grain_mask_valid(&tip){return Err("Invalid brush tip".into());}
        tips.push(tip);
    }
    if tips.is_empty(){return Err("No brush tips".into());}
    let grain=if let Some(g)=&meta.grain{
        let mask=resources.read(&g.path).ok_or("Grain resource missing")?;
        Some(grain_from_meta(mask,g).ok_or("Invalid grain resource")?)
    }else{None};
    let dual=if let Some(d)=&meta.dual{
        let mask=resources.read(&d.path).ok_or("Secondary tip missing")?;
        let mut draft=dual_from_mask(mask,d.scale,d.angle_deg,d.strength,d.source_mode.clone()).ok_or("Invalid secondary resource")?;
        draft.independent=d.independent;draft.spacing=d.spacing.clamp(0.1,4.0);draft.scatter=d.scatter.clamp(0.0,3.0);
        draft.scatter_count=d.scatter_count.clamp(1,16);draft.count_jitter=d.count_jitter.clamp(0.0,1.0);
        draft.scatter_both_axes=d.scatter_both_axes;draft.scatter_pressure=d.scatter_pressure;draft.count_pressure=d.count_pressure;
        draft.size_jitter=d.size_jitter.clamp(0.0,1.0);draft.flip_x=d.flip_x;draft.flip_y=d.flip_y;
        draft.follow_stroke=d.follow_stroke;draft.angle_jitter=d.angle_jitter.clamp(0.0,180.0);
        Some(draft)
    }else{None};
    Ok(ImportedBrushDraft{
        primary_dynamics:meta.primary_dynamics.clone().normalized(),
        color_dynamics:meta.color_dynamics.clone().normalized(),wet_mix:meta.wet_mix.clamp(0.0,1.0),smudge:meta.smudge.map(SmudgeSettings::normalized),wet_color_model:meta.wet_color_model,media:meta.media.map(MediaSettings::normalized),
        dual,grain,pressure_curves:meta.pressure_curves.clone().normalized(),
        suggested_name:meta.name.clone(),source_format:format!("{} / Studio copy",meta.source_format),
        source_path:PathBuf::from(&meta.source_path),tips,icon:load_icon(Path::new(&meta.icon_path)),
        default_size:meta.default_size.clamp(1.0,120.0),spacing:meta.spacing.clamp(0.02,2.0),
        opacity:meta.opacity.clamp(0.05,1.0),flow:meta.flow.clamp(0.02,1.0),
        size_pressure:meta.size_pressure.clamp(0.0,1.0),opacity_pressure:meta.opacity_pressure.clamp(0.0,1.0),
        angle_deg:meta.angle_deg.rem_euclid(360.0),follow_stroke:meta.follow_stroke,scatter:meta.scatter.clamp(0.0,3.0),
        random_tip:meta.random_tip,tip_scale:meta.tip_scale.clamp(0.05,8.0),render_mode:meta.render_mode,
        auxiliary_resource_path:None,compatibility_note:format!("Studio copy. {}",meta.compatibility_note),
    })
}
// Stick-owned portable format. Never extract archive member paths or trust
// serialized filesystem paths. Only generated resource names are accepted.
const PACK_MAX_BYTES:u64=128*1024*1024;
const PACK_MAX_MANIFEST:u64=2*1024*1024;
const PACK_MAX_BRUSHES:usize=128;
const PACK_FORMAT:&str="Stick portable / Studio copy";

#[derive(Serialize,Deserialize)]
struct PortableManifest{version:u32,brushes:Vec<CustomBrushMeta>}
struct PortableBrush{meta:CustomBrushMeta,tips:Vec<TipMask>,grain:Option<TipMask>,dual:Option<TipMask>,icon:Option<IconImage>}

fn pack_nonce()->Result<String,String>{
    let mut bytes=[0u8;32];
    getrandom::getrandom(&mut bytes).map_err(|e|e.to_string())?;
    Ok(bytes.iter().map(|b|format!("{b:02x}")).collect())
}
fn pack_resource(index:usize,kind:&str)->String{format!("brushes/{index}/{kind}.bin")}
fn pack_mask_bytes(w:u32,h:u32,data:&[u8])->Vec<u8>{
    let mut out=Vec::with_capacity(8+data.len());
    out.extend_from_slice(&w.to_le_bytes());out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(data);out
}
fn pack_decode_pixels(bytes:Vec<u8>,channels:usize,side:u32)->Result<(u32,u32,Vec<u8>),String>{
    if bytes.len()<8{return Err("Truncated brush resource".into());}
    let w=u32::from_le_bytes(bytes[..4].try_into().unwrap());
    let h=u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if w==0||h==0||w>side||h>side||
        (w as usize).checked_mul(h as usize).and_then(|n|n.checked_mul(channels))!=Some(bytes.len()-8){
        return Err("Invalid brush resource dimensions".into());
    }
    Ok((w,h,bytes[8..].to_vec()))
}
fn pack_read_entry<R:Read+std::io::Seek>(zip:&mut zip::ZipArchive<R>,name:&str,limit:u64,budget:&mut u64)->Result<Vec<u8>,String>{
    let mut file=zip.by_name(name).map_err(|e|format!("Missing pack resource {name}: {e}"))?;
    let size=file.size();
    if file.is_dir()||size>limit||size>*budget{return Err("Brush pack exceeds resource limits".into());}
    let mut bytes=Vec::new();
    (&mut file).take(size+1).read_to_end(&mut bytes).map_err(|e|e.to_string())?;
    if bytes.len() as u64!=size{return Err("Brush pack resource length mismatch".into());}
    *budget-=size;
    Ok(bytes)
}
fn pack_clean_meta(meta:&mut CustomBrushMeta)->Result<(),String>{
    meta.name=meta.name.trim().to_owned();
    if meta.name.is_empty()||meta.name.chars().count()>128||meta.name.chars().any(char::is_control){
        return Err("Brush name must contain 1–128 printable characters".into());
    }
    meta.group=normalize_group(&meta.group)?;
    meta.id.clear();meta.source_path.clear();meta.source_format=PACK_FORMAT.into();
    meta.favorite=false;meta.disabled_reason.clear();
    meta.compatibility_note="Portable normalized Stick brush.".into();
    meta.engine_version=CUSTOM_BRUSH_ENGINE_VERSION;
    meta.primary_dynamics=meta.primary_dynamics.clone().normalized();
    meta.color_dynamics=meta.color_dynamics.clone().normalized();
    meta.pressure_curves=meta.pressure_curves.clone().normalized();
    meta.default_size=meta.default_size.clamp(1.0,2000.0);
    meta.spacing=meta.spacing.clamp(0.02,2.0);meta.opacity=meta.opacity.clamp(0.05,1.0);
    meta.flow=meta.flow.clamp(0.02,1.0);meta.wet_mix=meta.wet_mix.clamp(0.0,1.0);
    meta.smudge=meta.smudge.map(SmudgeSettings::normalized);
    meta.media=meta.media.map(MediaSettings::normalized);
    meta.size_pressure=meta.size_pressure.clamp(0.0,1.0);meta.opacity_pressure=meta.opacity_pressure.clamp(0.0,1.0);
    meta.angle_deg=meta.angle_deg.rem_euclid(360.0);meta.scatter=meta.scatter.clamp(0.0,3.0);
    meta.tip_scale=meta.tip_scale.clamp(0.05,8.0);
    if let Some(g)=&mut meta.grain{
        g.scale=g.scale.clamp(0.05,4.0);g.depth=g.depth.clamp(0.0,1.0);
        g.dynamics=g.dynamics.clone().normalized();
    }
    if let Some(d)=&mut meta.dual{
        d.scale=d.scale.clamp(0.05,4.0);d.angle_deg=d.angle_deg.rem_euclid(360.0);d.strength=d.strength.clamp(0.0,1.0);
        d.spacing=d.spacing.clamp(0.1,4.0);d.scatter=d.scatter.clamp(0.0,3.0);
        d.scatter_count=d.scatter_count.clamp(1,16);d.count_jitter=d.count_jitter.clamp(0.0,1.0);
        d.size_jitter=d.size_jitter.clamp(0.0,1.0);d.angle_jitter=d.angle_jitter.clamp(0.0,180.0);
        if d.source_mode.len()>64{return Err("Invalid dual blend mode".into());}
    }
    Ok(())
}
fn pack_expected_resources(meta:&CustomBrushMeta,index:usize)->Result<Vec<String>,String>{
    if meta.tip_paths.is_empty()||meta.tip_paths.len()>MAX_TIPS{return Err("Invalid portable tip count".into());}
    let mut names=Vec::new();
    for (i,path) in meta.tip_paths.iter().enumerate(){
        let expected=pack_resource(index,&format!("tip_{i}"));
        if *path!=expected{return Err("Invalid portable tip reference".into());}
        names.push(expected);
    }
    for (path,kind) in [(meta.grain.as_ref().map(|g|g.path.as_str()),"grain"),
                        (meta.dual.as_ref().map(|d|d.path.as_str()),"dual")]{
        if let Some(path)=path{
            let expected=pack_resource(index,kind);
            if path!=expected{return Err("Invalid portable mask reference".into());}
            names.push(expected);
        }
    }
    if !meta.icon_path.is_empty(){
        let expected=pack_resource(index,"icon");
        if meta.icon_path!=expected{return Err("Invalid portable icon reference".into());}
        names.push(expected);
    }
    Ok(names)
}
fn encode_portable<W:std::io::Write+std::io::Seek>(writer:W,brushes:&[PortableBrush])->Result<W,String>{
    use std::io::Write;
    if brushes.is_empty()||brushes.len()>PACK_MAX_BRUSHES{return Err("Pack must contain 1–128 brushes".into());}
    let mut manifest=PortableManifest{version:1,brushes:Vec::new()};
    let mut zip=zip::ZipWriter::new(writer);
    let options=zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut budget=PACK_MAX_BYTES;
    let mut write_entry=|name:&str,data:&[u8]|->Result<(),String>{
        if data.len() as u64>budget{return Err("Pack exceeds 128 MiB expanded limit".into());}
        budget-=data.len() as u64;
        zip.start_file(name,options).map_err(|e|e.to_string())?;
        zip.write_all(data).map_err(|e|e.to_string())
    };
    for (index,b) in brushes.iter().enumerate(){
        let mut meta=b.meta.clone();pack_clean_meta(&mut meta)?;
        if b.tips.is_empty()||b.tips.len()>MAX_TIPS{return Err("Invalid portable tip count".into());}
        meta.tip_paths.clear();
        for (i,tip) in b.tips.iter().enumerate(){
            if !grain_mask_valid(tip){return Err("Invalid portable tip".into());}
            let name=pack_resource(index,&format!("tip_{i}"));
            write_entry(&name,&pack_mask_bytes(tip.width,tip.height,&tip.data))?;
            meta.tip_paths.push(name);
        }
        for (field,mask,kind) in [(meta.grain.as_mut().map(|g|&mut g.path),b.grain.as_ref(),"grain"),
                                    (meta.dual.as_mut().map(|g|&mut g.path),b.dual.as_ref(),"dual")]{
            match (field,mask){
                (Some(path),Some(mask))=>{
                    if !grain_mask_valid(mask){return Err("Invalid portable mask".into());}
                    *path=pack_resource(index,kind);
                    write_entry(path,&pack_mask_bytes(mask.width,mask.height,&mask.data))?;
                }
                (None,None)=>{},
                _=>return Err("Brush mask missing".into()),
            }
        }
        meta.icon_path.clear();
        if let Some(icon)=&b.icon{
            if icon.width==0||icon.height==0||icon.width>200||icon.height>200||
                icon.width as usize*icon.height as usize*4!=icon.rgba.len(){return Err("Invalid portable icon".into());}
            meta.icon_path=pack_resource(index,"icon");
            write_entry(&meta.icon_path,&pack_mask_bytes(icon.width,icon.height,&icon.rgba))?;
        }
        manifest.brushes.push(meta);
    }
    let json=serde_json::to_vec(&manifest).map_err(|e|e.to_string())?;
    if json.len() as u64>PACK_MAX_MANIFEST{return Err("Pack manifest too large".into());}
    write_entry("manifest.json",&json)?;
    zip.finish().map_err(|e|e.to_string())
}
fn decode_portable<R:Read+std::io::Seek>(reader:R)->Result<Vec<PortableBrush>,String>{
    let mut zip=zip::ZipArchive::new(reader).map_err(|e|e.to_string())?;
    if zip.len()>1+PACK_MAX_BRUSHES*(MAX_TIPS+3){return Err("Too many brush pack entries".into());}
    let mut budget=PACK_MAX_BYTES;
    let json=pack_read_entry(&mut zip,"manifest.json",PACK_MAX_MANIFEST,&mut budget)?;
    let manifest:PortableManifest=serde_json::from_slice(&json).map_err(|e|e.to_string())?;
    if manifest.version!=1||manifest.brushes.is_empty()||manifest.brushes.len()>PACK_MAX_BRUSHES{
        return Err("Unsupported or empty Stick brush pack".into());
    }
    let mut expected=std::collections::HashSet::from(["manifest.json".to_owned()]);
    for (i,meta) in manifest.brushes.iter().enumerate(){
        for name in pack_expected_resources(meta,i)?{expected.insert(name);}
    }
    let mut seen=std::collections::HashSet::new();
    for i in 0..zip.len(){
        let file=zip.by_index(i).map_err(|e|e.to_string())?;
        if file.is_dir()||!expected.contains(file.name())||!seen.insert(file.name().to_owned()){
            return Err("Unexpected or duplicate pack member".into());
        }
    }
    if seen!=expected{return Err("Incomplete brush pack".into());}
    let mut out=Vec::new();
    for mut meta in manifest.brushes{
        pack_clean_meta(&mut meta)?;
        let mut read_mask=|name:&str|->Result<TipMask,String>{
            let bytes=pack_read_entry(&mut zip,name,8+u64::from(MAX_TIP_SIDE).pow(2),&mut budget)?;
            let (width,height,data)=pack_decode_pixels(bytes,1,MAX_TIP_SIDE)?;
            Ok(TipMask{width,height,data})
        };
        let tips=meta.tip_paths.iter().map(|name|read_mask(name)).collect::<Result<Vec<_>,_>>()?;
        let grain=meta.grain.as_ref().map(|g|read_mask(&g.path)).transpose()?;
        let dual=meta.dual.as_ref().map(|g|read_mask(&g.path)).transpose()?;
        let icon=if meta.icon_path.is_empty(){None}else{
            let bytes=pack_read_entry(&mut zip,&meta.icon_path,8+200*200*4,&mut budget)?;
            let (width,height,rgba)=pack_decode_pixels(bytes,4,200)?;
            Some(IconImage{width,height,rgba})
        };
        out.push(PortableBrush{meta,tips,grain,dual,icon});
    }
    Ok(out)
}
pub fn export_brush_pack(path:&Path,list:&[CustomBrushMeta],ids:&[String])->Result<usize,String>{
    if ids.is_empty()||ids.len()>PACK_MAX_BRUSHES{return Err("Select 1–128 brushes to export".into());}
    let mut brushes=Vec::new();let mut bytes=0u64;
    for id in ids{
        let meta=list.iter().find(|b|&b.id==id).ok_or("Brush not found")?;
        if !studio_supported(meta){return Err(format!("Cannot export native MyPaint or disabled brush: {}",meta.name));}
        if meta.tip_paths.is_empty()||meta.tip_paths.len()>MAX_TIPS{return Err("Invalid brush tip count".into());}
        let mut load=|path:&str|->Result<TipMask,String>{
            let mask=load_tip(Path::new(path)).ok_or("Brush resource missing")?;
            if !grain_mask_valid(&mask){return Err("Invalid brush resource".into());}
            bytes=bytes.saturating_add(mask.data.len() as u64+8);
            if bytes>PACK_MAX_BYTES{return Err("Pack exceeds expanded resource limit".into());}
            Ok(mask)
        };
        let tips=meta.tip_paths.iter().map(|p|load(p)).collect::<Result<Vec<_>,_>>()?;
        let grain=meta.grain.as_ref().map(|g|load(&g.path)).transpose()?;
        let dual=meta.dual.as_ref().map(|g|load(&g.path)).transpose()?;
        let icon=load_icon(Path::new(&meta.icon_path));
        bytes=bytes.saturating_add(icon.as_ref().map_or(0,|i|i.rgba.len() as u64+8));
        if bytes>PACK_MAX_BYTES{return Err("Pack exceeds expanded resource limit".into());}
        brushes.push(PortableBrush{meta:meta.clone(),tips,grain,dual,icon});
    }
    let temp=path.with_extension(format!("{}.tmp",pack_nonce()?));
    let file=fs::OpenOptions::new().write(true).create_new(true).open(&temp).map_err(|e|e.to_string())?;
    let result=(||{
        let file=encode_portable(file,&brushes)?;
        file.sync_all().map_err(|e|e.to_string())?;
        drop(file);
        fs::rename(&temp,path).map_err(|e|e.to_string())?;
        Ok(brushes.len())
    })();
    if result.is_err(){let _=fs::remove_file(temp);}
    result
}
fn install_portable(root:&Path,brush:PortableBrush)->Result<CustomBrushMeta,String>{
    let mut meta=brush.meta;
    let id=pack_nonce()?;
    let dir=root.join(&id);
    fs::create_dir(&dir).map_err(|e|e.to_string())?;
    let result=(||{
        meta.id=id;
        meta.tip_paths.clear();
        for tip in &brush.tips{
            let path=store_shared_mask(root,tip)?;
            meta.tip_paths.push(path.to_string_lossy().into_owned());
        }
        if let (Some(g),Some(mask))=(&mut meta.grain,brush.grain){
            let path=store_shared_mask(root,&mask)?;g.path=path.to_string_lossy().into_owned();
        }
        if let (Some(d),Some(mask))=(&mut meta.dual,brush.dual){
            let path=store_shared_mask(root,&mask)?;d.path=path.to_string_lossy().into_owned();
        }
        let icon_path=dir.join("icon.png");
        if let Some(icon)=brush.icon{save_icon_png(&icon,&icon_path)?;}
        else{save_tip_preview_png(&brush.tips[0],&icon_path)?;}
        meta.icon_path=icon_path.to_string_lossy().into_owned();
        // A small local source marker supports Studio copies without storing
        // the whole imported pack once for each brush.
        let source=dir.join("source.stickpreset");
        fs::write(&source,b"Stick portable normalized preset v1\n").map_err(|e|e.to_string())?;
        meta.source_path=source.to_string_lossy().into_owned();
        Ok(meta)
    })();
    if result.is_err(){let _=fs::remove_dir_all(dir);}
    result
}
pub fn import_brush_pack(path:&Path,library:&mut Vec<CustomBrushMeta>)->Result<usize,String>{
    let file=fs::File::open(path).map_err(|e|e.to_string())?;
    if file.metadata().map_err(|e|e.to_string())?.len()>PACK_MAX_BYTES+PACK_MAX_MANIFEST{
        return Err("Brush pack file too large".into());
    }
    let brushes=decode_portable(file)?;
    let root=brush_root();fs::create_dir_all(&root).map_err(|e|e.to_string())?;
    let mut added:Vec<CustomBrushMeta>=Vec::new();
    let result=(||{
        for brush in brushes{added.push(install_portable(&root,brush)?);}
        let mut updated=library.clone();updated.extend(added.iter().cloned());
        write_library_file(&updated)?;
        for meta in &added{register_meta(meta);}
        *library=updated;
        Ok(added.len())
    })();
    if result.is_err(){for meta in &added{let _=fs::remove_dir_all(root.join(&meta.id));}}
    result
}

pub fn save_studio_copy(meta:&CustomBrushMeta,resources:&StudioResources,library:&[CustomBrushMeta])->Result<CustomBrushMeta,String>{
    let draft=studio_draft(meta,resources)?;
    let mut installed=install_draft(&draft,&meta.name,None)?;
    installed.group=meta.group.clone();
    let mut updated=library.to_vec();updated.push(installed.clone());
    if let Err(e)=save_library(&updated){
        delete_brush(&installed.id);
        return Err(e);
    }
    Ok(installed)
}
/// Fixed pressure-ramp sample on a small local surface, with no runtime
/// registration or edits to the original preset.
pub fn studio_sample_color(meta:&CustomBrushMeta,resources:&StudioResources,rgb:[u8;3])->Result<egui::ColorImage,String>{
    let points=(0..=48).map(|i|{
        let t=i as f32/48.0;
        crate::project::StrokePoint{pen:None,x:40.0+280.0*t,y:84.0+(t*std::f32::consts::TAU).sin()*23.0,
            pressure:0.15+0.85*(t*std::f32::consts::PI).sin()}
    }).collect();
    studio_freehand(meta,resources,&[points],rgb)
}
/// Small dry/wet test surface. No project mutation or runtime registration.
pub fn studio_freehand(meta:&CustomBrushMeta,resources:&StudioResources,paths:&[Vec<crate::project::StrokePoint>],rgb:[u8;3])->Result<egui::ColorImage,String>{
    if paths.len()>4||paths.iter().any(|p|p.len()>96){return Err("Too many preview points".into());}
    let draft=studio_draft(meta,resources)?;
    let mut tips=draft.tips;
    let fixed_grain=draft.grain.and_then(|grain|prepare_grain(grain,&mut tips));
    for tip in &mut tips{
        if let Some(d)=&draft.dual{if !d.independent{apply_dual(tip,&d.mask,d.scale,d.angle_deg,d.strength,&d.source_mode);}}
    }
    let dual_tip=draft.dual.as_ref().filter(|d|d.independent).map(|d|Arc::new(d.mask.clone()));
    let tips=tips.into_iter().map(Arc::new).collect();
    let brush=RuntimeBrush{fixed_grain,dual_tip,meta:meta.clone(),tips,icon:None,hokusai:None};
    let mut canvas=Pixmap::new(360,168).ok_or("Preview allocation failed")?;
    canvas.fill(tiny_skia::Color::from_rgba8(250,250,250,255));
    let wet=wet_enabled(meta);
    let mut history=Vec::new();
    if wet{
        // Keep the display paper separate from actual sampled paint.
        // The test path crosses two swatches and then transparent space.
        let mut swatches=Pixmap::new(360,168).ok_or("Preview allocation failed")?;
        for y in 32usize..136{for x in 40usize..240{
            let color=if x<140{
                if meta.wet_color_model==WetColorModel::RybArtistic{[245,220,30,255]}else{[220,73,40,255]}
            }else{[40,115,205,255]};
            let j=(y*360+x)*4;swatches.data_mut()[j..j+4].copy_from_slice(&color);
        }}
        history.push(crate::raster_patch::from_pixmap(&swatches,(0,0)).ok_or("Could not encode test swatches")?);
        canvas.draw_pixmap(0,0,swatches.as_ref(),&PixmapPaint::default(),Transform::identity(),None);
    }
    let mut session_seed=None;
    for (i,points) in paths.iter().enumerate(){
        if points.is_empty(){continue;}
        if points.iter().any(|p|!p.x.is_finite()||!p.y.is_finite()||!p.pressure.is_finite()||
            !(0.0..=360.0).contains(&p.x)||!(0.0..=168.0).contains(&p.y)||!(0.0..=1.0).contains(&p.pressure)){
            return Err("Invalid preview points".into());
        }
        let stroke=Stroke{points:points.clone(),color:[rgb[0],rgb[1],rgb[2],255],fill_color:None,base_width:meta.default_size.clamp(1.0,64.0),
            is_vector:false,brush_preset:crate::project::KritaBrushPreset::GPenInk,opacity:meta.opacity,
            brush_texture_id:Some(format!("custom:{}:studio-sample-{i}",meta.id)),tip_shape:crate::project::BrushTipShape::Round};
        if let Some(settings)=meta.smudge.filter(|s|s.displacement&&meta.media.is_none()).map(SmudgeSettings::normalized){
            if let Some(result)=crate::raster_patch::displace_composited_strokes(&history,&[stroke],360,168,None,settings)?{
                history=result;
                canvas.fill(tiny_skia::Color::from_rgba8(250,250,250,255));
                for patch in &history{crate::raster_patch::render(&mut canvas,patch,Transform::identity());}
            }
        }else if wet{
            // Four short strokes; cap work more tightly than final canvas commit.
            let budget=WetBudget{pixels:128*1024,work:2*1024*1024,points:96,previous:5,previous_points:64};
            let mut cache=WetPreviewCache::default();
            cache.set_seed(session_seed.take());
            let (pix,origin)=render_wet_dabs(&stroke,&history,360,168,budget,&brush,Some((&mut cache,0)))?;
            if let Some(patch)=wet_overlay_patch(&pix,origin)?{
                session_seed=cache.capture_session();
                history.push(patch);
                canvas.draw_pixmap(origin.0 as i32,origin.1 as i32,pix.as_ref(),&PixmapPaint::default(),Transform::identity(),None);
            }
        }else{
            let (pix,x,y,step)=dynamic_color_raster(&stroke,&brush,[rgb[0],rgb[1],rgb[2],(meta.opacity*255.0).round() as u8])
                .ok_or("Preview exceeds its render budget")?;
            canvas.draw_pixmap(0,0,pix.as_ref(),&PixmapPaint{quality:FilterQuality::Bilinear,..Default::default()},dynamic_raster_transform(x,y,step),None);
        }
    }
    let pixels=canvas.pixels().iter().map(|p|egui::Color32::from_rgb(p.red(),p.green(),p.blue())).collect();
    Ok(egui::ColorImage{size:[360,168],pixels})
}


#[cfg(test)]
mod canvas_grain_tests{
    use super::*;
    #[test]
    fn fixed_paper_repeats_in_project_coordinates_including_negative_crops(){
        let mut g=grain_from_mask(TipMask{width:2,height:1,data:vec![0,255]},1.0,1.0,false).unwrap();
        g.canvas_fixed=true;
        assert_eq!(fixed_grain_coverage(Some(&g),0.5,0.5),0.0);
        assert_eq!(fixed_grain_coverage(Some(&g),1.5,0.5),1.0);
        assert_eq!(fixed_grain_coverage(Some(&g),-0.5,0.5),1.0);
        assert_eq!(fixed_grain_coverage(Some(&g),2.5,0.5),0.0);
        g.invert=true;
        assert_eq!(fixed_grain_coverage(Some(&g),0.5,0.5),1.0);
        g.depth=0.0;
        assert_eq!(fixed_grain_coverage(Some(&g),1.5,0.5),1.0);
    }
    #[test]
    fn legacy_metadata_keeps_tip_local_mode(){
        let old=r#"{"path":"grain.png","scale":1.0,"depth":0.5,"invert":false}"#;
        let mut g:GrainMeta=serde_json::from_str(old).unwrap();
        assert!(!g.canvas_fixed);
        g.canvas_fixed=true;
        assert!(serde_json::from_str::<GrainMeta>(&serde_json::to_string(&g).unwrap()).unwrap().canvas_fixed);
    }
    #[test]
    fn abr_each_tip_flag_selects_grain_coordinates(){
        use crate::procraft_abr::{AbrBrush,AbrTexture};
        for each_tip in [true,false]{
            let b=AbrBrush{texture:Some(AbrTexture{name:"Paper".into(),width:2,height:1,pixels:vec![0,255],
                scale:Some(1.0),depth:Some(1.0),invert:false,min_depth:None,depth_control:0,depth_jitter:0.0,
                brightness:0,contrast:0,blend:None,each_tip}),..Default::default()};
            let g=map_abr_preset(b,Path::new("paper.abr")).unwrap().grain.unwrap();
            assert_eq!(g.canvas_fixed,!each_tip);
        }
    }
}


#[cfg(test)]
mod tip_texture_cache_tests{
    use super::*;
    #[test]
    fn evicts_oldest_by_byte_budget_and_refreshes_recency(){
        let mut order=TipTextureCacheOrder::default();
        let a=egui::Id::new("a");let b=egui::Id::new("b");let c=egui::Id::new("c");
        let bytes=MAX_TIP_TEXTURE_BYTES/2;
        assert!(order.touch(1,a,bytes).is_empty());
        assert!(order.touch(1,b,bytes).is_empty());
        assert!(order.touch(1,a,bytes).is_empty());
        assert_eq!(order.touch(1,c,bytes),vec![b]);
        assert_eq!(order.entries,vec![(a,bytes),(c,bytes)]);
    }
    #[test]
    fn bounds_count_and_discards_stale_generation(){
        let mut order=TipTextureCacheOrder::default();
        for i in 0..MAX_TIP_TEXTURE_ENTRIES+3{
            order.touch(1,egui::Id::new(i),4);
        }
        assert_eq!(order.entries.len(),MAX_TIP_TEXTURE_ENTRIES);
        assert_eq!(order.entries[0].0,egui::Id::new(3usize));
        let key=egui::Id::new("new_generation");
        assert_eq!(order.touch(2,key,4).len(),MAX_TIP_TEXTURE_ENTRIES);
        assert_eq!(order.entries,vec![(key,4)]);
    }
    #[test]
    fn cached_texture_reuses_handle_and_reloads_after_generation_change(){
        let ctx=egui::Context::default();
        let key=|generation|egui::Id::new(("test_tip",generation));
        let first=cached_tip_texture(&ctx,1,key(1),4,||ctx.load_texture("first",
            egui::ColorImage{size:[1,1],pixels:vec![egui::Color32::WHITE]},egui::TextureOptions::LINEAR));
        let second=cached_tip_texture(&ctx,1,key(1),4,||panic!("cache miss"));
        assert_eq!(first.id(),second.id());
        let replacement=cached_tip_texture(&ctx,2,key(2),4,||ctx.load_texture("replacement",
            egui::ColorImage{size:[1,1],pixels:vec![egui::Color32::BLACK]},egui::TextureOptions::LINEAR));
        assert_ne!(first.id(),replacement.id());
        assert!(ctx.data(|data|data.get_temp::<egui::TextureHandle>(key(1))).is_none());
    }
}
