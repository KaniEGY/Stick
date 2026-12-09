//! Embedded raster paint patches: no external temporary PNG paths.
use crate::project::{Stroke,StrokePoint,BrushTipShape,KritaBrushPreset,TextItem,MediaItem,LayerEffectPreset};
use base64::{Engine as _,engine::general_purpose::STANDARD};
use eframe::egui;
use tiny_skia::{Pixmap,IntSize,Transform,PixmapPaint,FilterQuality};

const PREFIX:&str="stick-raster-png-v1:";
const TILE_PREFIX:&str="stick-raster-tiles-v1:";
const TILE_MAGIC:&[u8;8]=b"STTILE01";
const TILE_SIDE:u32=128;
const TILE_HEADER:usize=24;
const TILE_MAX_SIDE:u32=32768;
const MAX_PIXELS:u64=16*1024*1024;
const MAX_ENCODED:usize=96*1024*1024;

pub fn is_patch(s:&Stroke)->bool {
    s.brush_texture_id.as_deref().is_some_and(|id|id.starts_with(PREFIX)||id.starts_with(TILE_PREFIX))
}

/// Inspect the embedded PNG header only, without decoding the full image.
pub(crate) fn preview_patch_pixels(s:&Stroke)->Option<u64>{
    let id=s.brush_texture_id.as_deref()?;
    if let Some(data)=id.strip_prefix(TILE_PREFIX){
        if data.len()>1024*1024{return None;}
        let bytes=STANDARD.decode(data.get(..32)?).ok()?;
        let (w,h,_)=tile_header(&bytes)?;
        return Some(u64::from(w)*u64::from(h));
    }
    let data=id.strip_prefix(PREFIX)?;
    // 24 PNG bytes = 32 base64 characters, aligned on a quantum boundary.
    if data.len()>1024*1024{return None;}
    let prefix=data.get(..32)?;
    let bytes=STANDARD.decode(prefix).ok()?;
    if bytes.len()!=24||&bytes[..8]!=b"\x89PNG\r\n\x1a\n"||&bytes[12..16]!=b"IHDR"{return None;}
    let w=u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h=u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    let pixels=u64::from(w)*u64::from(h);
    (pixels>0&&pixels<=MAX_PIXELS).then_some(pixels)
}
fn decode(s:&Stroke)->Option<Pixmap> {
    let id=s.brush_texture_id.as_deref()?;
    if let Some(data)=id.strip_prefix(TILE_PREFIX){
        if data.len()>MAX_ENCODED{return None;}
        return decode_tiles(&STANDARD.decode(data).ok()?);
    }
    let data=id.strip_prefix(PREFIX)?;
    if data.len()>MAX_ENCODED {return None;}
    let bytes=STANDARD.decode(data).ok()?;
    if bytes.len()<24 || &bytes[..8]!=b"\x89PNG\r\n\x1a\n" || &bytes[12..16]!=b"IHDR" {return None;}
    let w=u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h=u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if w==0 || h==0 || u64::from(w)*u64::from(h)>MAX_PIXELS {return None;}
    Pixmap::decode_png(&bytes).ok()
}

fn read_u32(bytes:&[u8],offset:usize)->Option<u32>{
    Some(u32::from_le_bytes(bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?))
}
fn tile_header(bytes:&[u8])->Option<(u32,u32,u32)>{
    if bytes.get(..8)?!=TILE_MAGIC{return None;}
    let w=read_u32(bytes,8)?;let h=read_u32(bytes,12)?;let n=read_u32(bytes,16)?;
    if w==0||h==0||w>TILE_MAX_SIDE||h>TILE_MAX_SIDE||u64::from(w)*u64::from(h)>MAX_PIXELS||
        n==0||n>w.div_ceil(TILE_SIDE)*h.div_ceil(TILE_SIDE)||read_u32(bytes,20)?!=0{return None;}
    Some((w,h,n))
}
// Records: strictly increasing row-major tile index, compressed length,
// independent zlib stream of premultiplied RGBA. Missing tiles are clear.
fn encode_tiles(p:&Pixmap)->Option<String>{
    use std::io::Write;
    let (w,h)=(p.width(),p.height());
    if w==0||h==0||w>TILE_MAX_SIDE||h>TILE_MAX_SIDE||u64::from(w)*u64::from(h)>MAX_PIXELS{return None;}
    let nx=w.div_ceil(TILE_SIDE);let ny=h.div_ceil(TILE_SIDE);
    let mut out=Vec::new();
    out.extend_from_slice(TILE_MAGIC);out.extend_from_slice(&w.to_le_bytes());out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());out.extend_from_slice(&0u32.to_le_bytes());
    let mut count=0u32;
    for ty in 0..ny{for tx in 0..nx{
        let (x,y)=(tx*TILE_SIDE,ty*TILE_SIDE);
        let (tw,th)=((w-x).min(TILE_SIDE),(h-y).min(TILE_SIDE));
        let row=|r:u32|{let i=((y+r) as usize*w as usize+x as usize)*4;&p.data()[i..i+tw as usize*4]};
        if !(0..th).any(|r|row(r).iter().any(|&v|v!=0)){continue;}
        let mut enc=flate2::write::ZlibEncoder::new(Vec::new(),flate2::Compression::fast());
        for r in 0..th{enc.write_all(row(r)).ok()?;}
        let compressed=enc.finish().ok()?;
        let length=u32::try_from(compressed.len()).ok()?;
        if out.len().checked_add(8)?.checked_add(compressed.len())?>MAX_ENCODED/4*3{return None;}
        out.extend_from_slice(&(ty*nx+tx).to_le_bytes());out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&compressed);count+=1;
    }}
    if count==0{return None;}
    out[16..20].copy_from_slice(&count.to_le_bytes());
    let encoded=STANDARD.encode(out);
    (encoded.len()<=MAX_ENCODED).then(||format!("{TILE_PREFIX}{encoded}"))
}
// One strict decoder serves dense rendering and sparse transactions.
// The caller sees at most one decoded tile at a time. A failed visitor
// or invalid trailing record rejects the entire private transaction.
#[derive(Clone,Copy)]
struct TileRecord{
    x:u32,y:u32,w:u32,h:u32,start:usize,end:usize,
}
fn visit_tile_records(bytes:&[u8],mut visit:impl FnMut(TileRecord)->Result<(),&'static str>)->Result<(),&'static str>{
    let (w,h,n)=tile_header(bytes).ok_or("Invalid raster tile header")?;
    let nx=w.div_ceil(TILE_SIDE);let ny=h.div_ceil(TILE_SIDE);
    let mut pos=TILE_HEADER;let mut previous=None;
    for _ in 0..n{
        let index=read_u32(bytes,pos).ok_or("Missing raster tile index")?;
        let len=read_u32(bytes,pos.checked_add(4).ok_or("Raster tile offset overflow")?).ok_or("Missing raster tile length")? as usize;
        pos=pos.checked_add(8).ok_or("Raster tile offset overflow")?;
        if index>=nx*ny||previous.is_some_and(|v|index<=v)||len==0||len>128*1024{return Err("Invalid raster tile record");}
        let end=pos.checked_add(len).ok_or("Raster tile length overflow")?;
        bytes.get(pos..end).ok_or("Truncated raster tile")?;
        let (x,y)=((index%nx)*TILE_SIDE,(index/nx)*TILE_SIDE);
        visit(TileRecord{x,y,w:(w-x).min(TILE_SIDE),h:(h-y).min(TILE_SIDE),start:pos,end})?;
        pos=end;previous=Some(index);
    }
    if pos!=bytes.len(){return Err("Trailing raster tile data");}
    Ok(())
}
fn decode_tile_record(bytes:&[u8],record:TileRecord)->Result<Pixmap,&'static str>{
    use flate2::{Decompress,FlushDecompress,Status};
    let compressed=bytes.get(record.start..record.end).ok_or("Truncated raster tile")?;
    let expected=(record.w*record.h*4) as usize;
    let mut decoder=Decompress::new(true);
    let mut raw=Vec::new();
    raw.try_reserve_exact(expected+1).map_err(|_|"Could not allocate raster tile")?;
    raw.resize(expected+1,0);
    let status=decoder.decompress(compressed,&mut raw,FlushDecompress::Finish).map_err(|_|"Invalid raster tile compression")?;
    if status!=Status::StreamEnd||decoder.total_out()!=expected as u64||decoder.total_in()!=compressed.len() as u64{return Err("Invalid raster tile stream length");}
    raw.truncate(expected);
    if raw.chunks_exact(4).any(|p|p[..3].iter().any(|&v|v>p[3])){return Err("Invalid premultiplied raster tile");}
    let size=IntSize::from_wh(record.w,record.h).ok_or("Invalid raster tile dimensions")?;
    Pixmap::from_vec(raw,size).ok_or("Invalid raster tile payload")
}
fn visit_decoded_tiles(bytes:&[u8],mut visit:impl FnMut((u32,u32),Pixmap)->Result<(),&'static str>)->Result<(),&'static str>{
    visit_tile_records(bytes,|record|{
        let tile=decode_tile_record(bytes,record)?;
        visit((record.x,record.y),tile)
    })
}
fn decode_tiles(bytes:&[u8])->Option<Pixmap>{
    let (w,h,_)=tile_header(bytes)?;
    let mut out=Pixmap::new(w,h)?;
    visit_decoded_tiles(bytes,|(x,y),tile|{
        let tw=tile.width() as usize;
        for (r,row) in tile.data().chunks_exact(tw*4).enumerate(){
            let dst=((y as usize+r)*w as usize+x as usize)*4;
            out.data_mut()[dst..dst+tw*4].copy_from_slice(row);
        }
        Ok(())
    }).ok()?;
    Some(out)
}

fn is_tiled(s:&Stroke)->bool{
    s.brush_texture_id.as_deref().is_some_and(|id|id.starts_with(TILE_PREFIX))
}
/// Store only nontransparent pixels' bounding rectangle. Four editable corners
/// give the patch normal translation/scale/rotation behavior without changing
/// old strokes or requiring external files.
pub fn from_pixmap(p:&Pixmap,origin:(u32,u32))->Option<Stroke> {
    from_pixmap_impl(p,origin,false)
}
pub(crate) fn from_pixmap_tiled(p:&Pixmap,origin:(u32,u32))->Option<Stroke>{
    from_pixmap_impl(p,origin,true)
}
fn from_pixmap_impl(p:&Pixmap,origin:(u32,u32),tiled:bool)->Option<Stroke>{
    let (w,h)=(p.width(),p.height());
    let (mut x0,mut y0,mut x1,mut y1)=(w,h,0,0);
    for (i,px) in p.data().chunks_exact(4).enumerate() {
        if px[3]==0 {continue;}
        let x=(i%w as usize) as u32;
        let y=(i/w as usize) as u32;
        x0=x0.min(x); y0=y0.min(y); x1=x1.max(x+1); y1=y1.max(y+1);
    }
    if x0>=x1 || y0>=y1 {return None;}
    let (cw,ch)=(x1-x0,y1-y0);
    if u64::from(cw)*u64::from(ch)>MAX_PIXELS{return None;}
    let mut data=Vec::new();data.try_reserve_exact(cw as usize*ch as usize*4).ok()?;
    for y in y0..y1 {
        let start=(y as usize*w as usize+x0 as usize)*4;
        data.extend_from_slice(&p.data()[start..start+cw as usize*4]);
    }
    let crop=Pixmap::from_vec(data,IntSize::from_wh(cw,ch)?)?;
    let id=if let Some(id)=tiled.then(||encode_tiles(&crop)).flatten(){id}else{
        let png=STANDARD.encode(crop.encode_png().ok()?);
        if png.len()>MAX_ENCODED{return None;}
        format!("{PREFIX}{png}")
    };
    let (x,y)=(origin.0.checked_add(x0)? as f32,origin.1.checked_add(y0)? as f32);
    let (r,b)=(x+cw as f32,y+ch as f32);
    let points=[(x,y),(r,y),(r,b),(x,b)].into_iter().map(|(x,y)|StrokePoint{pen:None,x,y,pressure:1.}).collect();
    Some(Stroke{points,color:[0,0,0,0],fill_color:None,base_width:1.,
        is_vector:false,brush_preset:KritaBrushPreset::GPenInk,opacity:1.,
        brush_texture_id:Some(id),tip_shape:BrushTipShape::Round})
}

pub fn render(p:&mut Pixmap,s:&Stroke,ts:Transform) {
    let Some(img)=decode(s) else {return;};
    render_decoded(p,s,ts,&img);
}
fn render_decoded(p:&mut Pixmap,s:&Stroke,ts:Transform,img:&Pixmap){
    let [a,b,_,d,..]=s.points.as_slice() else {return;};
    let w=img.width() as f32; let h=img.height() as f32;
    let transform=Transform::from_row((b.x-a.x)/w,(b.y-a.y)/w,(d.x-a.x)/h,(d.y-a.y)/h,a.x,a.y).post_concat(ts);
    let paint=PixmapPaint{opacity:s.opacity.clamp(0.,1.),quality:FilterQuality::Bilinear,..Default::default()};
    p.draw_pixmap(0,0,img.as_ref(),&paint,transform,None);
}

/// Transactional replacement of the composite of raster-only strokes.
/// Deliberately reject vector content and transformed/off-canvas patches
/// rather than flattening editable or hidden artwork without permission.
/// None means unchanged; Some(empty) means a successful transparent frame.
pub(crate) fn clear_composited_selection(strokes:&[Stroke],w:u32,h:u32,
    mask:&crate::pixel_selection::PixelSelection)->Result<Option<Vec<Stroke>>,String>{
    if strokes.is_empty()||mask.count()==0{return Ok(None);}
    let pixels=u64::from(w)*u64::from(h);
    // Prefer sparse clear on large canvases; retain the old dense path
    // for eligible canvases whose artwork exceeds the sparse tile budget.
    if pixels>DISPLACE_PIXELS{
        match clear_sparse_selection(strokes,w,h,mask){
            Ok(result)=>return Ok(result),
            Err(e) if pixels>MAX_PIXELS=>return Err(e),
            Err(_)=>{}
        }
    }
    let mut dense=replacement_baseline(strokes,w,h)?;
    let mut tiled=crate::raster_tiles::RgbaTiles::from_pixmap(&dense)?;
    tiled.acknowledge();
    let mut changed=false;
    for (i,p) in dense.data().chunks_exact(4).enumerate(){
        if p[3]>0&&mask.contains((i%w as usize) as u32,(i/w as usize) as u32){
            changed|=tiled.replace(i,[0;4])?;
        }
    }
    if !changed{return Ok(None);}
    tiled.sync_pending(&mut dense)?;
    Ok(Some(encode_replacement(&dense)?))
}

fn clear_sparse_selection(strokes:&[Stroke],w:u32,h:u32,mask:&SelectionMask)->Result<Option<Vec<Stroke>>,String>{
    let mut image=sparse_replacement_baseline(strokes,w,h)?;
    let snapshot=image.clone();
    let mut changed=false;
    snapshot.visit_nonempty_tiles(|(ox,oy),tile|{
        for (i,px) in tile.data().chunks_exact(4).enumerate(){
            let x=ox+(i%tile.width() as usize) as u32;
            let y=oy+(i/tile.width() as usize) as u32;
            if px[3]>0&&mask.contains(x,y){changed|=image.replace(y as usize*w as usize+x as usize,[0;4])?;}
        }
        Ok(())
    })?;
    if changed{Ok(Some(encode_sparse_replacement(&image)?))}else{Ok(None)}
}

// Bounded export-only group compositor. Keep compressed tiled sources
// indexed by record, rather than retaining their dense decoded images.
// Bands use integer translation only; unsupported geometry falls back.
const GROUP_BAND_HEIGHT:u32=256;
const GROUP_ENCODED_LIMIT:usize=32*1024*1024;
const GROUP_DECODE_WORK:u64=128*1024*1024;
enum GroupSource{
    Tiled{bytes:Vec<u8>,records:Vec<TileRecord>},
    Png(Pixmap),
}
struct GroupPatch{
    x:u32,y:u32,w:u32,h:u32,opacity:f32,source:GroupSource,
}
pub(crate) struct BandedRasterGroup{
    w:u32,h:u32,patches:Vec<GroupPatch>,
}
impl BandedRasterGroup{
    pub(crate) fn prepare(strokes:&[Stroke],w:u32,h:u32)->Option<Self>{
        if w==0||h==0||w>8192||h>8192||strokes.len()>2048{return None;}
        let mut patches=Vec::new();patches.try_reserve_exact(strokes.len()).ok()?;
        let (mut encoded,mut png_cells,mut work,mut record_count)=(0usize,0u64,0u64,0usize);
        for s in strokes{
            let (x,y,sw,sh)=replacement_geometry(s,w,h).ok()?;
            if replacement_patch_dimensions(s)!=Some((sw,sh)){return None;}
            let id=s.brush_texture_id.as_deref()?;
            encoded=encoded.checked_add(id.len())?;
            if encoded>GROUP_ENCODED_LIMIT{return None;}
            let source=if let Some(data)=id.strip_prefix(TILE_PREFIX){
                let bytes=STANDARD.decode(data).ok()?;
                let (_,_,n)=tile_header(&bytes)?;
                record_count=record_count.checked_add(n as usize)?;
                if record_count>16384{return None;}
                let mut records=Vec::new();records.try_reserve_exact(n as usize).ok()?;
                visit_tile_records(&bytes,|r|{
                    // A source tile can intersect at most two bands.
                    let first=(y+r.y)/GROUP_BAND_HEIGHT;
                    let last=(y+r.y+r.h-1)/GROUP_BAND_HEIGHT;
                    work=work.saturating_add(u64::from(r.w)*u64::from(r.h)*u64::from(last-first+1));
                    if work>GROUP_DECODE_WORK{return Err("Banded group decode budget exceeded");}
                    records.push(r);Ok(())
                }).ok()?;
                GroupSource::Tiled{bytes,records}
            }else{
                png_cells=png_cells.checked_add(u64::from(sw)*u64::from(sh))?;
                if png_cells>4*1024*1024{return None;}
                let img=decode(s)?;
                if (img.width(),img.height())!=(sw,sh){return None;}
                GroupSource::Png(img)
            };
            patches.push(GroupPatch{x,y,w:sw,h:sh,opacity:s.opacity,source});
        }
        Some(Self{w,h,patches})
    }
    // Validate even offscreen compressed records once before permitting
    // cropped previews. Otherwise a malformed late tile could make the
    // editor show a partial patch that the full renderer rejects.
    pub(crate) fn validate_preview_source(&self)->Result<(),&'static str>{
        for patch in &self.patches{
            if let GroupSource::Tiled{bytes,records}=&patch.source{
                for &record in records{decode_tile_record(bytes,record)?;}
            }
        }
        Ok(())
    }
    fn render_region(&self,bounds:DirtyBounds,work:&mut u64)->Result<Pixmap,&'static str>{
        let (l,t,r,b)=bounds;
        if l>=r||t>=b||r>self.w||b>self.h{return Err("Invalid group preview region");}
        let mut out=Pixmap::new(r-l,b-t).ok_or("Could not allocate group preview region")?;
        self.draw_region(&mut out,bounds,work,GROUP_DECODE_WORK)?;
        Ok(out)
    }
    fn draw_region(&self,out:&mut Pixmap,bounds:DirtyBounds,work:&mut u64,limit:u64)->Result<(),&'static str>{
        let (l,t,r,b)=bounds;
        if l>=r||t>=b||r>self.w||b>self.h||(out.width(),out.height())!=(r-l,b-t){return Err("Invalid group destination region");}
        for patch in &self.patches{
            if !rects_intersect(bounds,(patch.x,patch.y,patch.x+patch.w,patch.y+patch.h)){continue;}
            let paint=PixmapPaint{opacity:patch.opacity,quality:FilterQuality::Bilinear,..Default::default()};
            match &patch.source{
                GroupSource::Png(img)=>{
                    let cells=u64::from(r.min(patch.x+patch.w)-l.max(patch.x))*u64::from(b.min(patch.y+patch.h)-t.max(patch.y));
                    *work=work.saturating_add(cells);
                    if *work>limit{return Err("Regional replay exceeds work budget");}
                    out.draw_pixmap(0,0,img.as_ref(),&paint,Transform::from_translate(patch.x as f32-l as f32,patch.y as f32-t as f32),None);
                }
                GroupSource::Tiled{bytes,records}=>{
                    for &record in records{
                        let (x,y)=(patch.x+record.x,patch.y+record.y);
                        if y>=b{break;}
                        if !rects_intersect(bounds,(x,y,x+record.w,y+record.h)){continue;}
                        *work=work.saturating_add(u64::from(record.w)*u64::from(record.h));
                        if *work>limit{return Err("Regional replay exceeds work budget");}
                        let tile=decode_tile_record(bytes,record)?;
                        out.draw_pixmap(0,0,tile.as_ref(),&paint,Transform::from_translate(x as f32-l as f32,y as f32-t as f32),None);
                    }
                }
            }
        }
        Ok(())
    }
    // Render a snapped viewport once and split its bounded image into
    // disjoint cores with neighboring samples. No full-canvas allocation.
    pub(crate) fn viewport_chunks(&self,core:DirtyBounds,budget:u64)->Result<LargeRasterPreviewUpdate,String>{
        self.viewport_update(core,&[],budget)
    }
    /// For unchanged, validated history, retain exact core/apron layouts.
    /// Compose only newly exposed cores; account for all visible textures
    /// before preparing any pixel data, including retained chunks.
    pub(crate) fn viewport_update(&self,core:DirtyBounds,old:&[PreviewChunkLayout],budget:u64)
        ->Result<LargeRasterPreviewUpdate,String>{
        let (l,t,r,b)=core;
        if l>=r||t>=b||r>self.w||b>self.h||l%PREVIEW_CORE!=0||t%PREVIEW_CORE!=0||
            (r!=self.w&&r%PREVIEW_CORE!=0)||(b!=self.h&&b%PREVIEW_CORE!=0){
            return Err("Invalid snapped viewport".into());
        }
        let mut layouts=Vec::new();let mut bytes=0u64;
        for y in (t..b).step_by(PREVIEW_CORE as usize){for x in (l..r).step_by(PREVIEW_CORE as usize){
            let (right,bottom)=((x+PREVIEW_CORE).min(r),(y+PREVIEW_CORE).min(b));
            let sample=(x.saturating_sub(1),y.saturating_sub(1),(right+1).min(self.w),(bottom+1).min(self.h));
            bytes=bytes.saturating_add(u64::from(sample.2-sample.0)*u64::from(sample.3-sample.1)*4);
            if bytes>budget.min(LARGE_PREVIEW_LAYER_BYTES)||layouts.len()>=256{return Err("Viewport exceeds texture budget".into());}
            layouts.push(((x,y,right,bottom),sample));
        }}
        let removed=old.iter().filter(|layout|!layouts.contains(layout)).map(|layout|layout.0).collect();
        let missing:Vec<_>=layouts.into_iter().filter(|layout|!old.contains(layout)).collect();
        // Coalesce horizontal runs and then identical adjacent runs
        // vertically. A one-column pan becomes a single narrow strip;
        // diagonal pans do not unnecessarily replay the retained rectangle.
        let mut runs:Vec<DirtyBounds>=Vec::new();
        for &(c,_) in &missing{
            if let Some(last)=runs.last_mut(){
                if last.1==c.1&&last.3==c.3&&last.2==c.0{last.2=c.2;continue;}
            }
            runs.push(c);
        }
        let mut regions:Vec<DirtyBounds>=Vec::new();
        for run in runs{
            if let Some(prior)=regions.iter_mut().find(|p|p.0==run.0&&p.2==run.2&&p.3==run.1){
                prior.3=run.3;
            }else{regions.push(run);}
        }
        let mut chunks=Vec::with_capacity(missing.len());
        let mut work=0u64;
        for (a,c,b,e) in regions{
            let region=(a.saturating_sub(1),c.saturating_sub(1),(b+1).min(self.w),(e+1).min(self.h));
            let pix=self.render_region(region,&mut work)?;
            for &(core,sample) in &missing{
                if core.0<a||core.1<c||core.2>b||core.3>e{continue;}
                let image=pixmap_region_image(&pix,(sample.0-region.0,sample.1-region.1,sample.2-region.0,sample.3-region.1));
                chunks.push(LargeRasterPreviewChunk{core,sample,image});
            }
        }
        if chunks.len()!=missing.len(){return Err("Incomplete viewport update".into());}
        // Preserve row-major order regardless of rectangle coalescing.
        chunks.sort_by_key(|c|(c.core.1,c.core.0));
        Ok(LargeRasterPreviewUpdate{chunks,removed,bytes})
    }
    /// Compose at native resolution in bounded strips, then area-average
    /// premultiplied pixels. Never downsample the individual strokes:
    /// overlapping translucent marks must first resolve their group alpha.
    pub(crate) fn overview(&self,size:[u32;2])->Result<egui::ColorImage,String>{
        let [ow,oh]=size;
        if ow==0||oh==0||ow>self.w||oh>self.h||ow>2048||oh>2048||
            u64::from(ow)*u64::from(oh)*4>LARGE_PREVIEW_LAYER_BYTES||
            self.w.div_ceil(ow)>32||self.h.div_ceil(oh)>32{
            return Err("Invalid overview dimensions".into());
        }
        let mut output=Pixmap::new(ow,oh).ok_or("Could not allocate overview")?;
        // Integer partition of the complete source, including odd edges.
        // Each destination cell owns a nonempty rectangle; no dropped
        // final rows or columns and no transparent padding at the edges.
        let rows=(GROUP_BAND_HEIGHT/self.h.div_ceil(oh)).max(1);
        let mut work=0;
        for y in (0..oh).step_by(rows as usize){
            let end=(y+rows).min(oh);
            let top=y*self.h/oh;
            let bottom=end*self.h/oh;
            let strip=self.render_region((0,top,self.w,bottom),&mut work)?;
            for dy in y..end{
                let a=dy*self.h/oh-top;
                let b=(dy+1)*self.h/oh-top;
                for dx in 0..ow{
                    let l=dx*self.w/ow;
                    let r=(dx+1)*self.w/ow;
                    let count=(r-l)*(b-a);
                    let mut sum=[0u32;4];
                    for sy in a..b{
                        let start=((sy*self.w+l)*4) as usize;
                        let stop=((sy*self.w+r)*4) as usize;
                        for p in strip.data()[start..stop].chunks_exact(4){
                            for c in 0..4{sum[c]+=u32::from(p[c]);}
                        }
                    }
                    let i=((dy*ow+dx)*4) as usize;
                    for (channel,value) in output.data_mut()[i..i+4].iter_mut().zip(sum){
                        *channel=((value+count/2)/count) as u8;
                    }
                }
            }
        }
        Ok(pixmap_region_image(&output,(0,0,ow,oh)))
    }

    /// Failure may leave a partially composed destination. The caller
    /// must discard that entire frame and restart using the legacy path.
    pub(crate) fn composite(&self,dst:&mut Pixmap,opacity:f32)->Result<(),&'static str>{
        if (dst.width(),dst.height())!=(self.w,self.h)||!opacity.is_finite()||!(0.0..=1.0).contains(&opacity){
            return Err("Invalid banded group destination");
        }
        let mut band=Pixmap::new(self.w,self.h.min(GROUP_BAND_HEIGHT)).ok_or("Could not allocate group band")?;
        let group_paint=PixmapPaint{opacity,..Default::default()};
        for y in (0..self.h).step_by(GROUP_BAND_HEIGHT as usize){
            let bottom=(y+GROUP_BAND_HEIGHT).min(self.h);
            band.data_mut().fill(0);
            let mut touched=false;
            for patch in &self.patches{
                if patch.y>=bottom||patch.y+patch.h<=y{continue;}
                let paint=PixmapPaint{opacity:patch.opacity,quality:FilterQuality::Bilinear,..Default::default()};
                match &patch.source{
                    GroupSource::Png(img)=>{
                        band.draw_pixmap(0,0,img.as_ref(),&paint,Transform::from_translate(patch.x as f32,patch.y as f32-y as f32),None);
                        touched=true;
                    }
                    GroupSource::Tiled{bytes,records}=>{
                        // Records are row-major; decode only those intersecting
                        // the band, preserving patch history order.
                        for &record in records{
                            let top=patch.y+record.y;
                            if top>=bottom{break;}
                            if top+record.h<=y{continue;}
                            let tile=decode_tile_record(bytes,record)?;
                            band.draw_pixmap(0,0,tile.as_ref(),&paint,Transform::from_translate((patch.x+record.x) as f32,top as f32-y as f32),None);
                            touched=true;
                        }
                    }
                }
            }
            if touched{
                dst.draw_pixmap(0,y as i32,band.as_ref(),&group_paint,Transform::identity(),None);
            }
        }
        Ok(())
    }
}

