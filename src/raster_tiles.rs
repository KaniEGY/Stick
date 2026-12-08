//! Sparse, replacement-capable tile plane for CPU raster state.
//! Missing cells read as the supplied default; no canvas-sized allocation.
//! Snapshots share immutable tile payloads and detach on the first write.
//! This is runtime backing storage, not a serialized project format.
use std::{collections::BTreeMap,sync::Arc};

const TILE:u32=128;
fn rect_area(r:(u32,u32,u32,u32))->u64{u64::from(r.2-r.0)*u64::from(r.3-r.1)}
fn rect_union(a:(u32,u32,u32,u32),b:(u32,u32,u32,u32))->(u32,u32,u32,u32){
    (a.0.min(b.0),a.1.min(b.1),a.2.max(b.2),a.3.max(b.3))
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct DirtyRect{
    left:u32,top:u32,right:u32,bottom:u32,
}
impl DirtyRect{
    fn pixel(x:u32,y:u32)->Self{Self{left:x,top:y,right:x+1,bottom:y+1}}
    fn include(&mut self,x:u32,y:u32){
        self.left=self.left.min(x);self.top=self.top.min(y);
        self.right=self.right.max(x+1);self.bottom=self.bottom.max(y+1);
    }
}

#[derive(Clone)]
struct Tile<T>{
    data:Arc<Vec<T>>,
    dirty:DirtyRect,
    pending:Option<DirtyRect>,
    nondefault:usize,
}

#[derive(Clone)]
pub(crate) struct TilePlane<T>{
    width:u32,height:u32,default:T,
    max_cells:u64,allocated_cells:u64,
    tiles:BTreeMap<(u32,u32),Tile<T>>,
}

impl<T:Copy+PartialEq> TilePlane<T>{
    pub(crate) fn new(width:u32,height:u32,default:T,max_cells:u64)->Result<Self,&'static str>{
        if width==0||height==0||max_cells==0{return Err("Invalid raster tile dimensions or budget");}
        Ok(Self{width,height,default,max_cells,allocated_cells:0,tiles:BTreeMap::new()})
    }
    // Clip partial edge tiles, so a full plane never exceeds width*height.
    fn tile_size(&self,tx:u32,ty:u32)->(u32,u32){
        ((self.width-tx*TILE).min(TILE),(self.height-ty*TILE).min(TILE))
    }
    fn coordinates(&self,i:usize)->Option<(u32,u32)>{
        let i=i as u64;
        (i<u64::from(self.width)*u64::from(self.height))
            .then(||((i%u64::from(self.width)) as u32,(i/u64::from(self.width)) as u32))
    }
    pub(crate) fn get_linear(&self,i:usize)->Option<T>{
        let (x,y)=self.coordinates(i)?;
        self.get_xy(x,y)
    }
    #[inline]
    fn get_xy(&self,x:u32,y:u32)->Option<T>{
        if x>=self.width||y>=self.height{return None;}
        let (tx,ty)=(x/TILE,y/TILE);
        let (tw,_)=self.tile_size(tx,ty);
        let local=((y%TILE)*tw+x%TILE) as usize;
        Some(self.tiles.get(&(tx,ty)).map_or(self.default,|t|t.data[local]))
    }
    /// Replace, including transparent/zero values (not source-over).
    /// Failed budget or payload allocation leaves the plane unchanged.
    /// Dirty bounds are local half-open rectangles, per allocated tile.
    pub(crate) fn replace_linear(&mut self,i:usize,value:T)->Result<bool,&'static str>{
        let (x,y)=self.coordinates(i).ok_or("Raster tile coordinate out of bounds")?;
        let (tx,ty)=(x/TILE,y/TILE);
        let (lx,ly)=(x%TILE,y%TILE);
        let (tw,th)=self.tile_size(tx,ty);
        let local=(ly*tw+lx) as usize;
        if let Some(tile)=self.tiles.get_mut(&(tx,ty)){
            if tile.data[local]==value{return Ok(false);}
            // Detach only this tile, not the entire checkpoint surface.
            if Arc::get_mut(&mut tile.data).is_none(){
                let mut copy=Vec::new();
                copy.try_reserve_exact(tile.data.len()).map_err(|_|"Could not detach raster tile")?;
                copy.extend_from_slice(tile.data.as_slice());
                tile.data=Arc::new(copy);
            }
            let data=Arc::get_mut(&mut tile.data).ok_or("Raster tile is unexpectedly shared")?;
            let old=data[local];
            if old==self.default{tile.nondefault+=1;}
            if value==self.default{tile.nondefault-=1;}
            data[local]=value;
            tile.dirty.include(lx,ly);
            if let Some(r)=tile.pending.as_mut(){r.include(lx,ly);}else{tile.pending=Some(DirtyRect::pixel(lx,ly));}
            return Ok(true);
        }
        // Do not allocate transparent/default tiles for no-op writes.
        if value==self.default{return Ok(false);}
        let count=u64::from(tw)*u64::from(th);
        let total=self.allocated_cells.checked_add(count).ok_or("Raster tile size overflow")?;
        if total>self.max_cells{return Err("Raster tile budget exceeded");}
        let mut data=Vec::new();
        data.try_reserve_exact(count as usize).map_err(|_|"Could not allocate raster tile")?;
        data.resize(count as usize,self.default);
        data[local]=value;
        self.tiles.insert((tx,ty),Tile{data:Arc::new(data),dirty:DirtyRect::pixel(lx,ly),pending:Some(DirtyRect::pixel(lx,ly)),nondefault:1});
        self.allocated_cells=total;
        Ok(true)
    }
    /// Evict only default-valued tiles whose clear updates have been
    /// acknowledged. Cloned snapshots retain their own Arc payloads.
    pub(crate) fn acknowledge_and_evict(&mut self){
        let mut freed=0u64;
        self.tiles.retain(|_,tile|{
            tile.pending=None;
            if tile.nondefault==0{freed+=tile.data.len() as u64;false}else{true}
        });
        self.allocated_cells-=freed;
    }
    /// Visit nondefault cells without scanning absent tiles.
    pub(crate) fn visit_nondefault<E>(&self,mut visit:impl FnMut(u32,u32,T)->Result<(),E>)->Result<(),E>{
        for (&(tx,ty),tile) in &self.tiles{
            if tile.nondefault==0{continue;}
            let (tw,_)=self.tile_size(tx,ty);
            for (i,&value) in tile.data.iter().enumerate(){
                if value!=self.default{
                    visit(tx*TILE+i as u32%tw,ty*TILE+i as u32/tw,value)?;
                }
            }
        }
        Ok(())
    }
    /// Conservative payload bound: shared Arc payloads are counted in
    /// each logical plane. Excludes map/allocator overhead.
    pub(crate) fn logical_payload_bytes(&self)->u64{
        self.allocated_cells.saturating_mul(std::mem::size_of::<T>() as u64)
    }
}