// Read-only dense reference strips. Reuse the validated compressed group
// index; never allocate a full RGBA canvas. Aggregate budgets apply across
// every layer and across both selection passes, not per band.
const REFERENCE_RENDER_WORK:u64=256*1024*1024;
// A vector crossing an internal clip edge can change tiny-skia's AA
// coverage, even pixels several rows from the edge. Expand the composed
// strip to contain each intersecting vector's full conservative bounds.
// This cap is independent of the caller's <=258 returned-row limit.
const REFERENCE_EXPANDED_ROWS:u32=512;
// Keep raster runs and vector objects in the authored order. Group
// opacity is applied only after the complete mixed sequence is drawn.
enum ReferenceRun{
    Raster(BandedRasterGroup),
    Vector{stroke:Stroke,bounds:DirtyBounds,geometry_work:u64},
}
struct ReferenceGroup{media:Vec<crate::exporter::ReferenceMedia>,runs:Vec<ReferenceRun>,texts:Vec<crate::exporter::ReferenceText>,opacity:f32,background:Option<[u8;4]>}

/// Restrict the regional path to ordinary editable vector strokes with
/// finite bounded geometry and no external/custom brush dependency.
/// Include the actual smoothed centerline in the conservative bounds.
fn prepare_reference_vector(s:&Stroke,w:u32,h:u32)->Result<ReferenceRun,String>{
    if !s.is_vector||s.brush_texture_id.is_some()||s.points.is_empty()||s.points.len()>5000||
        !s.opacity.is_finite()||!(0.0..=1.0).contains(&s.opacity)||
        !s.base_width.is_finite()||s.base_width<=0.||s.base_width>1024.||
        s.points.iter().any(|p|!p.x.is_finite()||!p.y.is_finite()||!p.pressure.is_finite()||
            p.x.abs()>32768.||p.y.abs()>32768.){
        return Err("Unsupported or oversized vector reference".into());
    }
    let path=crate::vector_path::vector_centerline(s);
    let (mut l,mut t,mut r,mut b)=(f32::INFINITY,f32::INFINITY,f32::NEG_INFINITY,f32::NEG_INFINITY);
    for (x,y) in s.points.iter().map(|p|(p.x,p.y)).chain(path.iter().copied()){
        if !x.is_finite()||!y.is_finite(){return Err("Invalid reference vector path".into());}
        l=l.min(x);t=t.min(y);r=r.max(x);b=b.max(y);
    }
    // Round joins, square caps, fill and antialias footprint.
    let pad=s.base_width*2.+4.;
    let bounds=((l-pad).floor().clamp(0.,w as f32) as u32,
        (t-pad).floor().clamp(0.,h as f32) as u32,
        (r+pad).ceil().clamp(0.,w as f32) as u32,
        (b+pad).ceil().clamp(0.,h as f32) as u32);
    Ok(ReferenceRun::Vector{stroke:s.clone(),bounds,
        geometry_work:(s.points.len() as u64).saturating_mul(24).saturating_add(path.len() as u64)})
}
pub(crate) struct BandedColorReference{
    w:u32,h:u32,background:Option<[u8;4]>,layers:Vec<ReferenceGroup>,work:u64,
}
impl BandedColorReference{
    #[cfg(test)]
    pub(crate) fn prepare<'a>(layers:impl IntoIterator<Item=(&'a [Stroke],f32,Option<[u8;4]>)>,
        w:u32,h:u32,background:Option<[u8;4]>)->Result<Self,String>{
        Self::prepare_content(layers.into_iter().map(|(s,o,b)|(&[] as &[MediaItem],s,&[] as &[TextItem],o,b,LayerEffectPreset::None)),w,h,background)
    }
    pub(crate) fn prepare_content<'a>(layers:impl IntoIterator<Item=(&'a [MediaItem],&'a [Stroke],&'a [TextItem],f32,Option<[u8;4]>,LayerEffectPreset)>,
        w:u32,h:u32,background:Option<[u8;4]>)->Result<Self,String>{
        if w==0||h==0||w>8192||h>8192{return Err("Invalid banded reference dimensions".into());}
        let mut result=Self{w,h,background,layers:Vec::new(),work:0};
        let (mut count,mut encoded,mut records,mut png_cells,mut validation)=(0usize,0usize,0usize,0u64,0u64);
        let mut vector_points=0usize;
        let (mut text_count,mut text_bytes,mut glyph_budget)=(0usize,0usize,4*1024*1024u64);
        let mut media_count=0usize;
        let mut media_budget=crate::exporter::ReferenceMediaBudget::default();
        for (media,strokes,texts,opacity,background,effect) in layers{
            if !opacity.is_finite()||!(0.0..=1.0).contains(&opacity){return Err("Invalid banded reference opacity".into());}
            if opacity==0.||(media.is_empty()&&strokes.is_empty()&&texts.is_empty()&&background.is_none()){continue;}
            media_count=media_count.saturating_add(media.len());
            if media_count>32{return Err("Reference media count budget exceeded".into());}
            text_count=text_count.saturating_add(texts.len());
            for item in texts{text_bytes=text_bytes.saturating_add(item.content.len());}
            if text_count>128||text_bytes>32768{return Err("Reference text source budget exceeded".into());}
            count=count.saturating_add(strokes.len());
            for s in strokes{encoded=encoded.saturating_add(s.brush_texture_id.as_ref().map_or(0,|id|id.len()));}
            if count>2048||encoded>GROUP_ENCODED_LIMIT||result.layers.len()>=32{return Err("Banded reference source budget exceeded".into());}
            let mut runs=Vec::new();
            let mut i=0;
            while i<strokes.len(){
                if strokes[i].is_vector{
                    vector_points=vector_points.saturating_add(strokes[i].points.len());
                    if vector_points>50000{return Err("Reference vector point budget exceeded".into());}
                    // The full exporter transforms stroke/fill colors,
                    // not the embedded raster pixel payload.
                    let mut run=prepare_reference_vector(&strokes[i],w,h)?;
                    if let ReferenceRun::Vector{stroke,..}=&mut run{
                        stroke.color=effect.apply_rgba(stroke.color);
                        stroke.fill_color=stroke.fill_color.map(|c|effect.apply_rgba(c));
                    }
                    runs.push(run);
                    i+=1;
                    continue;
                }
                let start=i;
                while i<strokes.len()&&!strokes[i].is_vector{i+=1;}
                let group=BandedRasterGroup::prepare(&strokes[start..i],w,h).ok_or("Unsupported or oversized banded raster reference")?;
                for patch in &group.patches{
                    match &patch.source{
                        GroupSource::Png(img)=>png_cells=png_cells.saturating_add(u64::from(img.width())*u64::from(img.height())),
                        GroupSource::Tiled{records:rs,..}=>{
                            records=records.saturating_add(rs.len());
                            for rec in rs{validation=validation.saturating_add(u64::from(rec.w)*u64::from(rec.h));}
                        }
                    }
                }
                if records>16384||png_cells>4*1024*1024||validation>GROUP_DECODE_WORK{return Err("Banded reference index budget exceeded".into());}
                group.validate_preview_source()?;
                runs.push(ReferenceRun::Raster(group));
            }
            let mut prepared_texts=Vec::new();
            for item in texts{
                let mut item=item.clone();item.color=effect.apply_rgba(item.color);
                prepared_texts.push(crate::exporter::ReferenceText::prepare(&item,&mut glyph_budget)?);
            }
            let mut prepared_media=Vec::new();
            for item in media{prepared_media.push(crate::exporter::ReferenceMedia::prepare(item,effect,&mut media_budget)?);}
            result.layers.push(ReferenceGroup{media:prepared_media,runs,texts:prepared_texts,opacity,background});
        }
        Ok(result)
    }
    fn reference_render_span(&self,top:u32,bottom:u32)->Result<(u32,u32),String>{
        let (mut a,mut b)=(top,bottom);
        // Expansion can encounter another vector in another layer. Reach
        // a fixed point before drawing anything so every intersecting
        // vector is clipped only by the true document edge.
        loop{
            let before=(a,b);
            for layer in &self.layers{
                for run in &layer.runs{
                    let ReferenceRun::Vector{bounds,..}=run else{continue;};
                    if bounds.0>=bounds.2||bounds.1>=bounds.3||bounds.1>=b||bounds.3<=a{continue;}
                    if bounds.1<a{
                        a=(bounds.1/GROUP_BAND_HEIGHT)*GROUP_BAND_HEIGHT;
                    }
                    b=b.max(bounds.3);
                    if b-a>REFERENCE_EXPANDED_ROWS{
                        return Err("Vector reference exceeds clip-safe strip height".into());
                    }
                }
            }
            if before==(a,b){return Ok((a,b));}
        }
    }
    // A valid 258-row padded request can cross two 256-row boundaries.
    // Its aligned expanded span may be 513 rows even for a short vector.
    // Subdivide only the requested output, never the vector geometry.
    // Preflight every span before allocating pixels or charging work.
    fn reference_render_plan(&self,top:u32,bottom:u32)->Result<Vec<(u32,u32,u32,u32)>,String>{
        if top>=bottom||bottom>self.h||bottom-top>258{return Err("Invalid reference strip".into());}
        let mut pending=vec![(top,bottom)];
        let mut plan=Vec::new();
        while let Some((lo,hi))=pending.pop(){
            match self.reference_render_span(lo,hi){
                Ok((a,b))=>plan.push((lo,hi,a,b)),
                Err(e)=>{
                    if hi-lo<=1{return Err(e);}
                    // Prefer the midpoint to prevent pathological one-row
                    // splits. Push right first for row-major traversal.
                    let mid=lo+(hi-lo)/2;
                    pending.push((mid,hi));pending.push((lo,mid));
                }
            }
        }
        Ok(plan)
    }
    pub(crate) fn render_rows(&mut self,top:u32,bottom:u32)->Result<Pixmap,String>{
        let plan=self.reference_render_plan(top,bottom)?;
        if plan.len()==1&&plan[0]==(top,bottom,top,bottom){return self.compose_rows(top,bottom);}
        // Extra native rows are charged in addition to ordinary replay,
        // group and background costs, including any repeated coverage.
        let extra=plan.iter().fold(0u64,|n,&(lo,hi,a,b)|
            n.saturating_add(u64::from(self.w)*u64::from((b-a)-(hi-lo))));
        self.work=self.work.saturating_add(extra);
        if self.work>REFERENCE_RENDER_WORK{return Err("Expanded reference work budget exceeded".into());}
        let mut cropped=Pixmap::new(self.w,bottom-top).ok_or("Could not allocate cropped reference strip")?;
        let stride=self.w as usize*4;
        for (lo,hi,a,b) in plan{
            let composed=self.compose_rows(a,b)?;
            // Copy exact premultiplied bytes; no second source-over.
            cropped.data_mut()[(lo-top) as usize*stride..(hi-top) as usize*stride]
                .copy_from_slice(&composed.data()[(lo-a) as usize*stride..(hi-a) as usize*stride]);
        }
        Ok(cropped)
    }
    fn compose_rows(&mut self,top:u32,bottom:u32)->Result<Pixmap,String>{
        let bounds=(0,top,self.w,bottom);
        let mut out=Pixmap::new(self.w,bottom-top).ok_or("Could not allocate reference strip")?;
        if let Some(c)=self.background{out.fill(tiny_skia::Color::from_rgba8(c[0],c[1],c[2],c[3]));}
        let cells=u64::from(self.w)*u64::from(bottom-top);
        for layer in &self.layers{
            // Opaque layers draw directly, exactly as the full exporter.
            // Applying a second source-over to an opaque group could round
            // differently where earlier layers are already painted.
            let mut scratch=if layer.opacity<1.{Some(Pixmap::new(self.w,bottom-top).ok_or("Could not allocate reference group strip")?)}else{None};
            let dst=scratch.as_mut().unwrap_or(&mut out);
            if let Some(c)=layer.background{
                self.work=self.work.saturating_add(cells);
                if self.work>REFERENCE_RENDER_WORK{return Err("Banded reference work budget exceeded".into());}
                let rect=tiny_skia::Rect::from_xywh(0.,0.,self.w as f32,(bottom-top) as f32).ok_or("Invalid reference background")?;
                let mut paint=tiny_skia::Paint::default();
                paint.set_color_rgba8(c[0],c[1],c[2],c[3]);
                dst.fill_rect(rect,&paint,Transform::identity(),None);
            }
            // The exporter paints media before all editable strokes.
            for media in &layer.media{media.draw_rows(dst,top,&mut self.work,REFERENCE_RENDER_WORK)?;}
            for run in &layer.runs{
                match run{
                    ReferenceRun::Raster(group)=>group.draw_region(dst,bounds,&mut self.work,REFERENCE_RENDER_WORK)?,
                    ReferenceRun::Vector{stroke,bounds:rect,geometry_work}=>{
                        if rect.0>=rect.2||rect.1>=rect.3||!rects_intersect(bounds,*rect){continue;}
                        let area=u64::from(rect.2-rect.0)*u64::from(bottom.min(rect.3)-top.max(rect.1));
                        self.work=self.work.saturating_add(area).saturating_add(*geometry_work);
                        if self.work>REFERENCE_RENDER_WORK{return Err("Mixed reference replay budget exceeded".into());}
                        crate::exporter::draw_skia_stroke(dst,stroke,Transform::from_translate(0.,-(top as f32)));
                    }
                }
            }
            // Export order: background, strokes, then text. Glyph
            // blending is pixel-local, so no expanded vector span needed.
            for text in &layer.texts{text.draw_rows(dst,top,&mut self.work,REFERENCE_RENDER_WORK)?;}
            if let Some(group)=scratch{
                self.work=self.work.saturating_add(cells);
                if self.work>REFERENCE_RENDER_WORK{return Err("Banded reference work budget exceeded".into());}
                out.draw_pixmap(0,0,group.as_ref(),&PixmapPaint{opacity:layer.opacity,..Default::default()},Transform::identity(),None);
            }
        }
        Ok(out)
    }
}

fn replacement_geometry(s:&Stroke,w:u32,h:u32)->Result<(u32,u32,u32,u32),String>{
        if !is_patch(s)||s.is_vector||!s.opacity.is_finite()||!(0.0..=1.0).contains(&s.opacity){
            return Err("Replacement requires raster patches only".into());
        }
        let [a,b,c,d]=s.points.as_slice() else{return Err("Invalid raster corners".into());};
        // Exact, axis-aligned integer geometry only. No clipping away
        // off-canvas pixels or resampling a transformed object.
        if s.points.iter().any(|p|!p.x.is_finite()||!p.y.is_finite()||
            p.x.fract()!=0.||p.y.fract()!=0.||p.x<0.||p.y<0.||p.x>w as f32||p.y>h as f32)||
            a.x>=b.x||a.y>=d.y||a.y!=b.y||a.x!=d.x||c.x!=b.x||c.y!=d.y{
            return Err("Replacement requires untransformed, in-canvas raster patches".into());
        }
    Ok((a.x as u32,a.y as u32,(b.x-a.x) as u32,(d.y-a.y) as u32))
}

// Large logical canvas, sparse payload. This never creates a full-canvas
// Pixmap; each decoded patch and each tile replay are separately bounded.
const SPARSE_SIDE:u32=8192;
const SPARSE_REPLAY_WORK:u64=16*1024*1024;
fn sparse_replacement_baseline(strokes:&[Stroke],w:u32,h:u32)->Result<TileImage,String>{
    if w==0||h==0||w>SPARSE_SIDE||h>SPARSE_SIDE{return Err("Sparse replacement canvas exceeds 8192 side limit".into());}
    if strokes.len()>2048{return Err("Raster frame exceeds replacement history budget".into());}
    let mut image=TileImage::with_cell_budget(w,h,DISPLACE_PIXELS)?;
    append_sparse_patches(&mut image,strokes,&mut SparseReplayBudget::default())?;
    image.acknowledge();
    Ok(image)
}
#[derive(Clone,Copy,Default)]
struct SparseReplayBudget{
    replay:u64,decoded:u64,encoded:usize,
}
fn append_sparse_patches(image:&mut TileImage,strokes:&[Stroke],budget:&mut SparseReplayBudget)->Result<(),String>{
    let (w,h)=(image.width(),image.height());
    for s in strokes{
        let (x,y,sw,sh)=replacement_geometry(s,w,h)?;
        let pixels=u64::from(sw)*u64::from(sh);
        // Validate dimensions and cap aggregate encoded input before base64
        // allocation. Tiled patches charge actual decoded records rather
        // than their potentially mostly transparent bounding rectangle.
        if replacement_patch_dimensions(s)!=Some((sw,sh)){return Err("Invalid sparse patch dimensions".into());}
        let id=s.brush_texture_id.as_deref().ok_or("Missing raster payload")?;
        budget.encoded=budget.encoded.saturating_add(id.len());
        if budget.encoded>MAX_ENCODED{return Err("Sparse replacement exceeds encoded history budget".into());}
        if let Some(data)=id.strip_prefix(TILE_PREFIX){
            let bytes=STANDARD.decode(data).map_err(|_|"Invalid embedded tile base64")?;
            visit_decoded_tiles(&bytes,|(tx,ty),tile|{
                budget.decoded=budget.decoded.saturating_add(u64::from(tile.width())*u64::from(tile.height()));
                if budget.decoded>SPARSE_REPLAY_WORK{return Err("Sparse replacement exceeds patch decode budget");}
                if tile.data().chunks_exact(4).any(|p|p[3]!=0){
                    image.composite_aligned_patch(&tile,(x+tx,y+ty),s.opacity,&mut budget.replay,SPARSE_REPLAY_WORK)?;
                }
                Ok(())
            })?;
        }else{
            budget.decoded=budget.decoded.saturating_add(pixels);
            if pixels>DISPLACE_PIXELS||budget.decoded>SPARSE_REPLAY_WORK{
                return Err("Sparse replacement exceeds patch decode budget".into());
            }
            let img=decode(s).ok_or("Invalid embedded raster patch")?;
            if (img.width(),img.height())!=(sw,sh){return Err("Replacement requires original raster size".into());}
            image.composite_aligned_patch(&img,(x,y),s.opacity,&mut budget.replay,SPARSE_REPLAY_WORK)?;
        }
    }
    Ok(())
}

// Runtime-only group-opacity raster cache. History identity is held by
// the caller's existing FrameData snapshot; only exact prefix appends
// may use this path. Transactions share tile payloads until changed.
pub(crate) struct IncrementalRasterLayer{
    image:TileImage,
    budget:SparseReplayBudget,
    count:usize,
}
impl IncrementalRasterLayer{
    const MAX_HISTORY:usize=256;
    const MAX_HISTORY_BYTES:usize=4*1024*1024;
    fn accepts(strokes:&[Stroke])->bool{
        strokes.len()<=Self::MAX_HISTORY&&strokes.iter().all(is_patch)&&
            strokes.iter().fold(0usize,|n,s|n.saturating_add(s.brush_texture_id.as_ref().map_or(0,|id|id.len())))<=Self::MAX_HISTORY_BYTES
    }
    pub(crate) fn build(strokes:&[Stroke],w:u32,h:u32)->Result<Self,String>{
        if w==0||h==0||w>4096||h>4096||!Self::accepts(strokes){
            return Err("Raster layer preview exceeds bounds".into());
        }
        let mut image=TileImage::with_cell_budget(w,h,DISPLACE_PIXELS)?;
        let mut budget=SparseReplayBudget::default();
        append_sparse_patches(&mut image,strokes,&mut budget)?;
        image.acknowledge();
        Ok(Self{image,budget,count:strokes.len()})
    }
    // Caller verifies exact old prefix (not only count). Stage all dirty
    // color images before publishing the new cache or touching a texture.
    pub(crate) fn append(&mut self,strokes:&[Stroke])->Result<Vec<((usize,usize),egui::ColorImage)>,String>{
        if strokes.len()<self.count||!Self::accepts(strokes){
            return Err("Raster layer history changed or exceeds bounds".into());
        }
        let mut image=self.image.clone();
        let mut budget=self.budget;
        append_sparse_patches(&mut image,&strokes[self.count..],&mut budget)?;
        let mut updates=Vec::new();
        for (l,t,r,b) in image.pending_upload_regions(){
            let pix=image.region_pixmap((l,t,r,b))?;
            updates.push(((l as usize,t as usize),pixmap_region_image(&pix,(0,0,r-l,b-t))));
        }
        image.acknowledge();
        self.image=image;self.budget=budget;self.count=strokes.len();
        Ok(updates)
    }
    pub(crate) fn full_image(&self)->Result<egui::ColorImage,String>{
        // Allocate the final egui pixels once. Avoid a full premultiplied
        // Pixmap plus full straight RGBA staging array on initial preview.
        let (w,h)=(self.image.width() as usize,self.image.height() as usize);
        let count=w.checked_mul(h).ok_or("Layer preview size overflow")?;
        let mut pixels=Vec::new();
        pixels.try_reserve_exact(count).map_err(|_|"Could not allocate layer preview")?;
        pixels.resize(count,egui::Color32::TRANSPARENT);
        self.image.visit_nonempty_tiles(|(x,y),tile|{
            let tw=tile.width() as usize;
            for (row,source) in tile.pixels().chunks_exact(tw).enumerate(){
                let start=(y as usize+row)*w+x as usize;
                for (dst,px) in pixels[start..start+tw].iter_mut().zip(source){
                    let color=px.demultiply();
                    *dst=egui::Color32::from_rgba_unmultiplied(color.red(),color.green(),color.blue(),color.alpha());
                }
            }
            Ok(())
        })?;
        Ok(egui::ColorImage{size:[w,h],pixels})
    }
}

// Large editor previews have disjoint 256-pixel cores and a one-pixel
// sampling apron. Transparent neighboring cores are included where
// filtering would otherwise truncate a visible edge.
const PREVIEW_CORE:u32=256;
pub(crate) const LARGE_PREVIEW_LAYER_BYTES:u64=16*1024*1024;
pub(crate) struct LargeRasterPreviewChunk{
    pub(crate) core:(u32,u32,u32,u32),
    pub(crate) sample:(u32,u32,u32,u32),
    pub(crate) image:egui::ColorImage,
}
type PreviewChunkLayout=(DirtyBounds,DirtyBounds);
fn large_preview_plan(image:&TileImage,byte_budget:u64)->Result<(Vec<PreviewChunkLayout>,u64),String>{
    let (w,h)=(image.width(),image.height());
    let mut keys=std::collections::BTreeSet::new();
    image.visit_nonempty_tiles(|(ox,oy),tile|{
        let (tw,th)=(tile.width(),tile.height());
        let (mut l,mut t,mut r,mut b)=(tw,th,0u32,0u32);
        for (i,p) in tile.data().chunks_exact(4).enumerate(){
            if p[3]==0{continue;}
            let (x,y)=((i%tw as usize) as u32,(i/tw as usize) as u32);
            l=l.min(x);t=t.min(y);r=r.max(x+1);b=b.max(y+1);
        }
        if l>=r||t>=b{return Ok(());}
        // Expand nontransparent bounds for the bilinear footprint.
        let (l,t,r,b)=((ox+l).saturating_sub(1),(oy+t).saturating_sub(1),(ox+r+1).min(w),(oy+b+1).min(h));
        for cy in t/PREVIEW_CORE..=(b-1)/PREVIEW_CORE{
            for cx in l/PREVIEW_CORE..=(r-1)/PREVIEW_CORE{
                keys.insert((cx,cy));
                if keys.len()>256{return Err("Large preview exceeds chunk count budget".into());}
            }
        }
        Ok(())
    })?;
    let mut plan=Vec::new();
    let mut bytes=0u64;
    for (cx,cy) in keys{
        let (l,t)=(cx*PREVIEW_CORE,cy*PREVIEW_CORE);
        let (r,b)=((l+PREVIEW_CORE).min(w),(t+PREVIEW_CORE).min(h));
        let sample=(l.saturating_sub(1),t.saturating_sub(1),(r+1).min(w),(b+1).min(h));
        bytes=bytes.saturating_add(u64::from(sample.2-sample.0)*u64::from(sample.3-sample.1)*4);
        if bytes>byte_budget.min(LARGE_PREVIEW_LAYER_BYTES){return Err("Large preview exceeds texture budget".into());}
        plan.push(((l,t,r,b),sample));
    }
    Ok((plan,bytes))
}
fn preview_chunk(image:&TileImage,(core,sample):PreviewChunkLayout)->Result<LargeRasterPreviewChunk,String>{
    let pix=image.region_pixmap(sample)?;
    let color=pixmap_region_image(&pix,(0,0,pix.width(),pix.height()));
    Ok(LargeRasterPreviewChunk{core,sample,image:color})
}
fn rects_intersect(a:DirtyBounds,b:DirtyBounds)->bool{
    a.0<b.2&&b.0<a.2&&a.1<b.3&&b.1<a.3
}
pub(crate) struct LargeRasterPreviewUpdate{
    pub(crate) chunks:Vec<LargeRasterPreviewChunk>,
    pub(crate) removed:Vec<DirtyBounds>,
    pub(crate) bytes:u64,
}
// Shared by normal large-layer cache and replacement contact preview.
fn prepare_large_update(image:&TileImage,old_plan:&[PreviewChunkLayout],byte_budget:u64)
    ->Result<(Vec<PreviewChunkLayout>,LargeRasterPreviewUpdate),String>{
    let (plan,bytes)=large_preview_plan(image,byte_budget)?;
    let dirty=image.pending_rects();
    let old:std::collections::BTreeSet<_>=old_plan.iter().copied().collect();
    let next:std::collections::BTreeSet<_>=plan.iter().copied().collect();
    let removed=old.difference(&next).map(|(core,_)|*core).collect();
    let mut chunks=Vec::new();
    for &layout in &plan{
        if !old.contains(&layout)||dirty.iter().any(|&r|rects_intersect(layout.1,r)){
            chunks.push(preview_chunk(image,layout)?);
        }
    }
    Ok((plan,LargeRasterPreviewUpdate{chunks,removed,bytes}))
}
pub(crate) struct LargeRasterPreviewCache{
    image:TileImage,
    budget:SparseReplayBudget,
    count:usize,
    plan:Vec<PreviewChunkLayout>,
}
impl LargeRasterPreviewCache{
    pub(crate) fn build(strokes:&[Stroke],w:u32,h:u32,byte_budget:u64)->Result<(Self,LargeRasterPreviewUpdate),String>{
        if w==0||h==0||w>SPARSE_SIDE||h>SPARSE_SIDE||!IncrementalRasterLayer::accepts(strokes){
            return Err("Large preview exceeds canvas or history budget".into());
        }
        let mut image=TileImage::with_cell_budget(w,h,DISPLACE_PIXELS)?;
        let mut budget=SparseReplayBudget::default();
        append_sparse_patches(&mut image,strokes,&mut budget)?;
        let (plan,bytes)=large_preview_plan(&image,byte_budget)?;
        let chunks=plan.iter().copied().map(|layout|preview_chunk(&image,layout)).collect::<Result<Vec<_>,_>>()?;
        image.acknowledge();
        Ok((Self{image,budget,count:strokes.len(),plan},LargeRasterPreviewUpdate{chunks,removed:Vec::new(),bytes}))
    }
    // The editor verifies the exact old FrameData stroke prefix. The
    // candidate plane and replay counters remain private until all images
    // are ready. Only samples overlapping dirty tiles are rebuilt.
    pub(crate) fn append(&mut self,strokes:&[Stroke],byte_budget:u64)->Result<LargeRasterPreviewUpdate,String>{
        if strokes.len()<self.count||!IncrementalRasterLayer::accepts(strokes){
            return Err("Large preview history changed or exceeds bounds".into());
        }
        let mut image=self.image.clone();
        let mut budget=self.budget;
        append_sparse_patches(&mut image,&strokes[self.count..],&mut budget)?;
        let (plan,update)=prepare_large_update(&image,&self.plan,byte_budget)?;
        image.acknowledge();
        self.image=image;self.budget=budget;self.count=strokes.len();self.plan=plan;
        Ok(update)
    }
    #[cfg(test)]
    pub(crate) fn resident_bytes(&self)->u64{self.image.logical_payload_bytes()}
}
#[cfg(test)]
fn large_raster_preview_chunks(strokes:&[Stroke],w:u32,h:u32,byte_budget:u64)
    ->Result<Vec<LargeRasterPreviewChunk>,String>{
    LargeRasterPreviewCache::build(strokes,w,h,byte_budget).map(|(_,update)|update.chunks)
}

/// Bottom-to-top composition, sharing decode/replay limits across sources.
/// Translucent groups apply opacity once, not once per stroke.
pub(crate) fn sparse_reference_composite<'a>(layers:impl IntoIterator<Item=(&'a [Stroke],f32)>,
    w:u32,h:u32)->Result<TileImage,String>{
    if w==0||h==0||w>SPARSE_SIDE||h>SPARSE_SIDE{return Err("Sparse reference canvas exceeds 8192 side limit".into());}
    let mut image=TileImage::with_cell_budget(w,h,DISPLACE_PIXELS)?;
    let mut budget=SparseReplayBudget::default();
    let (mut count,mut layer_count)=(0usize,0usize);
    for (strokes,alpha) in layers{
        if !alpha.is_finite()||!(0.0..=1.0).contains(&alpha){return Err("Invalid reference opacity".into());}
        if alpha==0.||strokes.is_empty(){continue;}
        count=count.saturating_add(strokes.len());layer_count+=1;
        if count>2048||layer_count>32{return Err("Sparse reference exceeds layer or history budget".into());}
        if alpha==1.{
            append_sparse_patches(&mut image,strokes,&mut budget)?;
        }else{
            let mut group=TileImage::with_cell_budget(w,h,DISPLACE_PIXELS)?;
            append_sparse_patches(&mut group,strokes,&mut budget)?;
            group.visit_nonempty_tiles(|origin,tile|{
                image.composite_aligned_patch(tile,origin,alpha,&mut budget.replay,SPARSE_REPLAY_WORK)?;
                Ok(())
            })?;
        }
    }
    image.acknowledge();
    Ok(image)
}