/// Premultiplied RGBA crop storage. Import history in tile-sized batches;
/// export only dirty rectangles into a zeroed Pixmap. The legacy PNG and
/// texture paths continue to receive the exact same dense byte layout.
#[derive(Clone)]
pub(crate) struct RgbaTiles{
    plane:TilePlane<[u8;4]>,
}
impl RgbaTiles{
    pub(crate) fn new(w:u32,h:u32)->Result<Self,&'static str>{
        Ok(Self{plane:TilePlane::new(w,h,[0;4],u64::from(w)*u64::from(h))?})
    }
    pub(crate) fn with_cell_budget(w:u32,h:u32,max_cells:u64)->Result<Self,&'static str>{
        Ok(Self{plane:TilePlane::new(w,h,[0;4],max_cells)?})
    }
    /// Composite an integer-aligned, in-bounds patch using the same
    /// tiny-skia source-over arithmetic as the dense renderer.
    /// This operates on private transaction state; an error discards it.
    pub(crate) fn composite_aligned_patch(&mut self,source:&tiny_skia::Pixmap,origin:(u32,u32),
        opacity:f32,work:&mut u64,limit:u64)->Result<(),&'static str>{
        let (x,y)=origin;
        let right=x.checked_add(source.width()).ok_or("Raster origin overflow")?;
        let bottom=y.checked_add(source.height()).ok_or("Raster origin overflow")?;
        if right>self.width()||bottom>self.height()||!opacity.is_finite()||!(0.0..=1.0).contains(&opacity){
            return Err("Invalid aligned raster patch");
        }
        if opacity==0.{return Ok(());}
        for ty in y/TILE..=(bottom-1)/TILE{for tx in x/TILE..=(right-1)/TILE{
            let (tw,th)=self.plane.tile_size(tx,ty);
            let cells=u64::from(tw)*u64::from(th);
            *work=work.saturating_add(cells);
            if *work>limit{return Err("Sparse raster replay exceeds tile work budget");}
            let key=(tx,ty);
            let old=self.plane.tiles.get(&key);
            let mut scratch=tiny_skia::Pixmap::new(tw,th).ok_or("Could not allocate raster tile scratch")?;
            if let Some(tile)=old{
                for (p,v) in scratch.data_mut().chunks_exact_mut(4).zip(tile.data.iter()){
                    p.copy_from_slice(v);
                }
            }
            let paint=tiny_skia::PixmapPaint{opacity,quality:tiny_skia::FilterQuality::Bilinear,..Default::default()};
            scratch.draw_pixmap(0,0,source.as_ref(),&paint,
                tiny_skia::Transform::from_translate(x as f32-(tx*TILE) as f32,y as f32-(ty*TILE) as f32),None);
            let nondefault=scratch.data().chunks_exact(4).filter(|p|p.iter().any(|&v|v!=0)).count();
            if nondefault==0&&old.is_none(){continue;}
            let total=if old.is_some(){self.plane.allocated_cells}else{
                self.plane.allocated_cells.checked_add(cells).ok_or("Sparse raster allocation overflow")?
            };
            if total>self.plane.max_cells{return Err("Sparse raster payload budget exceeded");}
            let mut data=Vec::new();
            data.try_reserve_exact(cells as usize).map_err(|_|"Could not allocate raster tile payload")?;
            for p in scratch.data().chunks_exact(4){data.push([p[0],p[1],p[2],p[3]]);}
            let bounds=DirtyRect{left:0,top:0,right:tw,bottom:th};
            self.plane.tiles.insert(key,Tile{data:Arc::new(data),dirty:bounds,pending:Some(bounds),nondefault});
            self.plane.allocated_cells=total;
        }}
        Ok(())
    }
    /// Visit only nonempty tiles, with one tile-sized dense scratch at a time.
    pub(crate) fn visit_nonempty_tiles(&self,mut visit:impl FnMut((u32,u32),&tiny_skia::Pixmap)->Result<(),String>)
        ->Result<(),String>{
        for (&(tx,ty),tile) in &self.plane.tiles{
            if tile.nondefault==0{continue;}
            let (tw,th)=self.plane.tile_size(tx,ty);
            let mut scratch=tiny_skia::Pixmap::new(tw,th).ok_or("Could not allocate tile export")?;
            for (p,v) in scratch.data_mut().chunks_exact_mut(4).zip(tile.data.iter()){p.copy_from_slice(v);}
            visit((tx*TILE,ty*TILE),&scratch)?;
        }
        Ok(())
    }
    pub(crate) fn width(&self)->u32{self.plane.width}
    pub(crate) fn height(&self)->u32{self.plane.height}
    pub(crate) fn pixel(&self,i:usize)->Option<[u8;4]>{self.plane.get_linear(i)}
    #[inline]
    pub(crate) fn pixel_xy(&self,x:u32,y:u32)->Option<[u8;4]>{self.plane.get_xy(x,y)}
    pub(crate) fn logical_payload_bytes(&self)->u64{self.plane.logical_payload_bytes()}
    #[cfg(test)]
    pub(crate) fn allocated_payload_bytes(&self)->u64{self.logical_payload_bytes()}
    pub(crate) fn replace(&mut self,i:usize,value:[u8;4])->Result<bool,&'static str>{
        self.plane.replace_linear(i,value)
    }
    pub(crate) fn from_pixmap(p:&tiny_skia::Pixmap)->Result<Self,&'static str>{
        let mut out=Self::new(p.width(),p.height())?;
        let stride=p.width() as usize*4;
        for ty in 0..p.height().div_ceil(TILE){for tx in 0..p.width().div_ceil(TILE){
            let (tw,th)=out.plane.tile_size(tx,ty);
            let (x,y)=(tx*TILE,ty*TILE);
            // Skip fully zero tiles without allocating a payload.
            let nonzero=(0..th).any(|row|{
                let start=(y+row) as usize*stride+x as usize*4;
                p.data()[start..start+tw as usize*4].iter().any(|&v|v!=0)
            });
            if !nonzero{continue;}
            let count=(tw*th) as usize;
            let mut data=Vec::new();
            data.try_reserve_exact(count).map_err(|_|"Could not import RGBA tile")?;
            for row in 0..th{
                let start=(y+row) as usize*stride+x as usize*4;
                for px in p.data()[start..start+tw as usize*4].chunks_exact(4){
                    data.push([px[0],px[1],px[2],px[3]]);
                }
            }
            let nondefault=data.iter().filter(|&&p|p!=[0;4]).count();
            out.plane.tiles.insert((tx,ty),Tile{data:Arc::new(data),
                dirty:DirtyRect{left:0,top:0,right:tw,bottom:th},pending:Some(DirtyRect{left:0,top:0,right:tw,bottom:th}),nondefault});
            out.plane.allocated_cells+=count as u64;
        }}
        Ok(out)
    }
    /// Copy accumulated dirty rectangles, including zero-valued pixels.
    /// A zeroed destination reconstructs the full plane. After an
    /// acknowledgement empty tiles may be evicted, so a nonzero destination
    /// must be synchronized with sync_pending before acknowledgement.
    pub(crate) fn write_dirty(&self,dst:&mut tiny_skia::Pixmap)->Result<(),&'static str>{
        self.write_regions(dst,false)
    }
    fn write_regions(&self,dst:&mut tiny_skia::Pixmap,pending_only:bool)->Result<(),&'static str>{
        if (dst.width(),dst.height())!=(self.width(),self.height()){
            return Err("RGBA tile export dimensions differ");
        }
        let stride=self.width() as usize*4;
        for (&(tx,ty),tile) in &self.plane.tiles{
            let (tw,_)=self.plane.tile_size(tx,ty);
            let r=if pending_only{let Some(r)=tile.pending else{continue;};r}else{tile.dirty};
            for row in r.top..r.bottom{
                let start=(row*tw+r.left) as usize;
                let end=(row*tw+r.right) as usize;
                let at=(ty*TILE+row) as usize*stride+(tx*TILE+r.left) as usize*4;
                let dst=&mut dst.data_mut()[at..at+(end-start)*4];
                for (to,from) in dst.chunks_exact_mut(4).zip(&tile.data[start..end]){
                    to.copy_from_slice(from);
                }
            }
        }
        Ok(())
    }
    /// Canvas-space union of pending dirty rectangles, half-open.
    pub(crate) fn pending_bounds(&self)->Option<(u32,u32,u32,u32)>{
        let mut bounds:Option<(u32,u32,u32,u32)>=None;
        for (&(tx,ty),tile) in &self.plane.tiles{
            let Some(r)=tile.pending else{continue;};
            let (x,y)=(tx*TILE,ty*TILE);
            let next=(x+r.left,y+r.top,x+r.right,y+r.bottom);
            bounds=Some(match bounds{
                Some((l,t,r,b))=>(l.min(next.0),t.min(next.1),r.max(next.2),b.max(next.3)),
                None=>next,
            });
        }
        bounds
    }
    /// Unmerged document-space rectangles for exact chunk invalidation.
    pub(crate) fn pending_rects(&self)->Vec<(u32,u32,u32,u32)>{
        self.plane.tiles.iter().filter_map(|(&(tx,ty),tile)|{
            let r=tile.pending?;
            let (x,y)=(tx*TILE,ty*TILE);
            Some((x+r.left,y+r.top,x+r.right,y+r.bottom))
        }).collect()
    }
    /// Spatially group dirty rectangles instead of reverting to an entire
    /// canvas upload when the number of touched tiles exceeds the limit.
    /// Every returned rectangle covers its source edits, including clears.
    /// Groups use disjoint tile-aligned bins, so uploads cannot overlap.
    pub(crate) fn pending_upload_regions(&self)->Vec<(u32,u32,u32,u32)>{
        const MAX_REGIONS:usize=32;
        let Some(union)=self.pending_bounds() else{return Vec::new();};
        let mut area=0u64;
        for tile in self.plane.tiles.values(){
            if let Some(r)=tile.pending{
                area=area.saturating_add(u64::from(r.right-r.left)*u64::from(r.bottom-r.top));
            }
        }
        if rect_area(union)<=area.saturating_mul(2){return vec![union];}
        // Keep at most MAX_REGIONS bins in memory. Increase the bin size
        // geometrically until all dirty tiles fit. For the first fitting
        // scale, consider horizontal and vertical alternatives as well.
        let mut scale=1u32;
        loop{
            let mut best:Option<(u64,Vec<(u32,u32,u32,u32)>)>=None;
            let half=(scale/2).max(1);
            for (sx,sy) in [(scale,scale),(scale,half),(half,scale)]{
                let mut bins:BTreeMap<(u32,u32),(u32,u32,u32,u32)>=BTreeMap::new();
                let mut fits=true;
                for (&(tx,ty),tile) in &self.plane.tiles{
                    let Some(r)=tile.pending else{continue;};
                    let (x,y)=(tx*TILE,ty*TILE);
                    let next=(x+r.left,y+r.top,x+r.right,y+r.bottom);
                    let key=(tx/sx,ty/sy);
                    if let Some(old)=bins.get_mut(&key){
                        *old=rect_union(*old,next);
                    }else{
                        if bins.len()==MAX_REGIONS{fits=false;break;}
                        bins.insert(key,next);
                    }
                }
                if fits{
                    let cost=bins.values().map(|&r|rect_area(r)).sum::<u64>();
                    if best.as_ref().is_none_or(|(old,_)|cost<*old){
                        best=Some((cost,bins.into_values().collect()));
                    }
                }
                if scale==1{break;}
            }
            if let Some((_,regions))=best{return regions;}
            // A single bin eventually covers the entire u32 coordinate
            // domain (tile indices have at most 25 bits).
            if scale>=1<<25{return vec![union];}
            scale*=2;
        }
    }
    /// Acknowledge changes only when the caller already owns an exact
    /// matching dense baseline. Full reconstruction bounds remain intact.
    pub(crate) fn acknowledge(&mut self){
        self.plane.acknowledge_and_evict();
    }
    /// Synchronize an exact baseline, including clear pixels. A failed
    /// dimension check leaves pending changes available for retry.
    pub(crate) fn sync_pending(&mut self,dst:&mut tiny_skia::Pixmap)->Result<(),&'static str>{
        self.write_regions(dst,true)?;
        self.acknowledge();
        Ok(())
    }
    /// Reconstruct only a requested document-space rectangle. Missing
    /// tiles are transparent. This does not allocate the full canvas.
    pub(crate) fn region_pixmap(&self,(l,t,r,b):(u32,u32,u32,u32))->Result<tiny_skia::Pixmap,&'static str>{
        if l>=r||t>=b||r>self.width()||b>self.height(){return Err("Invalid raster region");}
        let mut dst=tiny_skia::Pixmap::new(r-l,b-t).ok_or("Could not allocate raster region")?;
        let stride=(r-l) as usize*4;
        for ty in t/TILE..=(b-1)/TILE{for tx in l/TILE..=(r-1)/TILE{
            let Some(tile)=self.plane.tiles.get(&(tx,ty)) else{continue;};
            let (tw,th)=self.plane.tile_size(tx,ty);
            let (ox,oy)=(tx*TILE,ty*TILE);
            let (x0,y0,x1,y1)=(l.max(ox),t.max(oy),r.min(ox+tw),b.min(oy+th));
            for y in y0..y1{
                let src=((y-oy)*tw+x0-ox) as usize;
                let at=(y-t) as usize*stride+(x0-l) as usize*4;
                let count=(x1-x0) as usize;
                for (p,v) in dst.data_mut()[at..at+count*4].chunks_exact_mut(4).zip(&tile.data[src..src+count]){
                    p.copy_from_slice(v);
                }
            }
        }}
        Ok(dst)
    }
    pub(crate) fn to_pixmap(&self)->Result<tiny_skia::Pixmap,&'static str>{
        let mut p=tiny_skia::Pixmap::new(self.width(),self.height()).ok_or("Could not allocate RGBA crop output")?;
        self.write_dirty(&mut p)?;
        Ok(p)
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn rgba_import_and_dirty_export_preserve_cross_tile_pixels(){
        let mut dense=tiny_skia::Pixmap::new(257,129).unwrap();
        for (x,y,rgba) in [(127,127,[20,40,80,128]),(128,128,[0,0,200,255]),(256,128,[20,0,0,20])]{
            let i=(y*257+x)*4;
            dense.data_mut()[i..i+4].copy_from_slice(&rgba);
        }
        let mut tiled=RgbaTiles::from_pixmap(&dense).unwrap();
        assert_eq!(tiled.plane.tiles.len(),3);
        assert_eq!(tiled.to_pixmap().unwrap().data(),dense.data());
        let snapshot=tiled.clone();
        tiled.replace(128*257+128,[0;4]).unwrap();
        let mut expected=dense.clone();
        expected.data_mut()[(128*257+128)*4..(128*257+129)*4].fill(0);
        assert_eq!(tiled.to_pixmap().unwrap().data(),expected.data());
        assert_eq!(snapshot.to_pixmap().unwrap().data(),dense.data());
        tiled.write_dirty(&mut dense).unwrap();
        assert_eq!(dense.data(),expected.data());
        assert!(tiled.write_dirty(&mut tiny_skia::Pixmap::new(1,1).unwrap()).is_err());
    }
    #[test]
    fn pending_acknowledgement_preserves_full_export_and_snapshot(){
        let mut dense=tiny_skia::Pixmap::new(257,129).unwrap();
        dense.data_mut()[..4].copy_from_slice(&[20,0,0,255]);
        let mut tiled=RgbaTiles::from_pixmap(&dense).unwrap();
        tiled.acknowledge();
        let snapshot=tiled.clone();
        tiled.replace(0,[0;4]).unwrap();
        tiled.replace(128,[0,30,0,255]).unwrap();
        assert_eq!(tiled.pending_bounds(),Some((0,0,129,1)));
        assert!(tiled.sync_pending(&mut tiny_skia::Pixmap::new(1,1).unwrap()).is_err());
        assert!(tiled.plane.tiles.values().any(|t|t.pending.is_some()));
        tiled.sync_pending(&mut dense).unwrap();
        assert!(tiled.plane.tiles.values().all(|t|t.pending.is_none()));
        assert_eq!(tiled.pending_bounds(),None);
        assert_eq!(&dense.data()[..4],&[0;4]);
        assert_eq!(&dense.data()[512..516],&[0,30,0,255]);
        assert_eq!(tiled.to_pixmap().unwrap().data(),dense.data());
        assert_eq!(snapshot.pixel(0),Some([20,0,0,255]));
    }
    #[test]
    fn cleared_tile_eviction_waits_for_sync_and_preserves_snapshots(){
        let mut dense=tiny_skia::Pixmap::new(257,129).unwrap();
        dense.data_mut()[..4].copy_from_slice(&[20,0,0,255]);
        dense.data_mut()[4..8].copy_from_slice(&[0,20,0,255]);
        let mut tiled=RgbaTiles::from_pixmap(&dense).unwrap();
        tiled.acknowledge();
        let snapshot=tiled.clone();
        let bytes=tiled.logical_payload_bytes();
        tiled.replace(0,[0;4]).unwrap();
        tiled.sync_pending(&mut dense).unwrap();
        assert_eq!(tiled.logical_payload_bytes(),bytes);
        assert_eq!(tiled.plane.tiles[&(0,0)].nondefault,1);
        tiled.replace(1,[0;4]).unwrap();
        assert_eq!(tiled.logical_payload_bytes(),bytes);
        assert_eq!(tiled.pending_upload_regions(),vec![(1,0,2,1)]);
        assert!(tiled.sync_pending(&mut tiny_skia::Pixmap::new(1,1).unwrap()).is_err());
        assert_eq!(tiled.logical_payload_bytes(),bytes);
        tiled.sync_pending(&mut dense).unwrap();
        assert_eq!(tiled.logical_payload_bytes(),0);
        assert!(tiled.plane.tiles.is_empty());
        assert_eq!(tiled.to_pixmap().unwrap().data(),dense.data());
        assert!(dense.data().iter().all(|&v|v==0));
        assert_eq!(snapshot.pixel(0),Some([20,0,0,255]));
        assert_eq!(snapshot.pixel(1),Some([0,20,0,255]));
        tiled.replace(128,[0,0,40,255]).unwrap();
        tiled.sync_pending(&mut dense).unwrap();
        assert_eq!(tiled.pixel(128),Some([0,0,40,255]));
        assert_eq!(tiled.to_pixmap().unwrap().data(),dense.data());
    }
    #[test]
    fn evicted_default_tile_returns_budget_for_other_tiles(){
        let mut p=TilePlane::new(256,128,7u32,128*128).unwrap();
        p.replace_linear(0,9).unwrap();
        p.replace_linear(0,7).unwrap();
        assert!(p.replace_linear(128,3).is_err());
        p.acknowledge_and_evict();
        assert_eq!(p.logical_payload_bytes(),0);
        assert!(p.replace_linear(128,3).unwrap());
        assert_eq!(p.get_linear(0),Some(7));
    }
    #[test]
    fn sparse_upload_regions_cover_distant_changes_without_full_union(){
        let mut p=RgbaTiles::new(7680,4320).unwrap();
        p.replace(0,[1,2,3,4]).unwrap();
        p.replace(7680*4319+7679,[4,3,2,4]).unwrap();
        assert_eq!(p.pixel_xy(0,0),p.pixel(0));
        assert_eq!(p.pixel_xy(7679,4319),p.pixel(7680*4319+7679));
        assert_eq!(p.pixel_xy(7680,0),None);
        assert_eq!(p.pending_upload_regions(),vec![(0,0,1,1),(7679,4319,7680,4320)]);
        assert!(p.allocated_payload_bytes()<256*1024);
        p.acknowledge();
        assert!(p.pending_upload_regions().is_empty());
        p.replace(0,[0;4]).unwrap();
        assert_eq!(p.pending_upload_regions(),vec![(0,0,1,1)]);
        let mut many=RgbaTiles::new(128*40,128).unwrap();
        for i in 0..33{many.replace(i*128,[1,1,1,1]).unwrap();}
        let regions=many.pending_upload_regions();
        assert_eq!(regions.len(),17);
        assert!(regions.iter().map(|&r|rect_area(r)).sum::<u64>()<4097);
        for i in 0..33u32{assert!(regions.iter().any(|&(l,t,r,b)|l<=i*128&&i*128<r&&t==0&&b==1));}
    }
    // The same deterministic dirty geometry as the performance workload,
    // without spending time drawing every covered cell.
    fn sparse_workload_geometry(w:u32,h:u32)->RgbaTiles{
        let mut p=RgbaTiles::new(w,h).unwrap();
        for j in 0..256u32{
            let x=(j*31)%(w-32);let y=(j*17)%(h-32);
            // Mark the corners of each intersection with a tile; this
            // produces exactly the same pending rectangles as full writes.
            for ty in y/TILE..=(y+31)/TILE{for tx in x/TILE..=(x+31)/TILE{
                let l=x.max(tx*TILE);let t=y.max(ty*TILE);
                let r=(x+31).min(tx*TILE+TILE-1);let b=(y+31).min(ty*TILE+TILE-1);
                for (px,py) in [(l,t),(r,b)]{
                    p.replace((py*w+px) as usize,[1,1,1,255]).unwrap();
                }
            }}
        }
        p
    }
    #[test]
    fn spatial_upload_plan_covers_dirty_tiles_without_large_canvas_fallback(){
        for (w,h) in [(3840,2160),(7680,4320)]{
            let p=sparse_workload_geometry(w,h);
            let regions=p.pending_upload_regions();
            assert!((2..=32).contains(&regions.len()));
            let union=p.pending_bounds().unwrap();
            let area=regions.iter().map(|&r|rect_area(r)).sum::<u64>();
            assert!(area<rect_area(union)/2,"{}x{} planned area {}",w,h,area);
            assert_eq!(regions,p.pending_upload_regions());
            for (&(tx,ty),tile) in &p.plane.tiles{
                let Some(r)=tile.pending else{continue;};
                let (x,y)=(tx*TILE,ty*TILE);
                assert!(regions.iter().any(|&(l,t,rr,b)|l<=x+r.left&&t<=y+r.top&&rr>=x+r.right&&b>=y+r.bottom));
            }
            for (i,&a) in regions.iter().enumerate(){for &b in &regions[i+1..]{
                assert!(a.2<=b.0||b.2<=a.0||a.3<=b.1||b.3<=a.1);
            }}
        }
    }
    // Opt-in release-mode benchmark: sparse logical 1080p, 4K and 8K.
    // Do not assert elapsed time on shared CI hardware.
    #[test]
    #[ignore = "run explicitly with --release --ignored --nocapture"]
    fn raster_perf_sparse_tile_workloads(){
        use std::{hint::black_box,time::Instant};
        for (w,h) in [(1920u32,1080u32),(3840,2160),(7680,4320)]{
            let mut samples=Vec::new();
            for _ in 0..5{
                let mut p=RgbaTiles::new(w,h).unwrap();
                let start=Instant::now();
                for j in 0..256u32{
                    let x=(j*31)%(w-32);let y=(j*17)%(h-32);
                    for dy in 0..32{for dx in 0..32{
                        let i=((y+dy)*w+x+dx) as usize;
                        let old=p.pixel_xy(x+dx,y+dy).unwrap();
                        p.replace(i,[old[0].wrapping_add(1),0,0,255]).unwrap();
                    }}
                }
                let elapsed=start.elapsed();
                let payload=p.allocated_payload_bytes();
                let plan_start=Instant::now();
                let regions=p.pending_upload_regions();
                let plan_elapsed=plan_start.elapsed();
                let old_union=p.pending_bounds().map_or(0,|r|rect_area(r)*4);
                let upload:u64=regions.iter().map(|&(l,t,r,b)|u64::from(r-l)*u64::from(b-t)*4).sum();
                black_box(p.pixel_xy(w-1,h-1));
                samples.push(elapsed.as_secs_f64()*1000.);
                eprintln!("raster_perf tile {}x{}: {:.3}ms, {} logical payload bytes, {} upload bytes, {} regions, plan {:.3}ms, full dirty union {} bytes",w,h,elapsed.as_secs_f64()*1000.,payload,upload,regions.len(),plan_elapsed.as_secs_f64()*1000.,old_union);
            }
            samples.sort_by(|a,b|a.total_cmp(b));
            eprintln!("raster_perf tile {}x{} median {:.3}ms",w,h,samples[2]);
        }
    }
    #[test]
    fn empty_rgba_plane_exports_without_allocated_tiles(){
        let tiled=RgbaTiles::new(513,129).unwrap();
        assert!(tiled.plane.tiles.is_empty());
        assert!(tiled.to_pixmap().unwrap().data().iter().all(|&v|v==0));
    }
    #[test]
    fn sparse_edge_tiles_and_budget_fail_closed(){
        let mut p=TilePlane::new(257,129,0u32,129).unwrap();
        assert_eq!(p.get_linear(0),Some(0));
        assert_eq!(p.get_linear(257*129),None);
        assert!(!p.replace_linear(0,0).unwrap());
        assert!(p.tiles.is_empty());
        // Bottom-right tile is 1x1; adjacent right-edge tile is 1x128.
        let i=257*128+256;
        assert!(p.replace_linear(i,5).unwrap());
        assert_eq!(p.allocated_cells,1);
        assert!(p.replace_linear(256,7).unwrap());
        assert_eq!(p.allocated_cells,129);
        assert!(p.replace_linear(0,3).is_err());
        assert!(p.replace_linear(257*129,3).is_err());
        assert_eq!(p.get_linear(0),Some(0));
        assert_eq!(p.get_linear(i),Some(5));
        assert_eq!(p.get_linear(256),Some(7));
    }
    #[test]
    fn rgba_replacement_removes_alpha_and_tracks_dirty_bounds(){
        let mut p=TilePlane::new(256,256,[0u8;4],128*128).unwrap();
        let i=256*4+3;
        assert!(p.replace_linear(i,[100,50,25,128]).unwrap());
        assert!(p.replace_linear(256*7+8,[20,30,40,255]).unwrap());
        assert!(p.replace_linear(i,[0;4]).unwrap());
        assert!(!p.replace_linear(i,[0;4]).unwrap());
        assert_eq!(p.get_linear(i),Some([0;4]));
        assert_eq!(p.get_linear(256*7+8),Some([20,30,40,255]));
        assert_eq!(p.tiles[&(0,0)].dirty,DirtyRect{left:3,top:4,right:9,bottom:8});
    }
    #[test]
    fn snapshots_share_unmodified_tiles_and_detach_only_changed_tile(){
        let mut p=TilePlane::new(256,128,0u32,256*128).unwrap();
        p.replace_linear(0,1).unwrap();p.replace_linear(128,2).unwrap();
        let snapshot=p.clone();
        assert!(Arc::ptr_eq(&p.tiles[&(0,0)].data,&snapshot.tiles[&(0,0)].data));
        p.replace_linear(0,9).unwrap();
        assert!(!Arc::ptr_eq(&p.tiles[&(0,0)].data,&snapshot.tiles[&(0,0)].data));
        assert!(Arc::ptr_eq(&p.tiles[&(1,0)].data,&snapshot.tiles[&(1,0)].data));
        assert_eq!(snapshot.get_linear(0),Some(1));
        assert_eq!(p.get_linear(0),Some(9));
        assert_eq!(snapshot.get_linear(128),Some(2));
    }
}