pub(crate) fn smart_selection_from_sparse_reference(image:&TileImage,seed:(u32,u32),
    tolerance:u8,correct_composite:bool)->Result<SelectionMask,String>{
    let mut mask=SelectionMask::empty(image.width(),image.height()).ok_or("Could not allocate sparse selection")?;
    mask.select_sparse_smart_color(image,seed,tolerance,correct_composite)?;
    Ok(mask)
}
pub(crate) fn bucket_from_sparse_reference(image:TileImage,seed:(u32,u32),
    mask:Option<&SelectionMask>,color:[u8;4])->Result<Vec<Stroke>,String>{
    if color[3]==0{return Ok(Vec::new());}
    let (w,h)=(image.width(),image.height());
    let mut region=SelectionMask::empty(w,h).ok_or("Could not allocate sparse flood")?;
    region.select_sparse_connected_color(&image,seed,12)?;
    if let Some(mask)=mask{
        if !region.intersect_geometry(mask){return Err("Sparse fill selection dimensions differ".into());}
    }
    drop(image);
    sparse_paint_selection(&region,w,h,color)
}
pub(crate) fn sparse_paint_selection(region:&SelectionMask,w:u32,h:u32,color:[u8;4])->Result<Vec<Stroke>,String>{
    if color[3]==0||region.count()==0{return Ok(Vec::new());}
    let mut paint=TileImage::with_cell_budget(w,h,DISPLACE_PIXELS)?;
    region.visit_paint_pixels(color,|i,p|{paint.replace(i,p)?;Ok(())})?;
    encode_sparse_replacement(&paint)
}
#[cfg(test)]
fn sparse_smart_selection(strokes:&[Stroke],w:u32,h:u32,seed:(u32,u32),
    tolerance:u8)->Result<SelectionMask,String>{
    smart_selection_from_sparse_reference(&sparse_reference_composite([(strokes,1.)],w,h)?,seed,tolerance,true)
}
#[cfg(test)]
fn sparse_bucket_patches(strokes:&[Stroke],w:u32,h:u32,seed:(u32,u32),
    mask:Option<&SelectionMask>,color:[u8;4])->Result<Vec<Stroke>,String>{
    bucket_from_sparse_reference(sparse_reference_composite([(strokes,1.)],w,h)?,seed,mask,color)
}
fn replacement_patch_dimensions(s:&Stroke)->Option<(u32,u32)>{
    let id=s.brush_texture_id.as_deref()?;
    if let Some(data)=id.strip_prefix(TILE_PREFIX){
        if data.len()>MAX_ENCODED{return None;}
        let bytes=STANDARD.decode(data.get(..32)?).ok()?;
        let (w,h,_)=tile_header(&bytes)?;
        return Some((w,h));
    }
    let data=id.strip_prefix(PREFIX)?;
    if data.len()>MAX_ENCODED{return None;}
    let bytes=STANDARD.decode(data.get(..32)?).ok()?;
    if bytes.len()!=24||&bytes[..8]!=b"\x89PNG\r\n\x1a\n"||&bytes[12..16]!=b"IHDR"{return None;}
    Some((u32::from_be_bytes(bytes[16..20].try_into().ok()?),u32::from_be_bytes(bytes[20..24].try_into().ok()?)))
}
fn encode_sparse_replacement(image:&TileImage)->Result<Vec<Stroke>,String>{
    let mut result=Vec::new();
    image.visit_nonempty_tiles(|origin,tile|{
        if result.len()>=512{return Err("Sparse replacement exceeds output patch count".into());}
        let patch=from_pixmap_tiled(tile,origin).filter(is_tiled)
            .ok_or("Could not encode sparse replacement; original frame preserved")?;
        result.push(patch);
        Ok(())
    })?;
    Ok(result)
}

fn replacement_baseline(strokes:&[Stroke],w:u32,h:u32)->Result<Pixmap,String>{
    if w==0||h==0||u64::from(w)*u64::from(h)>MAX_PIXELS{
        return Err("Raster frame exceeds replacement pixel budget".into());
    }
    if strokes.len()>2048{return Err("Raster frame exceeds replacement history budget".into());}
    let mut dense=Pixmap::new(w,h).ok_or("Could not allocate raster replacement")?;
    let mut replay_pixels=0u64;
    for s in strokes{
        let (x,y,sw,sh)=replacement_geometry(s,w,h)?;
        let img=decode(s).ok_or("Invalid embedded raster patch")?;
        if (sw,sh)!=(img.width(),img.height()){return Err("Replacement requires original raster size".into());}
        let _=(x,y);
        replay_pixels=replay_pixels.saturating_add(u64::from(img.width())*u64::from(img.height()));
        if replay_pixels>MAX_PIXELS*4{return Err("Raster frame exceeds replacement replay budget".into());}
        render_decoded(&mut dense,s,Transform::identity(),&img);
    }
    Ok(dense)
}
fn encode_replacement(dense:&Pixmap)->Result<Vec<Stroke>,String>{
    if dense.data().chunks_exact(4).all(|p|p[3]==0){return Ok(Vec::new());}
    let patch=from_pixmap_tiled(dense,(0,0)).filter(is_tiled)
        .ok_or("Could not encode exact replacement; original frame preserved")?;
    Ok(vec![patch])
}

const DISPLACE_WORK:u64=8*1024*1024;
const DISPLACE_PIXELS:u64=4*1024*1024;
type SelectionMask=crate::pixel_selection::PixelSelection;
type TileImage=crate::raster_tiles::RgbaTiles;

// Sample the premultiplied field at pixel-center coordinates. With a
// selection, do not read any contributing neighbor outside that mask.
fn displaced_sample(image:&TileImage,x:f32,y:f32,mask:Option<&SelectionMask>)->Option<[f32;4]>{
    let (fx,fy)=(x-0.5,y-0.5);
    let (ix,iy)=(fx.floor() as i32,fy.floor() as i32);
    let (u,v)=(fx-ix as f32,fy-iy as f32);
    let mut rgba=[0.;4];
    for (dx,dy,weight) in [(0,0,(1.-u)*(1.-v)),(1,0,u*(1.-v)),(0,1,(1.-u)*v),(1,1,u*v)]{
        if weight<=0.{continue;}
        let (sx,sy)=(ix+dx,iy+dy);
        let inside=sx>=0&&sy>=0&&sx<image.width() as i32&&sy<image.height() as i32;
        if mask.is_some_and(|m|!inside||!m.contains(sx as u32,sy as u32)){return None;}
        if !inside{continue;}
        let pixel=image.pixel_xy(sx as u32,sy as u32)?;
        for k in 0..4{rgba[k]+=pixel[k] as f32*weight;}
    }
    Some(rgba)
}
// Backward advection with a radial falloff. Stage every write before
// applying any, so a dab never reads its own already-modified pixels.
type DabUpdates=Vec<(usize,[u8;4])>;
#[cfg(test)]
fn displace_dab(image:&mut TileImage,center:(f32,f32),delta:(f32,f32),radius:f32,strength:f32,
    mask:Option<&SelectionMask>,work:&mut u64)->Result<bool,String>{
    displace_dab_reuse(image,center,delta,radius,strength,mask,work,DISPLACE_WORK,&mut Vec::new())
}
fn displace_dab_reuse(image:&mut TileImage,center:(f32,f32),delta:(f32,f32),radius:f32,strength:f32,
    mask:Option<&SelectionMask>,work:&mut u64,limit:u64,updates:&mut DabUpdates)->Result<bool,String>{
    let (w,h)=(image.width(),image.height());
    let (cx,cy)=center;
    let l=(cx-radius).floor().clamp(0.,w as f32) as u32;
    let r=(cx+radius).ceil().clamp(0.,w as f32) as u32;
    let t=(cy-radius).floor().clamp(0.,h as f32) as u32;
    let b=(cy+radius).ceil().clamp(0.,h as f32) as u32;
    let count=u64::from(r-l)*u64::from(b-t);
    *work=work.saturating_add(count);
    if *work>limit{return Err("Displacement exceeds pixel work budget".into());}
    updates.clear();
    updates.try_reserve(count as usize).map_err(|_|"Could not allocate displacement dab")?;
    for y in t..b{for x in l..r{
        if mask.is_some_and(|m|!m.contains(x,y)){continue;}
        let (px,py)=(x as f32+0.5,y as f32+0.5);
        let distance=(px-cx).hypot(py-cy)/radius;
        if distance>=1.{continue;}
        let blend=(1.-distance)*strength;
        let i=y as usize*w as usize+x as usize;
        let old=image.pixel_xy(x,y).ok_or("Invalid displacement pixel")?;
        let Some(sample)=displaced_sample(image,px-delta.0,py-delta.1,mask) else{continue;};
        let mut value:[u8;4]=std::array::from_fn(|k|
            (old[k] as f32*(1.-blend)+sample[k]*blend).round().clamp(0.,255.) as u8);
        for k in 0..3{value[k]=value[k].min(value[3]);}
        if value!=old{updates.push((i,value));}
    }}
    let changed=!updates.is_empty();
    for &(i,p) in updates.iter(){image.replace(i,p)?;}
    Ok(changed)
}

/// Bounded, opt-in destructive smudge for raster-only frames. An entire
/// gesture is prepared off-document, then committed as a single bake.
pub(crate) fn displace_composited_strokes(strokes:&[Stroke],gestures:&[Stroke],w:u32,h:u32,
    mask:Option<&SelectionMask>,settings:crate::custom_brush::SmudgeSettings)->Result<Option<Vec<Stroke>>,String>{
    if gestures.len()>16{return Err("Too many symmetry gestures for displacement".into());}
    if strokes.is_empty(){return Ok(None);}
    let sparse=u64::from(w)*u64::from(h)>DISPLACE_PIXELS;
    let mut dense=if sparse{None}else{Some(replacement_baseline(strokes,w,h)?)};
    let mut image=if let Some(p)=dense.as_ref(){TileImage::from_pixmap(p)?}else{sparse_replacement_baseline(strokes,w,h)?};
    image.acknowledge();
    let mut work=0u64;
    let mut changed=false;
    let mut scratch=Vec::new();
    for stroke in gestures{
        changed|=apply_displacement_gesture(&mut image,stroke,mask,settings,0,&mut work,DISPLACE_WORK,&mut scratch)?;
    }
    if !changed{return Ok(None);}
    if let Some(p)=dense.as_mut(){
        image.sync_pending(p)?;
        Ok(Some(encode_replacement(p)?))
    }else{
        Ok(Some(encode_sparse_replacement(&image)?))
    }
}

// Shared by authoritative commit and live preview. A segment has no
// dependence on later points, so exact prefix extension can resume.
fn apply_displacement_gesture(image:&mut TileImage,stroke:&Stroke,mask:Option<&SelectionMask>,
    settings:crate::custom_brush::SmudgeSettings,start_segment:usize,work:&mut u64,limit:u64,scratch:&mut DabUpdates)->Result<bool,String>{
    let (w,h)=(image.width(),image.height());
    let mut changed=false;
        if stroke.is_vector||!stroke.base_width.is_finite()||!stroke.opacity.is_finite()||
            stroke.points.len()>20_000||stroke.points.iter().any(|p|!p.x.is_finite()||!p.y.is_finite()||
                !p.pressure.is_finite()||p.x<0.||p.y<0.||p.x>w as f32||p.y>h as f32){
            return Err("Invalid displacement gesture".into());
        }
        let radius=(stroke.base_width.abs()*0.5).clamp(1.,64.);
        let spacing=(radius*0.5).clamp(0.5,4.);
        let strength=(settings.pickup*settings.mix*stroke.opacity.clamp(0.,1.)).clamp(0.,1.);
        if strength<=0.{return Ok(false);}
        for pair in stroke.points.windows(2).skip(start_segment){
            let (a,b)=(&pair[0],&pair[1]);
            let (dx,dy)=(b.x-a.x,b.y-a.y);
            let dist=dx.hypot(dy);
            if dist<=0.0001{continue;}
            let steps=(dist/spacing).ceil() as u32;
            if steps>8192{return Err("Displacement segment exceeds sample budget".into());}
            let delta=(dx/steps as f32,dy/steps as f32);
            for j in 1..=steps{
                let f=j as f32/steps as f32;
                let pressure=if settings.pressure_pickup{(a.pressure+(b.pressure-a.pressure)*f).clamp(0.,1.)}else{1.};
                changed|=displace_dab_reuse(image,(a.x+dx*f,a.y+dy*f),delta,radius,strength*pressure,mask,work,limit,scratch)?;
            }
        }
    Ok(changed)
}

const LIVE_DISPLACE_PIXELS:u64=2*1024*1024;
const LIVE_DISPLACE_WORK:u64=1024*1024;
type DirtyBounds=(u32,u32,u32,u32);

#[derive(Default)]
pub(crate) struct DisplacementPreviewCache{
    entry:Option<DisplacementPreviewEntry>,
    large:Option<LargeDisplacementEntry>,
    blocked:bool,
}
struct DisplacementPreviewEntry{
    context:(usize,usize),history:Vec<Stroke>,gesture:Stroke,
    mask:Option<SelectionMask>,settings:crate::custom_brush::SmudgeSettings,
    image:TileImage,dense:Pixmap,work:u64,scratch:DabUpdates,
    texture:Option<egui::TextureHandle>,
    #[cfg(test)]
    reused_segments:usize,
}
#[derive(Clone)]
pub(crate) struct PreviewTextureChunk{
    pub(crate) core:DirtyBounds,
    pub(crate) sample:DirtyBounds,
    pub(crate) texture:egui::TextureHandle,
}
pub(crate) enum DisplacementDisplay{
    Dense(egui::TextureHandle),
    Chunks(Vec<PreviewTextureChunk>),
}
struct LargeDisplacementEntry{
    context:(usize,usize),history:Vec<Stroke>,gesture:Stroke,
    mask:Option<SelectionMask>,settings:crate::custom_brush::SmudgeSettings,
    image:TileImage,work:u64,scratch:DabUpdates,
    plan:Vec<PreviewChunkLayout>,textures:Vec<PreviewTextureChunk>,
    #[cfg(test)]
    reused_segments:usize,
}
impl DisplacementPreviewCache{
    pub(crate) fn clear(&mut self){self.entry=None;self.large=None;self.blocked=false;}
    fn render_large(&mut self,context:(usize,usize),history:&[Stroke],gesture:&Stroke,w:u32,h:u32,
        mask:Option<&SelectionMask>,settings:crate::custom_brush::SmudgeSettings)
        ->Result<(&mut LargeDisplacementEntry,LargeRasterPreviewUpdate),String>{
        // Match the authoritative commit baseline at every resolution.
        // Medium canvases import the dense baseline once, then use chunks.
        let cells=u64::from(w)*u64::from(h);
        if w==0||h==0||w>SPARSE_SIDE||h>SPARSE_SIDE||cells<=LIVE_DISPLACE_PIXELS||
            gesture.points.len()>256||history.len()>32||!IncrementalRasterLayer::accepts(history)||
            history.iter().fold(0usize,|n,s|n.saturating_add(s.brush_texture_id.as_ref().map_or(0,|id|id.len())))>2*1024*1024{
            return Err("Large displacement preview exceeds canvas or history budget".into());
        }
        let candidate=self.large.take().filter(|e|{
            e.context==context&&e.history==history&&e.mask.as_ref()==mask&&e.settings==settings&&
            (e.image.width(),e.image.height())==(w,h)&&gesture.points.starts_with(&e.gesture.points)&&{
                let mut old=e.gesture.clone();old.points.clear();
                let mut new=gesture.clone();new.points.clear();old==new
            }
        });
        let (mut entry,start)=if let Some(e)=candidate{
            let start=e.gesture.points.len().saturating_sub(1);(e,start)
        }else{
            let image=if cells<=DISPLACE_PIXELS{
                // Bound legacy decode before allocating a dense baseline.
                let mut pixels=0u64;
                for s in history{
                    pixels=pixels.saturating_add(preview_patch_pixels(s).ok_or("Unsupported live raster patch")?);
                }
                if pixels>DISPLACE_PIXELS{return Err("Medium displacement preview exceeds decode budget".into());}
                let dense=replacement_baseline(history,w,h)?;
                let mut image=TileImage::from_pixmap(&dense)?;
                image.acknowledge();image
            }else{sparse_replacement_baseline(history,w,h)?};
            (LargeDisplacementEntry{context,history:history.to_vec(),gesture:gesture.clone(),
                mask:mask.cloned(),settings,image,work:0,scratch:Vec::new(),plan:Vec::new(),textures:Vec::new(),
                #[cfg(test)] reused_segments:0},0)
        };
        // The candidate is private; on any failure it is dropped before
        // texture publication, and the caller returns to original artwork.
        apply_displacement_gesture(&mut entry.image,gesture,mask,settings,start,&mut entry.work,LIVE_DISPLACE_WORK,&mut entry.scratch)?;
        let (plan,update)=prepare_large_update(&entry.image,&entry.plan,LARGE_PREVIEW_LAYER_BYTES)?;
        entry.image.acknowledge();entry.plan=plan;entry.gesture=gesture.clone();
        #[cfg(test)]{entry.reused_segments=start;}
        self.large=Some(entry);
        Ok((self.large.as_mut().ok_or("Missing large displacement preview")?,update))
    }
    pub(crate) fn display(&mut self,ctx:&egui::Context,context:(usize,usize),history:&[Stroke],
        gesture:&Stroke,w:u32,h:u32,mask:Option<&SelectionMask>,
        settings:crate::custom_brush::SmudgeSettings)->Option<DisplacementDisplay>{
        if self.blocked{return None;}
        if u64::from(w)*u64::from(h)<=LIVE_DISPLACE_PIXELS{
            self.large=None;
            return self.texture(ctx,context,history,gesture,w,h,mask,settings).map(DisplacementDisplay::Dense);
        }
        self.entry=None;
        match self.render_large(context,history,gesture,w,h,mask,settings){
            Ok((entry,update))=>{
                entry.textures.retain(|t|!update.removed.contains(&t.core));
                for c in update.chunks{
                    if let Some(t)=entry.textures.iter_mut().find(|t|t.core==c.core&&t.sample==c.sample){
                        t.texture.set(c.image,egui::TextureOptions::LINEAR);
                    }else{
                        let texture=ctx.load_texture(format!("stick displacement chunk {} {}",c.core.0,c.core.1),
                            c.image,egui::TextureOptions::LINEAR);
                        entry.textures.push(PreviewTextureChunk{core:c.core,sample:c.sample,texture});
                    }
                }
                Some(DisplacementDisplay::Chunks(entry.textures.clone()))
            }
            Err(_)=>{self.large=None;self.blocked=true;None}
        }
    }
    fn render(&mut self,context:(usize,usize),history:&[Stroke],gesture:&Stroke,w:u32,h:u32,
        mask:Option<&SelectionMask>,settings:crate::custom_brush::SmudgeSettings)
        ->Result<(&mut DisplacementPreviewEntry,Vec<DirtyBounds>),String>{
        if w==0||h==0||w>4096||h>4096||u64::from(w)*u64::from(h)>LIVE_DISPLACE_PIXELS||
            gesture.points.len()>256||history.len()>32{
            return Err("Displacement preview exceeds canvas or input budget".into());
        }
        let mut encoded=0usize;let mut pixels=0u64;
        for s in history{
            encoded=encoded.saturating_add(s.brush_texture_id.as_ref().map_or(0,|id|id.len()));
            pixels=pixels.saturating_add(preview_patch_pixels(s).ok_or("Unsupported live raster patch")?);
        }
        if encoded>2*1024*1024||pixels>4*1024*1024{
            return Err("Displacement preview exceeds history budget".into());
        }
        let mut start=0;
        let candidate=self.entry.take().filter(|e|{
            e.context==context&&e.history==history&&e.mask.as_ref()==mask&&e.settings==settings&&
            (e.dense.width(),e.dense.height())==(w,h)&&
            gesture.points.starts_with(&e.gesture.points)&&{
                let mut old=e.gesture.clone();old.points.clear();
                let mut new=gesture.clone();new.points.clear();
                old==new
            }
        });
        let mut entry=if let Some(e)=candidate{
            start=e.gesture.points.len().saturating_sub(1);
            e
        }else{
            let dense=replacement_baseline(history,w,h)?;
            let mut image=TileImage::from_pixmap(&dense)?;
            image.acknowledge();
            DisplacementPreviewEntry{context,history:history.to_vec(),gesture:gesture.clone(),
                mask:mask.cloned(),settings,image,dense,work:0,scratch:Vec::new(),texture:None,
                #[cfg(test)] reused_segments:0}
        };
        apply_displacement_gesture(&mut entry.image,gesture,mask,settings,start,&mut entry.work,LIVE_DISPLACE_WORK,&mut entry.scratch)?;
        let dirty=entry.image.pending_upload_regions();
        entry.image.sync_pending(&mut entry.dense)?;
        entry.gesture=gesture.clone();
        #[cfg(test)]{entry.reused_segments=start;}
        self.entry=Some(entry);
        Ok((self.entry.as_mut().ok_or("Missing displacement preview")?,dirty))
    }
    // One texture for one contact. On failure suppress the preview for
    // the remaining contact, rather than replaying an expensive failure.
    pub(crate) fn texture(&mut self,ctx:&egui::Context,context:(usize,usize),history:&[Stroke],
        gesture:&Stroke,w:u32,h:u32,mask:Option<&SelectionMask>,
        settings:crate::custom_brush::SmudgeSettings)->Option<egui::TextureHandle>{
        if self.blocked{return None;}
        match self.render(context,history,gesture,w,h,mask,settings){
            Ok((entry,dirty))=>{
                if let Some(tex)=entry.texture.as_mut(){
                    for (l,t,r,b) in dirty{
                        tex.set_partial([l as usize,t as usize],pixmap_region_image(&entry.dense,(l,t,r,b)),egui::TextureOptions::LINEAR);
                    }
                }else{
                    entry.texture=Some(ctx.load_texture("stick displacement contact",
                        pixmap_region_image(&entry.dense,(0,0,w,h)),egui::TextureOptions::LINEAR));
                }
                entry.texture.clone()
            }
            Err(_)=>{self.entry=None;self.blocked=true;None}
        }
    }
}
fn pixmap_region_image(p:&Pixmap,bounds:DirtyBounds)->egui::ColorImage{
    let (l,t,r,b)=bounds;
    let mut rgba=Vec::with_capacity((r-l) as usize*(b-t) as usize*4);
    for y in t..b{for x in l..r{
        let px=p.pixels()[y as usize*p.width() as usize+x as usize].demultiply();
        rgba.extend_from_slice(&[px.red(),px.green(),px.blue(),px.alpha()]);
    }}
    egui::ColorImage::from_rgba_unmultiplied([(r-l) as usize,(b-t) as usize],&rgba)
}

pub fn preview<F:Fn(egui::Pos2)->egui::Pos2>(painter:&egui::Painter,s:&Stroke,opacity:f32,ox:f32,oy:f32,to_screen:&F) {
    let Some(id)=s.brush_texture_id.as_deref() else {return;};
    let [a,b,c,d,..]=s.points.as_slice() else {return;};
    let ctx=painter.ctx();
    let key=egui::Id::new(("stick_embedded_raster",id));
    let cached=ctx.data(|data|data.get_temp::<egui::TextureHandle>(key));
    let texture=if let Some(t)=cached {t} else {
        let Some(pix)=decode(s) else {return;};
        let tex=ctx.load_texture("embedded raster",pixmap_preview_image(&pix),egui::TextureOptions::LINEAR);
        ctx.data_mut(|data|data.insert_temp(key,tex.clone())); tex
    };
    let mut mesh=egui::Mesh::with_texture(texture.id());
    let color=egui::Color32::from_white_alpha((opacity.clamp(0.,1.)*255.).round() as u8);
    for (pt,u,v) in [(a,0.,0.),(b,1.,0.),(c,1.,1.),(d,0.,1.)] {
        mesh.vertices.push(egui::epaint::Vertex{pos:to_screen(egui::pos2(pt.x+ox,pt.y+oy)),uv:egui::pos2(u,v),color});
    }
    mesh.indices.extend_from_slice(&[0,1,2,0,2,3]);
    painter.add(egui::Shape::mesh(mesh));
}

/// Live selection-clipped brush preview does not compress PNGs each frame.
pub fn preview_clipped<F:Fn(egui::Pos2)->egui::Pos2>(
    painter:&egui::Painter,s:&Stroke,w:u32,h:u32,
    mask:&crate::pixel_selection::PixelSelection,slot:usize,to_screen:&F
) {
    let Some((mut pix,origin))=rasterize(s,w,h) else {return;};
    let size=(pix.width(),pix.height());
    if !mask.clip_brush_crop(pix.data_mut(),origin,size) {return;}
    preview_pixmap(painter,&pix,origin,slot,to_screen);
}

/// Reuse one texture per transient slot rather than encoding a new PNG or
/// accumulating a texture keyed by every intermediate stroke.
pub fn preview_pixmap<F:Fn(egui::Pos2)->egui::Pos2>(
    painter:&egui::Painter,pix:&Pixmap,origin:(u32,u32),slot:usize,to_screen:&F
){
    let size=(pix.width(),pix.height());
    let ctx=painter.ctx();
    let key=egui::Id::new(("stick_clipped_live_preview",slot));
    let color_image=pixmap_preview_image(pix);
    let old=ctx.data(|d|d.get_temp::<egui::TextureHandle>(key));
    let tex=if let Some(mut tex)=old {
        tex.set(color_image,egui::TextureOptions::LINEAR);tex
    } else {
        ctx.load_texture("clipped live brush",color_image,egui::TextureOptions::LINEAR)
    };
    ctx.data_mut(|d|d.insert_temp(key,tex.clone()));
    let (x,y)=(origin.0 as f32,origin.1 as f32);
    let (r,b)=(x+size.0 as f32,y+size.1 as f32);
    let mut mesh=egui::Mesh::with_texture(tex.id());
    for (x,y,u,v) in [(x,y,0.,0.),(r,y,1.,0.),(r,b,1.,1.),(x,b,0.,1.)] {
        mesh.vertices.push(egui::epaint::Vertex{pos:to_screen(egui::pos2(x,y)),uv:egui::pos2(u,v),color:egui::Color32::WHITE});
    }
    mesh.indices.extend_from_slice(&[0,1,2,0,2,3]);
    painter.add(egui::Shape::mesh(mesh));
}

fn pixmap_preview_image(pix:&Pixmap)->egui::ColorImage {
    // Keep GPU uploads inside conservative texture limits; this does not
    // change the embedded PNG or the resolution used by export.
    let step=pix.width().max(pix.height()).div_ceil(4096).max(1);
    let (w,h)=(pix.width().div_ceil(step),pix.height().div_ceil(step));
    let mut rgba=Vec::with_capacity(w as usize*h as usize*4);
    for y in 0..h {
        for x in 0..w {
            let i=(y*step) as usize*pix.width() as usize+(x*step) as usize;
            let p=pix.pixels()[i].demultiply();
            rgba.extend_from_slice(&[p.red(),p.green(),p.blue(),p.alpha()]);
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([w as usize,h as usize],&rgba)
}

fn circle_hits_bounds(s:&Stroke,center:(f32,f32),radius:f32)->bool {
    if s.points.len()<4 || !radius.is_finite() || radius<=0. {return false;}
    let (mut x0,mut y0,mut x1,mut y1)=(f32::INFINITY,f32::INFINITY,f32::NEG_INFINITY,f32::NEG_INFINITY);
    for p in &s.points[..4] {
        x0=x0.min(p.x);y0=y0.min(p.y);x1=x1.max(p.x);y1=y1.max(p.y);
    }
    center.0+radius>=x0 && center.0-radius<=x1 && center.1+radius>=y0 && center.1-radius<=y1
}

fn pixel_inside_disc(s:&Stroke,x:u32,y:u32,w:u32,h:u32,c:(f32,f32),r:f32)->bool {
    let (a,b,d)=(&s.points[0],&s.points[1],&s.points[3]);
    let u=(x as f32+0.5)/w as f32;
    let v=(y as f32+0.5)/h as f32;
    let px=a.x+(b.x-a.x)*u+(d.x-a.x)*v;
    let py=a.y+(b.y-a.y)*u+(d.y-a.y)*v;
    (px-c.0).powi(2)+(py-c.1).powi(2)<=r*r
}

pub fn color_at(s:&Stroke,x:f32,y:f32)->Option<[u8;4]> {
    if !x.is_finite() || !y.is_finite() || s.opacity<=0. {return None;}
    let [a,b,_,d,..]=s.points.as_slice() else {return None;};
    let (ux,uy,vx,vy)=(b.x-a.x,b.y-a.y,d.x-a.x,d.y-a.y);
    let det=ux*vy-uy*vx;
    if det.abs()<0.00001 {return None;}
    let (px,py)=(x-a.x,y-a.y);
    let (u,v)=((px*vy-py*vx)/det,(ux*py-uy*px)/det);
    if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {return None;}
    let pix=decode(s)?;
    let (x,y)=((u*pix.width() as f32) as u32,(v*pix.height() as f32) as u32);
    let c=pix.pixels().get(y as usize*pix.width() as usize+x as usize)?.demultiply();
    let alpha=(c.alpha() as f32*s.opacity.clamp(0.,1.)).round() as u8;
    (alpha>0).then_some([c.red(),c.green(),c.blue(),alpha])
}

pub fn touches_circle(s:&Stroke,c:(f32,f32),r:f32)->bool {
    if !circle_hits_bounds(s,c,r) {return false;}
    let Some(pix)=decode(s) else {return false;};
    let (w,h)=(pix.width(),pix.height());
    pix.data().chunks_exact(4).enumerate().any(|(i,p)|p[3]>0 &&
        pixel_inside_disc(s,(i%w as usize) as u32,(i/w as usize) as u32,w,h,c,r))
}

/// Partial eraser edits actual pixels without splitting the four transform
/// corners as if they were pen input. Preserve the original on encode failure.
pub fn erase_circle(mut s:Stroke,c:(f32,f32),r:f32)->(Option<Stroke>,bool) {
    if !circle_hits_bounds(&s,c,r) {return (Some(s),false);}
    let Some(mut pix)=decode(&s) else {return (Some(s),false);};
    let (w,h)=(pix.width(),pix.height());
    let mut changed=false;
    for (i,p) in pix.data_mut().chunks_exact_mut(4).enumerate() {
        if p[3]>0 && pixel_inside_disc(&s,(i%w as usize) as u32,(i/w as usize) as u32,w,h,c,r) {
            p.fill(0);changed=true;
        }
    }
    if !changed {return (Some(s),false);}
    if !pix.data().chunks_exact(4).any(|p|p[3]>0) {return (None,true);}
    let id=if is_tiled(&s){
        let Some(id)=encode_tiles(&pix) else{return (Some(s),false);};id
    }else{
        let Ok(bytes)=pix.encode_png() else{return (Some(s),false);};
        let png=STANDARD.encode(bytes);
        if png.len()>MAX_ENCODED{return (Some(s),false);}
        format!("{PREFIX}{png}")
    };
    s.brush_texture_id=Some(id);
    (Some(s),true)
}

/// Render a stroke into a bounded crop, retaining the exact brush footprint.
pub fn rasterize(s:&Stroke,w:u32,h:u32)->Option<(Pixmap,(u32,u32))> {
    if s.points.is_empty() || w==0 || h==0 {return None;}
    let margin=if is_patch(s) {2.} else {s.base_width.abs()*4.+4.};
    if !margin.is_finite() {return None;}
    let (mut x0,mut y0,mut x1,mut y1)=(f32::INFINITY,f32::INFINITY,f32::NEG_INFINITY,f32::NEG_INFINITY);
    for p in &s.points {
        if !p.x.is_finite() || !p.y.is_finite() {return None;}
        x0=x0.min(p.x); y0=y0.min(p.y); x1=x1.max(p.x); y1=y1.max(p.y);
    }
    let x=(x0-margin).floor().clamp(0.,w as f32) as u32;
    let y=(y0-margin).floor().clamp(0.,h as f32) as u32;
    let r=(x1+margin).ceil().clamp(0.,w as f32) as u32;
    let b=(y1+margin).ceil().clamp(0.,h as f32) as u32;
    let (cw,ch)=(r.saturating_sub(x),b.saturating_sub(y));
    if cw==0 || ch==0 || u64::from(cw)*u64::from(ch)>MAX_PIXELS {return None;}
    let mut pix=Pixmap::new(cw,ch)?;
    crate::exporter::draw_skia_stroke(&mut pix,s,Transform::from_translate(-(x as f32),-(y as f32)));
    Some((pix,(x,y)))
}

pub fn clipped(s:&Stroke,w:u32,h:u32,mask:&crate::pixel_selection::PixelSelection)->Option<Stroke> {
    let (mut pix,origin)=rasterize(s,w,h)?;
    let size=(pix.width(),pix.height());
    if !mask.clip_brush_crop(pix.data_mut(),origin,size) {return None;}
    from_pixmap_impl(&pix,origin,is_tiled(s))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn displacement_moves_premultiplied_color_and_alpha_across_tile_boundary(){
        let mut img=TileImage::new(260,3).unwrap();
        let source=260+127;
        img.replace(source,[100,20,0,128]).unwrap();
        let mut work=0;
        assert!(displace_dab(&mut img,(127.5,1.5),(1.,0.),1.,1.,None,&mut work).unwrap());
        assert_eq!(img.pixel(source),Some([0;4]));
        img.replace(source,[100,20,0,128]).unwrap();
        assert!(displace_dab(&mut img,(128.5,1.5),(1.,0.),1.,1.,None,&mut work).unwrap());
        assert_eq!(img.pixel(source+1),Some([100,20,0,128]));
        let mut selector=Pixmap::new(260,3).unwrap();
        selector.data_mut()[(source+1)*4..(source+2)*4].copy_from_slice(&[0,255,0,255]);
        let mut mask=SelectionMask::empty(260,3).unwrap();
        assert!(mask.select_connected_color(selector.data(),(128,1),0));
        let before=img.to_pixmap().unwrap();
        assert!(!displace_dab(&mut img,(128.5,1.5),(1.,0.),1.,1.,Some(&mask),&mut work).unwrap());
        assert_eq!(img.to_pixmap().unwrap().data(),before.data());
        let mut work=DISPLACE_WORK;
        assert!(displace_dab(&mut img,(128.5,1.5),(1.,0.),1.,1.,None,&mut work).is_err());
    }
    #[test]
    fn displacement_scratch_reuse_and_work_limit_preserve_pixels(){
        let mut image=TileImage::new(260,8).unwrap();
        image.replace(260*3+127,[100,20,0,128]).unwrap();
        let mut scratch=Vec::new();
        let mut reference=image.clone();
        let (mut work,mut other)=(0,0);
        for x in [127.5,128.5,129.5]{
            assert_eq!(displace_dab_reuse(&mut image,(x,3.5),(1.,0.),3.,0.7,None,&mut work,DISPLACE_WORK,&mut scratch).unwrap(),
                displace_dab(&mut reference,(x,3.5),(1.,0.),3.,0.7,None,&mut other).unwrap());
        }
        assert_eq!(image.to_pixmap().unwrap().data(),reference.to_pixmap().unwrap().data());
        let before=image.to_pixmap().unwrap();
        let cap=scratch.capacity();
        let limit=work;
        assert!(displace_dab_reuse(&mut image,(130.5,3.5),(1.,0.),3.,0.7,None,&mut work,limit,&mut scratch).is_err());
        assert_eq!(scratch.capacity(),cap);
        assert_eq!(image.to_pixmap().unwrap().data(),before.data());
    }
    #[test]
    #[ignore = "run explicitly with --release --ignored --nocapture"]
    fn raster_perf_displacement_1080p(){
        use std::{hint::black_box,time::Instant};
        let (w,h)=(1920,1080);
        let mut src=Pixmap::new(384,128).unwrap();
        src.fill(tiny_skia::Color::from_rgba8(200,80,40,180));
        let history=vec![from_pixmap_tiled(&src,(100,100)).unwrap()];
        let mut gesture=history[0].clone();
        gesture.base_width=20.;
        gesture.points=(0..=96).map(|i|StrokePoint{pen:None,x:110.+i as f32*4.,y:164.,pressure:1.}).collect();
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        for _ in 0..5{
            let mut cache=DisplacementPreviewCache::default();
            let start=Instant::now();
            let mut prefix=gesture.clone();
            prefix.points.truncate(48);
            let (entry,_)=cache.render((0,1),&history,&prefix,w,h,None,settings).unwrap();
            black_box(entry.dense.data());
            let first=start.elapsed();
            let start=Instant::now();
            let (entry,dirty)=cache.render((0,1),&history,&gesture,w,h,None,settings).unwrap();
            let append=start.elapsed();
            let upload:u64=dirty.iter().map(|&(l,t,r,b)|u64::from(r-l)*u64::from(b-t)*4).sum();
            let payload=entry.image.allocated_payload_bytes();
            let start=Instant::now();
            let result=displace_composited_strokes(&history,&[gesture.clone()],w,h,None,settings).unwrap().unwrap();
            let commit=start.elapsed();
            let mut expected=Pixmap::new(w,h).unwrap();
            for patch in &result{render(&mut expected,patch,Transform::identity());}
            assert_eq!(entry.dense.data(),expected.data());
            eprintln!("raster_perf displacement 1080p: first {:.3}ms append {:.3}ms commit {:.3}ms payload {} bytes upload {} bytes scratch {} bytes",
                first.as_secs_f64()*1000.,append.as_secs_f64()*1000.,commit.as_secs_f64()*1000.,payload,upload,
                entry.scratch.capacity()*std::mem::size_of::<(usize,[u8;4])>());
        }
    }
    #[test]
    #[ignore = "run explicitly with --release --ignored --nocapture"]
    fn raster_perf_incremental_layer_preview(){
        use std::{hint::black_box,time::Instant};
        for (w,h) in [(1920,1080),(3840,2160)]{
            let mut src=Pixmap::new(96,96).unwrap();
            src.fill(tiny_skia::Color::from_rgba8(130,60,180,170));
            let mut history=Vec::new();
            // Overlapping localized dabs plus a distant append. Excludes
            // texture submission, GPU timing, and unrelated UI work.
            for i in 0..32u32{
                let mut patch=from_pixmap_tiled(&src,(100+i*9,100+i*5)).unwrap();
                patch.opacity=0.7;history.push(patch);
            }
            let prefix=history.len();
            history.push(from_pixmap_tiled(&src,(w-120,h-120)).unwrap());
            for _ in 0..3{
                let t=Instant::now();
                let mut cache=IncrementalRasterLayer::build(&history[..prefix],w,h).unwrap();
                let mut display=cache.full_image().unwrap();
                let first=t.elapsed();
                let t=Instant::now();
                let updates=cache.append(&history).unwrap();
                let append=t.elapsed();
                let upload=updates.iter().map(|(_,img)|img.pixels.len() as u64*4).sum::<u64>();
                for ((x,y),img) in updates{
                    for row in 0..img.size[1]{
                        let dst=(y+row)*w as usize+x;
                        let src=row*img.size[0];
                        display.pixels[dst..dst+img.size[0]].copy_from_slice(&img.pixels[src..src+img.size[0]]);
                    }
                }
                let t=Instant::now();
                let dense=replacement_baseline(&history,w,h).unwrap();
                let full=pixmap_region_image(&dense,(0,0,w,h));
                let replay=t.elapsed();
                assert_eq!(display.pixels,full.pixels);
                assert!(upload<u64::from(w)*u64::from(h)*4);
                black_box(&display);
                eprintln!("raster_perf incremental layer {}x{}: first {:.3}ms append {:.3}ms full replay {:.3}ms resident {} bytes partial upload {} bytes full upload {} bytes",
                    w,h,first.as_secs_f64()*1000.,append.as_secs_f64()*1000.,replay.as_secs_f64()*1000.,
                    cache.image.logical_payload_bytes(),upload,u64::from(w)*u64::from(h)*4);
            }
        }
    }
    #[test]
    fn large_displacement_preview_matches_sparse_commit_and_reuses_segments(){
        let (w,h)=(7680,4320);
        let mut src=Pixmap::new(12,8).unwrap();
        // A solid interior can legitimately produce no displacement.
        // Use a nonuniform premultiplied field so this fixture tests change.
        for (i,p) in src.data_mut().chunks_exact_mut(4).enumerate(){
            p.copy_from_slice(&[(i%12*12) as u8,40,90,180]);
        }
        let history=vec![from_pixmap_tiled(&src,(249,252)).unwrap(),from_pixmap_tiled(&src,(7000,4000)).unwrap()];
        let mut gesture=history[0].clone();gesture.base_width=8.;
        let pt=|x|StrokePoint{pen:None,x,y:255.5,pressure:1.};
        gesture.points=vec![pt(253.5),pt(255.5)];
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        let mut cache=DisplacementPreviewCache::default();
        for (context,tail,reused) in [((0,1),257.5,0),((0,1),259.5,2),((1,1),261.5,0)]{
            gesture.points.push(pt(tail));
            let (entry,update)=cache.render_large(context,&history,&gesture,w,h,None,settings).unwrap();
            assert_eq!(entry.reused_segments,reused);
            if reused>0{assert!(update.chunks.iter().all(|c|c.core.0<512));}
            let result=displace_composited_strokes(&history,&[gesture.clone()],w,h,None,settings).unwrap().unwrap();
            let expected=sparse_replacement_baseline(&result,w,h).unwrap();
            let (plan,_)=large_preview_plan(&expected,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            assert_eq!(entry.plan,plan);
            for (_,sample) in plan{
                assert_eq!(entry.image.region_pixmap(sample).unwrap().data(),expected.region_pixmap(sample).unwrap().data());
            }
        }
        let (_,update)=cache.render_large((1,1),&history,&gesture,w,h,None,settings).unwrap();
        assert!(update.chunks.is_empty()&&update.removed.is_empty());
        cache.clear();assert!(cache.large.is_none());
    }
    #[test]
    fn displacement_chunk_display_preserves_handles_selection_and_recovers_after_clear(){
        use crate::pixel_selection::EditMode;
        let ctx=egui::Context::default();
        let (w,h)=(7680,4320);
        let mut src=Pixmap::new(12,8).unwrap();
        for (i,p) in src.data_mut().chunks_exact_mut(4).enumerate(){
            p.copy_from_slice(&[(i%12*12) as u8,40,90,180]);
        }
        let history=vec![from_pixmap_tiled(&src,(249,252)).unwrap(),from_pixmap_tiled(&src,(7000,4000)).unwrap()];
        let mut gesture=history[0].clone();gesture.base_width=8.;
        let pt=|x|StrokePoint{pen:None,x,y:255.5,pressure:1.};
        gesture.points=vec![pt(253.5),pt(255.5)];
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        let mut mask=SelectionMask::empty(w,h).unwrap();
        assert!(mask.edit_polygon(&[(240.,245.),(258.,245.),(258.,270.),(240.,270.)],EditMode::Replace));
        let mut cache=DisplacementPreviewCache::default();
        let Some(DisplacementDisplay::Chunks(first))=cache.display(&ctx,(0,1),&history,&gesture,w,h,Some(&mask),settings) else{panic!("Expected chunk contact");};
        let distant=first.iter().find(|t|t.core.0>6000).unwrap().texture.clone();
        gesture.points.push(pt(257.5));
        let Some(DisplacementDisplay::Chunks(next))=cache.display(&ctx,(0,1),&history,&gesture,w,h,Some(&mask),settings) else{panic!("Expected resumed contact");};
        assert_eq!(next.iter().find(|t|t.core.0>6000).unwrap().texture.id(),distant.id());
        for t in &first{
            if let Some(n)=next.iter().find(|n|n.core==t.core){assert_eq!(n.texture.id(),t.texture.id());}
        }
        let baseline=sparse_replacement_baseline(&history,w,h).unwrap();
        let entry=cache.large.as_ref().unwrap();
        assert_eq!(entry.reused_segments,1);
        let result=displace_composited_strokes(&history,&[gesture.clone()],w,h,Some(&mask),settings).unwrap().unwrap();
        let expected=sparse_replacement_baseline(&result,w,h).unwrap();
        for y in 245..270{for x in 240..270{
            assert_eq!(entry.image.pixel_xy(x,y),expected.pixel_xy(x,y));
            if !mask.contains(x,y){assert_eq!(entry.image.pixel_xy(x,y),baseline.pixel_xy(x,y));}
        }}
        // Context reset must not reuse textures from the preceding contact.
        let Some(DisplacementDisplay::Chunks(reset))=cache.display(&ctx,(1,1),&history,&gesture,w,h,Some(&mask),settings) else{panic!("Expected reset contact");};
        assert_ne!(reset.iter().find(|t|t.core.0>6000).unwrap().texture.id(),distant.id());
        gesture.points.push(pt(-1.));
        assert!(cache.display(&ctx,(1,1),&history,&gesture,w,h,Some(&mask),settings).is_none());
        assert!(cache.blocked&&cache.large.is_none());
        gesture.points.pop();
        assert!(cache.display(&ctx,(1,1),&history,&gesture,w,h,Some(&mask),settings).is_none());
        cache.clear();
        assert!(cache.display(&ctx,(1,1),&history,&gesture,w,h,Some(&mask),settings).is_some());
    }

    #[test]
    fn medium_displacement_chunks_match_dense_commit_and_noop(){
        let (w,h)=(1920,1440);
        let mut src=Pixmap::new(12,8).unwrap();
        for (i,p) in src.data_mut().chunks_exact_mut(4).enumerate(){
            p.copy_from_slice(&[(i%12*12) as u8,40,90,180]);
        }
        let history=vec![from_pixmap_tiled(&src,(249,252)).unwrap()];
        let mut gesture=history[0].clone();gesture.base_width=8.;
        let pt=|x|StrokePoint{pen:None,x,y:255.5,pressure:1.};
        gesture.points=vec![pt(253.5),pt(253.5)];
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        let mut cache=DisplacementPreviewCache::default();
        let ctx=egui::Context::default();
        assert!(matches!(cache.display(&ctx,(0,1),&history,&gesture,w,h,None,settings),Some(DisplacementDisplay::Chunks(_))));
        assert!(displace_composited_strokes(&history,&[gesture.clone()],w,h,None,settings).unwrap().is_none());
        let baseline=replacement_baseline(&history,w,h).unwrap();
        assert_eq!(cache.large.as_ref().unwrap().image.to_pixmap().unwrap().data(),baseline.data());
        gesture.points.push(pt(255.5));
        assert!(matches!(cache.display(&ctx,(0,1),&history,&gesture,w,h,None,settings),Some(DisplacementDisplay::Chunks(_))));
        let result=displace_composited_strokes(&history,&[gesture],w,h,None,settings).unwrap().unwrap();
        let expected=replacement_baseline(&result,w,h).unwrap();
        assert_eq!(cache.large.as_ref().unwrap().image.to_pixmap().unwrap().data(),expected.data());
    }

    #[test]
    #[ignore = "run explicitly with --release --ignored --nocapture"]
    fn raster_perf_live_displacement_8k(){
        use std::{hint::black_box,time::Instant};
        let (w,h)=(7680,4320);
        let mut src=Pixmap::new(384,64).unwrap();
        for (i,p) in src.data_mut().chunks_exact_mut(4).enumerate(){
            p.copy_from_slice(&[((i%384)%16*10) as u8,30,90,180]);
        }
        let history=vec![from_pixmap_tiled(&src,(100,100)).unwrap(),from_pixmap_tiled(&src,(7000,4000)).unwrap()];
        let mut gesture=history[0].clone();gesture.base_width=12.;
        gesture.points=(0..=96).map(|i|StrokePoint{pen:None,x:104.+i as f32*3.,y:128.,pressure:1.}).collect();
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        let mut prefix=gesture.clone();prefix.points.truncate(48);
        for _ in 0..3{
            let mut cache=DisplacementPreviewCache::default();
            let t=Instant::now();
            let (_,initial)=cache.render_large((0,1),&history,&prefix,w,h,None,settings).unwrap();
            let first=t.elapsed();
            let t=Instant::now();
            let (entry,update)=cache.render_large((0,1),&history,&gesture,w,h,None,settings).unwrap();
            let append=t.elapsed();
            let t=Instant::now();
            let result=displace_composited_strokes(&history,&[gesture.clone()],w,h,None,settings).unwrap().unwrap();
            let commit=t.elapsed();
            let expected=sparse_replacement_baseline(&result,w,h).unwrap();
            let (plan,_)=large_preview_plan(&expected,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            assert_eq!(entry.plan,plan);
            for (_,sample) in plan{
                assert_eq!(entry.image.region_pixmap(sample).unwrap().data(),expected.region_pixmap(sample).unwrap().data());
            }
            let upload=update.chunks.iter().map(|c|c.image.pixels.len() as u64*4).sum::<u64>();
            black_box(&update);
            eprintln!("raster_perf live displacement 8K: first {:.3}ms append {:.3}ms commit {:.3}ms resident {} bytes partial upload {} bytes initial chunks {} bytes",
                first.as_secs_f64()*1000.,append.as_secs_f64()*1000.,commit.as_secs_f64()*1000.,
                entry.image.logical_payload_bytes(),upload,initial.bytes);
        }
    }

    #[test]
    fn large_chunk_replacement_removes_empty_cores_and_updates_aprons(){
        let mut image=TileImage::with_cell_budget(7680,4320,DISPLACE_PIXELS).unwrap();
        let i=255usize*7680+255;
        image.replace(i,[100,30,0,128]).unwrap();
        let (plan,_)=prepare_large_update(&image,&[],LARGE_PREVIEW_LAYER_BYTES).unwrap();
        assert_eq!(plan.len(),4);image.acknowledge();
        image.replace(i,[0;4]).unwrap();
        let (next,update)=prepare_large_update(&image,&plan,LARGE_PREVIEW_LAYER_BYTES).unwrap();
        assert!(next.is_empty());assert_eq!(update.removed.len(),4);
        assert_eq!(update.bytes,0);assert!(update.chunks.is_empty());
    }

    #[test]
    fn displacement_preview_prefix_tail_and_context_match_commit(){
        let mut src=Pixmap::new(260,6).unwrap();
        src.data_mut()[(260+127)*4..(260+128)*4].copy_from_slice(&[100,30,0,128]);
        src.data_mut()[(260+250)*4..(260+251)*4].copy_from_slice(&[20,30,40,255]);
        let history=vec![from_pixmap_tiled(&src,(0,0)).unwrap()];
        let mut gesture=history[0].clone();
        gesture.base_width=6.;
        let pt=|x|StrokePoint{pen:None,x,y:1.5,pressure:1.};
        gesture.points=vec![pt(127.5),pt(128.5)];
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        let mut cache=DisplacementPreviewCache::default();
        for (context,tail,reused) in [((0,1),129.5,0),((0,1),130.5,2),((1,1),131.5,0)]{
            gesture.points.push(pt(tail));
            let (entry,dirty)=cache.render(context,&history,&gesture,260,6,None,settings).unwrap();
            assert_eq!(entry.reused_segments,reused);
            if reused==0{assert!(!dirty.is_empty());}
            let result=displace_composited_strokes(&history,&[gesture.clone()],260,6,None,settings).unwrap().unwrap();
            let mut expected=Pixmap::new(260,6).unwrap();
            for s in &result{render(&mut expected,s,Transform::identity());}
            assert_eq!(entry.dense.data(),expected.data());
        }
        gesture.points[1]=pt(126.5);
        let (entry,_)=cache.render((1,1),&history,&gesture,260,6,None,settings).unwrap();
        assert_eq!(entry.reused_segments,0);
        let result=displace_composited_strokes(&history,&[gesture.clone()],260,6,None,settings).unwrap().unwrap();
        let mut expected=Pixmap::new(260,6).unwrap();
        for s in &result{render(&mut expected,s,Transform::identity());}
        assert_eq!(entry.dense.data(),expected.data());
        let (_,dirty)=cache.render((1,1),&history,&gesture,260,6,None,settings).unwrap();
        assert!(dirty.is_empty());
        cache.clear();assert!(cache.entry.is_none());
    }
    #[test]
    fn sparse_replacement_matches_dense_composite_and_displacement(){
        let mut bottom=Pixmap::new(12,7).unwrap();
        bottom.fill(tiny_skia::Color::from_rgba8(100,150,30,180));
        let mut top=Pixmap::new(8,4).unwrap();
        top.fill(tiny_skia::Color::from_rgba8(200,20,150,128));
        let mut second=from_pixmap_tiled(&top,(126,127)).unwrap();
        second.opacity=0.61;
        let history=vec![from_pixmap_tiled(&bottom,(123,124)).unwrap(),second];
        let dense=replacement_baseline(&history,260,260).unwrap();
        let mut sparse=sparse_replacement_baseline(&history,260,260).unwrap();
        assert_eq!(sparse.to_pixmap().unwrap().data(),dense.data());
        let mut gesture=history[0].clone();
        gesture.base_width=10.;
        gesture.points=vec![StrokePoint{pen:None,x:127.5,y:128.5,pressure:1.},
            StrokePoint{pen:None,x:132.5,y:130.5,pressure:1.}];
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        assert!(apply_displacement_gesture(&mut sparse,&gesture,None,settings,0,&mut 0,DISPLACE_WORK,&mut Vec::new()).unwrap());
        let expected=displace_composited_strokes(&history,&[gesture],260,260,None,settings).unwrap().unwrap();
        let mut dense_result=Pixmap::new(260,260).unwrap();
        for p in &expected{render(&mut dense_result,p,Transform::identity());}
        let encoded=encode_sparse_replacement(&sparse).unwrap();
        let mut sparse_result=Pixmap::new(260,260).unwrap();
        for p in &encoded{render(&mut sparse_result,p,Transform::identity());}
        assert_eq!(sparse_result.data(),dense_result.data());
    }
    #[test]
    fn incremental_large_chunks_update_aprons_and_match_fresh_build(){
        let (w,h)=(7680,4320);
        let mut p=Pixmap::new(2,2).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(120,80,200,160));
        let mut history=vec![from_pixmap_tiled(&p,(254,254)).unwrap(),from_pixmap(&p,(w-2,h-2)).unwrap()];
        let (mut cache,initial)=LargeRasterPreviewCache::build(&history,w,h,LARGE_PREVIEW_LAYER_BYTES).unwrap();
        let mut images:std::collections::BTreeMap<_,_>=initial.chunks.into_iter().map(|c|(c.core,c.image.pixels)).collect();
        history.push(from_pixmap_tiled(&p,(255,255)).unwrap());
        let update=cache.append(&history,LARGE_PREVIEW_LAYER_BYTES).unwrap();
        assert_eq!(update.chunks.len(),4);
        assert!(update.removed.is_empty());
        assert!(update.chunks.iter().all(|c|c.core.0<=256&&c.core.1<=256));
        for c in update.chunks{images.insert(c.core,c.image.pixels);}
        let fresh=large_raster_preview_chunks(&history,w,h,LARGE_PREVIEW_LAYER_BYTES).unwrap();
        assert_eq!(images.len(),fresh.len());
        for c in fresh{assert_eq!(images[&c.core],c.image.pixels);}
        assert!(cache.append(&history,LARGE_PREVIEW_LAYER_BYTES).unwrap().chunks.is_empty());
        let bytes=cache.resident_bytes();
        history.push(from_pixmap_tiled(&p,(4096,2048)).unwrap());
        assert!(cache.append(&history,1).is_err());
        assert_eq!(cache.resident_bytes(),bytes);
        let update=cache.append(&history,LARGE_PREVIEW_LAYER_BYTES).unwrap();
        assert_eq!(update.chunks.len(),4);
        assert!(update.chunks.iter().all(|c|c.core.0>=3840&&c.core.1>=1792));
        history.push(history[0].clone());let last=history.len()-1;history[last].points[0].x+=0.5;
        assert!(cache.append(&history,LARGE_PREVIEW_LAYER_BYTES).is_err());
        history.pop();
        assert!(cache.append(&history,LARGE_PREVIEW_LAYER_BYTES).unwrap().chunks.is_empty());
    }

    #[test]
    #[ignore = "run explicitly with --release --ignored --nocapture"]
    fn raster_perf_incremental_large_chunks(){
        use std::{hint::black_box,time::Instant};
        let (w,h)=(7680,4320);
        let mut p=Pixmap::new(32,32).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(120,80,200,160));
        let mut history=Vec::new();
        for i in 0..16u32{
            history.push(from_pixmap_tiled(&p,(300+i*256,400+(i%4)*512)).unwrap());
        }
        for _ in 0..3{
            let t=Instant::now();
            let (mut cache,initial)=LargeRasterPreviewCache::build(&history,w,h,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            let first=t.elapsed();
            let mut images:std::collections::BTreeMap<_,_>=initial.chunks.into_iter().map(|c|(c.core,c.image.pixels)).collect();
            let mut extended=history.clone();extended.push(from_pixmap_tiled(&p,(310,410)).unwrap());
            let t=Instant::now();
            let update=cache.append(&extended,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            let append=t.elapsed();
            let upload=update.chunks.iter().map(|c|c.image.pixels.len() as u64*4).sum::<u64>();
            for c in update.chunks{images.insert(c.core,c.image.pixels);}
            let t=Instant::now();
            let (_,full)=LargeRasterPreviewCache::build(&extended,w,h,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            let rebuild=t.elapsed();
            assert_eq!(images.len(),full.chunks.len());
            for c in full.chunks{assert_eq!(images[&c.core],c.image.pixels);}
            assert!(upload<full.bytes);
            black_box(&images);
            eprintln!("raster_perf large chunks 8K: first {:.3}ms append {:.3}ms rebuild {:.3}ms resident {} bytes partial upload {} bytes full chunks {} bytes",
                first.as_secs_f64()*1000.,append.as_secs_f64()*1000.,rebuild.as_secs_f64()*1000.,cache.resident_bytes(),upload,full.bytes);
        }
    }

    #[test]
    fn large_preview_chunks_preserve_core_and_filter_apron_without_full_canvas(){
        let (w,h)=(7680,4320);
        let mut p=Pixmap::new(2,2).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(120,80,200,160));
        // Paint ends exactly at a core edge: the adjacent transparent
        // core is needed for the half-texel filter footprint.
        let history=vec![from_pixmap_tiled(&p,(254,254)).unwrap(),
            from_pixmap(&p,(w-2,h-2)).unwrap()];
        let chunks=large_raster_preview_chunks(&history,w,h,LARGE_PREVIEW_LAYER_BYTES).unwrap();
        assert_eq!(chunks.len(),5);
        assert!(chunks.iter().any(|c|c.core.0==256&&c.core.1==256));
        let plane=sparse_replacement_baseline(&history,w,h).unwrap();
        let mut bytes=0u64;
        for chunk in &chunks{
            let (l,t,r,b)=chunk.sample;
            let expected=plane.region_pixmap(chunk.sample).unwrap();
            assert_eq!(chunk.image.pixels,pixmap_region_image(&expected,(0,0,r-l,b-t)).pixels);
            assert!(chunk.core.0>=l&&chunk.core.1>=t&&chunk.core.2<=r&&chunk.core.3<=b);
            assert!(chunk.image.size[0]<=258&&chunk.image.size[1]<=258);
            bytes+=chunk.image.pixels.len() as u64*4;
        }
        assert!(bytes<2*1024*1024);
        assert!(large_raster_preview_chunks(&history,w,h,bytes-1).is_err());
        let mut bad=history.clone();bad[0].points[0].x+=0.5;
        assert!(large_raster_preview_chunks(&bad,w,h,LARGE_PREVIEW_LAYER_BYTES).is_err());
        assert!(large_raster_preview_chunks(&history,8193,h,LARGE_PREVIEW_LAYER_BYTES).is_err());
    }
    #[test]
    fn incremental_raster_group_preview_matches_full_render_and_local_updates(){
        let (w,h)=(1024,768);
        let mut dot=Pixmap::new(8,8).unwrap();
        dot.fill(tiny_skia::Color::from_rgba8(80,140,220,160));
        let mut history=vec![from_pixmap(&dot,(120,120)).unwrap()];
        let mut cache=IncrementalRasterLayer::build(&history,w,h).unwrap();
        let mut full=cache.full_image().unwrap();
        let mut second=from_pixmap_tiled(&dot,(124,124)).unwrap();second.opacity=0.55;
        history.push(second);
        history.push(from_pixmap_tiled(&dot,(900,700)).unwrap());
        let updates=cache.append(&history).unwrap();
        assert!(updates.len()>=2);
        let mut count=0;
        for ((x,y),img) in updates{
            count+=img.pixels.len();
            for row in 0..img.size[1]{
                let dst=(y+row)*w as usize+x;
                let src=row*img.size[0];
                full.pixels[dst..dst+img.size[0]].copy_from_slice(&img.pixels[src..src+img.size[0]]);
            }
        }
        assert!(count<(w*h) as usize/4);
        let dense=replacement_baseline(&history,w,h).unwrap();
        let expected=pixmap_region_image(&dense,(0,0,w,h));
        assert_eq!(full.pixels,expected.pixels);
        assert_eq!(cache.full_image().unwrap().pixels,expected.pixels);
        assert!(cache.append(&history).unwrap().is_empty());
        // Invalid tail must leave both pixels and replay accounting unchanged.
        let before=cache.full_image().unwrap();
        let mut invalid=history[0].clone();invalid.points[0].x+=0.5;
        history.push(invalid);
        assert!(cache.append(&history).is_err());
        assert_eq!(cache.full_image().unwrap().pixels,before.pixels);
        history.pop();
        assert!(cache.append(&history).unwrap().is_empty());
    }
    #[test]
    fn banded_reference_matches_dense_stack_and_selection_at_strip_edges(){
        let (w,h)=(129,519);
        let mut p=Pixmap::new(3,5).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(255,0,0,255));
        // Fringe on the other side of row 256 and disconnected island.
        p.data_mut()[6*4..7*4].copy_from_slice(&[128,0,127,255]);
        let a=vec![from_pixmap_tiled(&p,(63,254)).unwrap(),from_pixmap_tiled(&p,(63,510)).unwrap()];
        let mut q=Pixmap::new(3,3).unwrap();q.fill(tiny_skia::Color::from_rgba8(0,0,255,170));
        let b=vec![from_pixmap(&q,(64,255)).unwrap()];
        let bg=[0,0,255,255];
        let layers=[(a.as_slice(),1.,None),(b.as_slice(),0.6,Some([0,0,255,32]))];
        let mut reference=BandedColorReference::prepare(layers,w,h,Some(bg)).unwrap();
        let mut full=Pixmap::new(w,h).unwrap();full.fill(tiny_skia::Color::from_rgba8(0,0,255,255));
        for s in &a{render(&mut full,s,Transform::identity());}
        let mut group=Pixmap::new(w,h).unwrap();group.fill(tiny_skia::Color::from_rgba8(0,0,255,32));
        for s in &b{render(&mut group,s,Transform::identity());}
        full.draw_pixmap(0,0,group.as_ref(),&PixmapPaint{opacity:0.6,..Default::default()},Transform::identity(),None);
        for top in (0..h).step_by(256){
            let bottom=(top+256).min(h);
            let strip=reference.render_rows(top,bottom).unwrap();
            assert_eq!(strip.data(),&full.data()[(top*w*4) as usize..(bottom*w*4) as usize]);
        }
        let seed=(63,254);
        let mut expected=SelectionMask::empty(w,h).unwrap();
        assert!(expected.select_smart_color(full.data(),seed,0,true));
        let mut actual=SelectionMask::empty(w,h).unwrap();
        actual.select_banded_color(seed,0,false,true,|a,b|reference.render_rows(a,b)).unwrap();
        assert!(actual==expected);
        assert!(expected.select_connected_color(full.data(),seed,0));
        actual.select_banded_color(seed,0,true,false,|a,b|reference.render_rows(a,b)).unwrap();
        assert!(actual==expected);
        assert!(reference.render_rows(0,259).is_err());
        reference.work=REFERENCE_RENDER_WORK;
        assert!(reference.render_rows(254,256).is_err());
    }

    #[test]
    fn mixed_reference_preserves_interleaved_vector_raster_and_layer_opacity(){
        let (w,h)=(517,519);
        let mut p=Pixmap::new(22,12).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(255,30,0,255));
        let under=from_pixmap_tiled(&p,(120,250)).unwrap();
        let mut v=under.clone();
        v.brush_texture_id=None;v.is_vector=true;v.color=[20,80,255,255];
        v.base_width=8.;v.opacity=0.7;
        v.points=vec![StrokePoint{x:110.,y:241.,pressure:1.,pen:None},
            StrokePoint{x:132.,y:256.,pressure:1.,pen:None},
            StrokePoint{x:153.,y:271.,pressure:1.,pen:None}];
        p.fill(tiny_skia::Color::from_rgba8(0,220,40,160));
        let over=from_pixmap_tiled(&p,(128,254)).unwrap();
        let strokes=vec![under,v.clone(),over];
        let mut full=Pixmap::new(w,h).unwrap();
        full.fill(tiny_skia::Color::from_rgba8(40,50,60,255));
        let mut layer=Pixmap::new(w,h).unwrap();
        for s in &strokes{crate::exporter::draw_skia_stroke(&mut layer,s,Transform::identity());}
        full.draw_pixmap(0,0,layer.as_ref(),&PixmapPaint{opacity:0.6,..Default::default()},Transform::identity(),None);
        let mut reference=BandedColorReference::prepare([(strokes.as_slice(),0.6,None)],w,h,Some([40,50,60,255])).unwrap();
        assert!(reference.reference_render_span(256,512).unwrap().0<256);
        // Previously rejected at 513 internal rows. Verify subdivision
        // preserves the 512-row scratch ceiling and exact output coverage.
        assert!(reference.reference_render_span(255,513).is_err());
        let plan=reference.reference_render_plan(255,513).unwrap();
        assert!(plan.len()>1);
        let mut next=255;
        for (lo,hi,a,b) in plan{
            assert_eq!(lo,next);assert!(a<=lo&&b>=hi&&b-a<=REFERENCE_EXPANDED_ROWS);
            next=hi;
        }
        assert_eq!(next,513);
        for (top,bottom) in [(0,256),(256,512),(512,h),(255,256),(255,513),(248,264)]{
            let band=reference.render_rows(top,bottom).unwrap();
            let expected=&full.data()[(top*w*4) as usize..(bottom*w*4) as usize];
            // Keep strict equality, with useful coordinates instead of
            // printing hundreds of thousands of bytes on a CI failure.
            for (i,(actual,want)) in band.data().chunks_exact(4).zip(expected.chunks_exact(4)).enumerate(){
                assert_eq!(actual,want,"reference pixel ({}, {}) in strip {top}..{bottom}",i%w as usize,top as usize+i/w as usize);
            }
        }
        // Reversing the run order would change a visible overlap.
        let mut reversed=strokes.clone();reversed.reverse();
        let mut other=BandedColorReference::prepare([(reversed.as_slice(),0.6,None)],w,h,Some([40,50,60,255])).unwrap();
        assert_ne!(other.render_rows(248,264).unwrap().data(),reference.render_rows(248,264).unwrap().data());
        v.brush_texture_id=Some("untrusted-custom-tip".into());
        assert!(BandedColorReference::prepare([([v.clone()].as_slice(),1.,None)],w,h,None).is_err());
        v.brush_texture_id=None;v.points[0].x=f32::NAN;
        assert!(BandedColorReference::prepare([([v].as_slice(),1.,None)],w,h,None).is_err());
    }

    #[test]
    fn vector_reference_expansion_is_transitive_and_bounded(){
        let (w,h)=(1024,2048);
        let mut p=Pixmap::new(1,1).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(255,0,0,255));
        let mut v=from_pixmap_tiled(&p,(0,0)).unwrap();
        v.brush_texture_id=None;v.is_vector=true;v.color=[0,0,255,255];
        v.base_width=4.;
        v.points=vec![StrokePoint{x:30.,y:239.,pressure:1.,pen:None},
            StrokePoint{x:40.,y:280.,pressure:1.,pen:None}];
        let mut next=v.clone();next.points[0].y=280.;next.points[1].y=330.;
        let mut chain=vec![next,v.clone()];
        let mut reference=BandedColorReference::prepare([(chain.as_slice(),1.,None)],w,h,None).unwrap();
        // Earlier run initially lies outside the requested strip, but
        // becomes included when the later vector expands the span.
        let (a,b)=reference.reference_render_span(255,256).unwrap();
        assert!(a<=239&&b>330);
        let mut native=Pixmap::new(w,h).unwrap();
        for s in &chain{crate::exporter::draw_skia_stroke(&mut native,s,Transform::identity());}
        let strip=reference.render_rows(255,256).unwrap();
        assert_eq!(strip.data(),&native.data()[(255*w*4) as usize..(256*w*4) as usize]);
        // Entirely unrelated rows must not trigger the expansion.
        assert_eq!(reference.reference_render_span(1000,1256).unwrap(),(1000,1256));
        // A chain/tall vector requiring unbounded scratch fails before
        // any composition or consumption of the replay work budget.
        v.points[1].y=1000.;chain.push(v);
        let mut oversized=BandedColorReference::prepare([(chain.as_slice(),1.,None)],w,h,None).unwrap();
        assert!(oversized.render_rows(255,256).is_err());
        assert!(oversized.reference_render_plan(200,458).is_err());
        assert!(oversized.render_rows(200,458).is_err());
        assert_eq!(oversized.work,0);
        assert!(oversized.reference_render_plan(0,259).is_err());
        assert_eq!(oversized.reference_render_span(1500,1756).unwrap(),(1500,1756));
    }

    #[test]
    fn dense_overview_matches_native_premultiplied_area_average(){
        let (w,h)=(517,519);
        let mut p=Pixmap::new(321,311).unwrap();
        for (i,px) in p.data_mut().chunks_exact_mut(4).enumerate(){
            let a=(i%256) as u8;
            px.copy_from_slice(&[a/2,a/3,a/4,a]);
        }
        let mut a=from_pixmap_tiled(&p,(5,7)).unwrap();a.opacity=0.63;
        let mut b=from_pixmap_tiled(&p,(196,208)).unwrap();b.opacity=0.77;
        let strokes=[a,b];
        let group=BandedRasterGroup::prepare(&strokes,w,h).unwrap();
        group.validate_preview_source().unwrap();
        let mut native=Pixmap::new(w,h).unwrap();
        for s in &strokes{render(&mut native,s,Transform::identity());}
        let (ow,oh)=(130,130);
        let mut expected=Pixmap::new(ow,oh).unwrap();
        for y in 0..oh{for x in 0..ow{
            let (l,t,r,b)=(x*w/ow,y*h/oh,(x+1)*w/ow,(y+1)*h/oh);
            let mut sum=[0u32;4];
            for sy in t..b{for sx in l..r{
                let i=((sy*w+sx)*4) as usize;
                for (s,&v) in sum.iter_mut().zip(&native.data()[i..i+4]){*s+=u32::from(v);}
            }}
            let n=(r-l)*(b-t);
            let i=((y*ow+x)*4) as usize;
            for (v,s) in expected.data_mut()[i..i+4].iter_mut().zip(sum){*v=((s+n/2)/n) as u8;}
        }}
        let image=group.overview([ow,oh]).unwrap();
        assert_eq!(image.pixels,pixmap_region_image(&expected,(0,0,ow,oh)).pixels);
        assert!(group.overview([0,oh]).is_err());
        assert!(group.overview([1,1]).is_err());
    }

    #[test]
    #[ignore = "run explicitly with --release --ignored --nocapture"]
    fn raster_perf_dense_overview_8k(){
        use std::{hint::black_box,time::Instant};
        let (w,h)=(7680,4320);
        let mut p=Pixmap::new(1920,1080).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(90,130,210,180));
        let mut history=Vec::new();
        for y in 0..4{for x in 0..4{
            history.push(from_pixmap_tiled(&p,(x*1920,y*1080)).unwrap());
        }}
        let group=BandedRasterGroup::prepare(&history,w,h).unwrap();
        group.validate_preview_source().unwrap();
        let t=Instant::now();
        let overview=group.overview([1920,1080]).unwrap();
        let elapsed=t.elapsed();
        let expected=pixmap_region_image(&p,(0,0,1920,1080));
        assert_eq!(overview.pixels,expected.pixels);
        black_box(&overview);
        eprintln!("raster_perf dense overview 8K: {:.3}ms planned texture {} bytes native {} bytes max strip {} bytes",
            elapsed.as_secs_f64()*1000.,overview.pixels.len()*4,u64::from(w)*u64::from(h)*4,u64::from(w)*256*4);
    }

    #[test]
    fn dense_viewport_update_replays_only_new_cores_and_matches_full(){
        let (w,h)=(7680,4320);
        let mut p=Pixmap::new(1450,1100).unwrap();
        for (i,px) in p.data_mut().chunks_exact_mut(4).enumerate(){
            let a=128+(i%128) as u8;
            px.copy_from_slice(&[a/2,a/3,a/4,a]);
        }
        let mut a=from_pixmap_tiled(&p,(129,231)).unwrap();a.opacity=0.71;
        let b=from_pixmap_tiled(&p,(511,603)).unwrap();
        let history=[a,b];
        let group=BandedRasterGroup::prepare(&history,w,h).unwrap();
        group.validate_preview_source().unwrap();
        let first=group.viewport_chunks((256,256,1024,1024),LARGE_PREVIEW_LAYER_BYTES).unwrap();
        let mut retained:std::collections::BTreeMap<_,_>=first.chunks.into_iter().map(|c|((c.core,c.sample),c.image)).collect();
        for (region,expected_new) in [
            ((512,256,1280,1024),3),
            ((768,512,1536,1280),5),
            ((768,512,1280,1024),0),
            ((7424,4096,7680,4320),1),
            ((256,256,1024,1024),9),
        ]{
            let old:Vec<_>=retained.keys().copied().collect();
            let full=group.viewport_chunks(region,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            assert!(group.viewport_update(region,&old,full.bytes-1).is_err());
            let update=group.viewport_update(region,&old,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            assert_eq!(update.bytes,full.bytes);
            assert_eq!(update.chunks.len(),expected_new);
            retained.retain(|(core,_),_|!update.removed.contains(core));
            for c in update.chunks{
                assert!(retained.insert((c.core,c.sample),c.image).is_none());
            }
            assert_eq!(retained.len(),full.chunks.len());
            for c in full.chunks{
                assert_eq!(retained[&(c.core,c.sample)].pixels,c.image.pixels);
            }
        }
    }

    #[test]
    #[ignore = "run explicitly with --release --ignored --nocapture"]
    fn raster_perf_dense_viewport_pan(){
        use std::{hint::black_box,time::Instant};
        let (w,h)=(7680,4320);
        let mut p=Pixmap::new(2048,2048).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(90,130,210,180));
        let mut a=from_pixmap_tiled(&p,(0,0)).unwrap();a.opacity=0.8;
        let b=from_pixmap_tiled(&p,(256,256)).unwrap();
        let group=BandedRasterGroup::prepare(&[a,b],w,h).unwrap();
        group.validate_preview_source().unwrap();
        let initial=group.viewport_chunks((256,256,1280,1280),LARGE_PREVIEW_LAYER_BYTES).unwrap();
        let retained:std::collections::BTreeMap<_,_>=initial.chunks.into_iter().map(|c|((c.core,c.sample),c.image)).collect();
        let old:Vec<_>=retained.keys().copied().collect();
        let next=(512,256,1536,1280);
        for _ in 0..3{
            let t=Instant::now();
            let partial=group.viewport_update(next,&old,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            let incremental=t.elapsed();
            let t=Instant::now();
            let full=group.viewport_chunks(next,LARGE_PREVIEW_LAYER_BYTES).unwrap();
            let replay=t.elapsed();
            assert_eq!(partial.chunks.len(),4);
            assert_eq!(partial.removed.len(),4);
            let upload=partial.chunks.iter().map(|c|c.image.pixels.len() as u64*4).sum::<u64>();
            for c in &full.chunks{
                let image=partial.chunks.iter().find(|p|p.core==c.core&&p.sample==c.sample).map(|p|&p.image)
                    .or_else(||retained.get(&(c.core,c.sample))).unwrap();
                assert_eq!(image.pixels,c.image.pixels);
            }
            black_box(&partial);
            eprintln!("raster_perf dense viewport pan 8K: incremental {:.3}ms full {:.3}ms new chunks {} total chunks {} planned new bytes {} full bytes {}",
                incremental.as_secs_f64()*1000.,replay.as_secs_f64()*1000.,partial.chunks.len(),full.chunks.len(),upload,full.bytes);
        }
    }

    #[test]
    fn dense_viewport_chunks_match_full_group_and_validate_offscreen_records(){
        let (w,h)=(7680,4320);
        let mut p=Pixmap::new(1600,1400).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(80,120,200,190));
        let mut a=from_pixmap_tiled(&p,(1200,900)).unwrap();a.opacity=0.71;
        let mut b=from_pixmap_tiled(&p,(1500,1300)).unwrap();b.opacity=0.62;
        let distant=from_pixmap_tiled(&p,(5800,2600)).unwrap();
        let history=vec![a,b,distant];
        let group=BandedRasterGroup::prepare(&history,w,h).unwrap();
        group.validate_preview_source().unwrap();
        let core=(1536,1280,2048,1792);
        let update=group.viewport_chunks(core,LARGE_PREVIEW_LAYER_BYTES).unwrap();
        assert_eq!(update.chunks.len(),4);
        let mut dense=Pixmap::new(w,h).unwrap();
        for s in &history{render(&mut dense,s,Transform::identity());}
        for c in update.chunks{
            assert_eq!(c.image.pixels,pixmap_region_image(&dense,c.sample).pixels);
        }
        assert!(group.viewport_chunks(core,update.bytes-1).is_err());
        assert!(group.viewport_chunks((0,0,w,h),LARGE_PREVIEW_LAYER_BYTES).is_err());
        let mut invalid=history;
        let id=invalid[2].brush_texture_id.as_deref().unwrap();
        let mut bytes=STANDARD.decode(id.strip_prefix(TILE_PREFIX).unwrap()).unwrap();
        let last=bytes.len()-1;bytes[last]^=1;
        invalid[2].brush_texture_id=Some(format!("{TILE_PREFIX}{}",STANDARD.encode(bytes)));
        let bad=BandedRasterGroup::prepare(&invalid,w,h).unwrap();
        assert!(bad.validate_preview_source().is_err());
    }

    #[test]
    fn banded_group_matches_dense_on_transparent_and_painted_destinations(){
        let (w,h)=(391,531);
        let mut a=Pixmap::new(271,390).unwrap();
        for (i,p) in a.data_mut().chunks_exact_mut(4).enumerate(){
            if i%11!=0{p.copy_from_slice(&[70,90,20,140]);}
        }
        let mut b=Pixmap::new(212,280).unwrap();
        b.fill(tiny_skia::Color::from_rgba8(80,150,220,170));
        let mut first=from_pixmap_tiled(&a,(9,13)).unwrap();first.opacity=0.62;
        let mut second=from_pixmap(&b,(111,239)).unwrap();second.opacity=0.83;
        let history=vec![first,second];
        let group=BandedRasterGroup::prepare(&history,w,h).unwrap();
        let dense=replacement_baseline(&history,w,h).unwrap();
        for alpha in [0.31,0.7,1.]{
            for background in [[0,0,0,0],[20,110,190,160],[200,80,30,255]]{
                let mut expected=Pixmap::new(w,h).unwrap();
                expected.fill(tiny_skia::Color::from_rgba8(background[0],background[1],background[2],background[3]));
                let mut actual=expected.clone();
                expected.draw_pixmap(0,0,dense.as_ref(),&PixmapPaint{opacity:alpha,..Default::default()},Transform::identity(),None);
                group.composite(&mut actual,alpha).unwrap();
                assert_eq!(actual.data(),expected.data(),"alpha {alpha}, background {background:?}");
            }
        }
        let mut unsupported=history.clone();unsupported[0].points[0].x+=0.5;
        assert!(BandedRasterGroup::prepare(&unsupported,w,h).is_none());
    }

    #[test]
    fn streaming_sparse_compositor_handles_legacy_png_and_unaligned_tile_boundaries(){
        let mut p=Pixmap::new(258,131).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(80,120,180,170));
        let mut bottom=from_pixmap(&p,(3,5)).unwrap();bottom.opacity=0.65;
        assert_eq!(replacement_patch_dimensions(&bottom),Some((258,131)));
        let mut t=Pixmap::new(259,132).unwrap();
        for (i,px) in t.data_mut().chunks_exact_mut(4).enumerate(){
            if i%7!=0{px.copy_from_slice(&[40,30,20,128]);}
        }
        let mut top=from_pixmap_tiled(&t,(11,9)).unwrap();top.opacity=0.73;
        let history=vec![bottom,top];
        let dense=replacement_baseline(&history,300,180).unwrap();
        let sparse=sparse_replacement_baseline(&history,300,180).unwrap();
        assert_eq!(sparse.to_pixmap().unwrap().data(),dense.data());
    }

    #[test]
    fn streaming_sparse_large_patch_charges_records_not_bounding_area(){
        // A 4K patch whose rectangle exceeds the former 4 Mi-pixel
        // per-patch cap, but contains only two small tile records.
        let (w,h)=(3840,2160);
        let mut p=Pixmap::new(w,h).unwrap();
        p.data_mut()[..4].copy_from_slice(&[100,40,20,128]);
        let end=p.data().len();p.data_mut()[end-4..].copy_from_slice(&[30,40,50,255]);
        let s=from_pixmap_tiled(&p,(0,0)).unwrap();
        assert!(is_tiled(&s));drop(p);
        let image=sparse_replacement_baseline(&[s.clone()],w,h).unwrap();
        assert_eq!(image.pixel_xy(0,0),Some([100,40,20,128]));
        assert_eq!(image.pixel_xy(w-1,h-1),Some([30,40,50,255]));
        assert_eq!(image.pixel_xy(500,500),Some([0;4]));
        assert!(image.logical_payload_bytes()<=2*128*128*4);
        let mut mask=SelectionMask::empty(w,h).unwrap();
        mask.edit_polygon(&[(0.,0.),(1.,0.),(1.,1.),(0.,1.)],crate::pixel_selection::EditMode::Replace);
        let cleared=clear_composited_selection(&[s.clone()],w,h,&mask).unwrap().unwrap();
        let result=sparse_replacement_baseline(&cleared,w,h).unwrap();
        assert_eq!(result.pixel_xy(0,0),Some([0;4]));
        assert_eq!(result.pixel_xy(w-1,h-1),Some([30,40,50,255]));
        // Malformed trailing record must not publish a partially decoded layer.
        let mut invalid=s;
        let mut raw=STANDARD.decode(invalid.brush_texture_id.as_ref().unwrap().strip_prefix(TILE_PREFIX).unwrap()).unwrap();
        raw.push(1);invalid.brush_texture_id=Some(format!("{TILE_PREFIX}{}",STANDARD.encode(raw)));
        assert!(sparse_replacement_baseline(&[invalid.clone()],w,h).is_err());
        assert!(clear_composited_selection(&[invalid],w,h,&mask).is_err());
    }

    #[test]
    fn sparse_8k_color_selection_and_bucket_emit_only_selected_paint(){
        let (w,h)=(7680,4320);
        let mut stripe=Pixmap::new(2,1).unwrap();
        stripe.fill(tiny_skia::Color::from_rgba8(255,0,0,255));
        let history=vec![from_pixmap_tiled(&stripe,(127,128)).unwrap(),from_pixmap_tiled(&stripe,(7678,4319)).unwrap()];
        let mask=sparse_smart_selection(&history,w,h,(127,128),0).unwrap();
        assert_eq!(mask.count(),4);
        let patches=sparse_bucket_patches(&history,w,h,(127,128),Some(&mask),[0,255,0,255]).unwrap();
        let image=sparse_replacement_baseline(&patches,w,h).unwrap();
        assert_eq!(image.pixel_xy(127,128),Some([0,255,0,255]));
        assert_eq!(image.pixel_xy(128,128),Some([0,255,0,255]));
        assert_eq!(image.pixel_xy(7678,4319),Some([0;4]));
        let mut clipped=SelectionMask::empty(w,h).unwrap();
        clipped.edit_polygon(&[(128.,128.),(129.,128.),(129.,129.),(128.,129.)],crate::pixel_selection::EditMode::Replace);
        let patches=sparse_bucket_patches(&history,w,h,(127,128),Some(&clipped),[0,255,0,128]).unwrap();
        let image=sparse_replacement_baseline(&patches,w,h).unwrap();
        assert_eq!(image.pixel_xy(127,128),Some([0;4]));
        assert_eq!(image.pixel_xy(128,128),Some([0,128,0,128]));
        assert_eq!(image.pixel_xy(7678,4319),Some([0;4]));
    }
    #[test]
    fn sparse_8k_manual_selection_clear_and_displacement_keep_unselected_content(){
        let (w,h)=(7680,4320);
        let mut dot=Pixmap::new(1,1).unwrap();
        dot.data_mut().copy_from_slice(&[100,30,0,128]);
        let history=vec![from_pixmap_tiled(&dot,(127,130)).unwrap(),from_pixmap_tiled(&dot,(7679,4319)).unwrap()];
        let mut mask=SelectionMask::empty(w,h).unwrap();
        mask.edit_polygon(&[(126.,129.),(129.,129.),(129.,132.),(126.,132.)],crate::pixel_selection::EditMode::Replace);
        let mut gesture=history[0].clone();
        gesture.base_width=4.;
        gesture.points=vec![StrokePoint{pen:None,x:127.5,y:130.5,pressure:1.},
            StrokePoint{pen:None,x:128.5,y:130.5,pressure:1.}];
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        let displaced=displace_composited_strokes(&history,&[gesture],w,h,Some(&mask),settings).unwrap().unwrap();
        let image=sparse_replacement_baseline(&displaced,w,h).unwrap();
        assert_eq!(image.pixel_xy(128,130),Some([100,30,0,128]));
        assert_eq!(image.pixel_xy(129,130),Some([0;4]));
        assert_eq!(image.pixel_xy(7679,4319),Some([100,30,0,128]));
        let cleared=clear_composited_selection(&displaced,w,h,&mask).unwrap().unwrap();
        let image=sparse_replacement_baseline(&cleared,w,h).unwrap();
        assert_eq!(image.pixel_xy(127,130),Some([0;4]));
        assert_eq!(image.pixel_xy(128,130),Some([0;4]));
        assert_eq!(image.pixel_xy(7679,4319),Some([100,30,0,128]));
        assert!(clear_composited_selection(&cleared,w,h,&mask).unwrap().is_none());
    }
    #[test]
    fn sparse_8k_displacement_keeps_distant_content_and_payload_bounded(){
        let mut dot=Pixmap::new(1,1).unwrap();
        dot.data_mut().copy_from_slice(&[100,30,0,128]);
        let a=from_pixmap_tiled(&dot,(127,130)).unwrap();
        let b=from_pixmap_tiled(&dot,(7679,4319)).unwrap();
        let history=vec![a.clone(),b.clone()];
        let image=sparse_replacement_baseline(&history,7680,4320).unwrap();
        assert!(image.logical_payload_bytes()<=2*128*128*4);
        let mut gesture=a;
        gesture.base_width=4.;
        gesture.points=vec![StrokePoint{pen:None,x:127.5,y:130.5,pressure:1.},
            StrokePoint{pen:None,x:128.5,y:130.5,pressure:1.}];
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        let result=displace_composited_strokes(&history,&[gesture],7680,4320,None,settings).unwrap().unwrap();
        let reopened=sparse_replacement_baseline(&result,7680,4320).unwrap();
        assert_eq!(reopened.pixel_xy(128,130),Some([100,30,0,128]));
        assert!(reopened.pixel_xy(127,130).unwrap()[3]<128);
        assert_eq!(reopened.pixel_xy(7679,4319),Some([100,30,0,128]));
        assert!(reopened.logical_payload_bytes()<=4*128*128*4);
        assert!(sparse_replacement_baseline(&history,8193,4320).is_err());
        let mut bad=history.clone();bad[0].points[0].x=-1.;
        assert!(sparse_replacement_baseline(&bad,7680,4320).is_err());
    }
    #[test]
    fn displacement_transaction_preserves_original_and_replays_exactly(){
        let mut src=Pixmap::new(16,4).unwrap();
        src.data_mut()[(16+5)*4..(16+6)*4].copy_from_slice(&[100,30,0,128]);
        src.data_mut()[(16+14)*4..(16+15)*4].copy_from_slice(&[20,30,40,255]);
        let history=vec![from_pixmap_tiled(&src,(0,0)).unwrap()];
        let mut gesture=history[0].clone();
        gesture.base_width=4.;
        gesture.points=vec![StrokePoint{pen:None,x:5.5,y:1.5,pressure:1.},StrokePoint{pen:None,x:6.5,y:1.5,pressure:1.}];
        let settings=crate::custom_brush::SmudgeSettings{pickup:1.,mix:1.,..Default::default()};
        let result=displace_composited_strokes(&history,&[gesture.clone()],16,4,None,settings).unwrap().unwrap();
        let again=displace_composited_strokes(&history,&[gesture],16,4,None,settings).unwrap().unwrap();
        assert_eq!(result,again);
        let mut dst=Pixmap::new(16,4).unwrap();
        for s in &result{render(&mut dst,s,Transform::identity());}
        assert_eq!(&dst.data()[(16+6)*4..(16+7)*4],&[100,30,0,128]);
        assert!(dst.data()[(16+5)*4+3]<128);
        assert_eq!(&dst.data()[(16+14)*4..(16+15)*4],&[20,30,40,255]);
        let mut original=Pixmap::new(16,4).unwrap();
        render(&mut original,&history[0],Transform::identity());
        assert_eq!(original.data(),src.data());
    }
    #[test]
    fn composite_replacement_clears_overlapping_paint_and_keeps_other_pixels(){
        let mut bottom=Pixmap::new(130,1).unwrap();
        bottom.fill(tiny_skia::Color::from_rgba8(255,0,0,255));
        let mut top=Pixmap::new(130,1).unwrap();
        top.fill(tiny_skia::Color::from_rgba8(0,0,255,128));
        let strokes=vec![from_pixmap(&bottom,(0,0)).unwrap(),from_pixmap_tiled(&top,(0,0)).unwrap()];
        let original=strokes.clone();
        let mut reference=Pixmap::new(130,1).unwrap();
        for s in &strokes{render(&mut reference,s,Transform::identity());}
        let mut mask=crate::pixel_selection::PixelSelection::empty(130,1).unwrap();
        assert!(mask.select_connected_color(reference.data(),(0,0),0));
        assert_eq!(clear_composited_selection(&strokes,130,1,&mask).unwrap(),Some(Vec::new()));
        mask.clear();
        let mut selector=Pixmap::new(130,1).unwrap();
        selector.data_mut()[512..516].copy_from_slice(&[0,255,0,255]);
        assert!(mask.select_connected_color(selector.data(),(128,0),0));
        let replacement=clear_composited_selection(&strokes,130,1,&mask).unwrap().unwrap();
        let mut result=Pixmap::new(130,1).unwrap();
        for s in &replacement{render(&mut result,s,Transform::identity());}
        reference.data_mut()[512..516].fill(0);
        assert_eq!(reference.data(),result.data());
        assert_eq!(strokes,original);
        assert!(clear_composited_selection(&replacement,130,1,&mask).unwrap().is_none());
        let mut shifted=strokes.clone();shifted[0].points[0].x=-1.;
        assert!(clear_composited_selection(&shifted,130,1,&mask).is_err());
    }
    #[test]
    fn tiled_patch_round_trip_sparse_alpha_and_legacy_compatibility(){
        let mut p=Pixmap::new(257,129).unwrap();
        p.data_mut()[..4].copy_from_slice(&[17,29,45,67]);
        let i=(128*257+256)*4;
        p.data_mut()[i..i+4].copy_from_slice(&[100,20,0,200]);
        let s=from_pixmap_tiled(&p,(5,7)).unwrap();
        assert!(is_patch(&s)&&is_tiled(&s));
        assert_eq!(preview_patch_pixels(&s),Some(257*129));
        assert_eq!(decode(&s).unwrap().data(),p.data());
        let serialized=serde_json::to_string(&s).unwrap();
        let reopened:Stroke=serde_json::from_str(&serialized).unwrap();
        assert_eq!(decode(&reopened).unwrap().data(),p.data());
        let old=from_pixmap(&p,(5,7)).unwrap();
        assert!(is_patch(&old)&&!is_tiled(&old)&&decode(&old).is_some());
        let mut rendered=Pixmap::new(270,140).unwrap();
        render(&mut rendered,&reopened,Transform::identity());
        assert_eq!(&rendered.data()[(7*270+5)*4..(7*270+6)*4],&[17,29,45,67]);
    }
    #[test]
    fn tiled_patch_rejects_invalid_records_and_trailing_data(){
        let mut p=Pixmap::new(129,1).unwrap();
        p.data_mut()[..4].copy_from_slice(&[255,0,0,255]);
        p.data_mut()[512..516].copy_from_slice(&[0,255,0,255]);
        let id=encode_tiles(&p).unwrap();
        let raw=STANDARD.decode(id.strip_prefix(TILE_PREFIX).unwrap()).unwrap();
        assert!(decode_tiles(&raw).is_some());
        assert!(decode_tiles(&raw[..raw.len()-1]).is_none());
        let mut extra=raw.clone();extra.push(0);
        assert!(decode_tiles(&extra).is_none());
        let mut duplicate=raw.clone();
        let next=32+read_u32(&raw,28).unwrap() as usize;
        duplicate[next..next+4].copy_from_slice(&0u32.to_le_bytes());
        assert!(decode_tiles(&duplicate).is_none());
        let mut huge=raw;huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_tiles(&huge).is_none());
    }
    #[test]
    fn tiled_decoder_requires_complete_zlib_stream_and_exact_premultiplied_payload(){
        use std::io::Write;
        fn compress(bytes:&[u8])->Vec<u8>{
            let mut encoder=flate2::write::ZlibEncoder::new(Vec::new(),flate2::Compression::fast());
            encoder.write_all(bytes).unwrap();encoder.finish().unwrap()
        }
        fn record(compressed:&[u8])->Vec<u8>{
            let mut bytes=TILE_MAGIC.to_vec();
            for n in [1u32,1,1,0,0,compressed.len() as u32]{bytes.extend_from_slice(&n.to_le_bytes());}
            bytes.extend_from_slice(compressed);bytes
        }
        let good=compress(&[20,30,40,128]);
        assert_eq!(decode_tiles(&record(&good)).unwrap().data(),&[20,30,40,128]);
        for cut in 1..=4{assert!(decode_tiles(&record(&good[..good.len()-cut])).is_none());}
        let mut corrupt=good.clone();let last=corrupt.len()-1;corrupt[last]^=1;
        assert!(decode_tiles(&record(&corrupt)).is_none());
        let mut trailing=good.clone();trailing.push(0);
        assert!(decode_tiles(&record(&trailing)).is_none());
        let mut concatenated=good.clone();concatenated.extend_from_slice(&good);
        assert!(decode_tiles(&record(&concatenated)).is_none());
        for bad in [vec![20,30,40],vec![20,30,40,128,0],vec![255,0,0,1],vec![0;65_536]]{
            assert!(decode_tiles(&record(&compress(&bad))).is_none());
        }
    }
    #[test]
    fn tiled_patch_erase_and_selection_preserve_legacy_geometry(){
        let mut p=Pixmap::new(130,1).unwrap();
        p.data_mut()[..4].copy_from_slice(&[200,0,0,255]);
        p.data_mut()[516..520].copy_from_slice(&[0,200,0,255]);
        let s=from_pixmap_tiled(&p,(0,0)).unwrap();
        let original=s.clone();
        let (changed,edited)=erase_circle(s,(0.5,0.5),0.6);
        assert!(edited);
        let changed=changed.unwrap();
        assert!(is_tiled(&changed));assert_eq!(changed.points,original.points);
        assert_eq!(&decode(&changed).unwrap().data()[..4],&[0;4]);
        assert_eq!(color_at(&changed,129.5,0.5),Some([0,200,0,255]));
        assert_eq!(&decode(&original).unwrap().data()[..4],&[200,0,0,255]);
        let mut mask=crate::pixel_selection::PixelSelection::empty(130,1).unwrap();
        mask.select_smart_color(p.data(),(129,0),0,true);
        let piece=clipped(&original,130,1,&mask).unwrap();
        assert!(is_tiled(&piece));
        assert_eq!(color_at(&piece,129.5,0.5),Some([0,200,0,255]));
        assert!(color_at(&piece,0.5,0.5).is_none());
    }
    #[test]
    fn raster_partial_eraser_preserves_other_pixels_and_corners() {
        let mut src=Pixmap::new(4,1).unwrap();
        src.data_mut().copy_from_slice(&[100,0,0,255,100,0,0,255,100,0,0,255,100,0,0,255]);
        let s=from_pixmap(&src,(0,0)).unwrap();
        let corners=s.points.clone();
        let (result,changed)=erase_circle(s,(0.5,0.5),0.6);
        assert!(changed);
        let s=result.unwrap();assert_eq!(s.points,corners);
        let pix=decode(&s).unwrap();
        assert_eq!(&pix.data()[..4],&[0,0,0,0]);
        assert_eq!(&pix.data()[4..8],&[100,0,0,255]);
    }

    #[test]
    fn smart_clipped_paint_preserves_antialiased_boundary_in_saved_patch() {
        let rgba=[255,0,0,255,128,0,127,255,0,0,255,255];
        let mut mask=crate::pixel_selection::PixelSelection::empty(3,1).unwrap();
        mask.select_smart_color(&rgba,(0,0),8,true);
        let mut paint=Pixmap::new(3,1).unwrap();
        paint.fill(tiny_skia::Color::from_rgba8(0,255,0,255));
        assert!(mask.clip_brush_crop(paint.data_mut(),(0,0),(3,1)));
        let patch=from_pixmap(&paint,(0,0)).unwrap();
        let decoded=decode(&patch).unwrap();
        assert_eq!(decoded.width(),2);
        assert_eq!(&decoded.data()[4..8],&[0,128,127,255]);
        let mut result=Pixmap::new(3,1).unwrap();
        result.data_mut().copy_from_slice(&rgba);
        render(&mut result,&patch,Transform::identity());
        assert_eq!(result.data(),&[0,255,0,255,0,128,127,255,0,0,255,255]);
    }

    #[test]
    fn embedded_patch_round_trips_and_translates() {
        let mut src=Pixmap::new(4,4).unwrap();
        src.data_mut()[20..24].copy_from_slice(&[100,0,0,255]);
        let mut stroke=from_pixmap(&src,(2,3)).unwrap();
        assert!(is_patch(&stroke)); assert_eq!(stroke.points[0].x,3.);
        for p in &mut stroke.points {p.x+=2.;}
        let mut dst=Pixmap::new(10,10).unwrap();
        render(&mut dst,&stroke,Transform::identity());
        assert_eq!(&dst.data()[(4*10+5)*4..(4*10+5)*4+4],&[100,0,0,255]);
    }
}
