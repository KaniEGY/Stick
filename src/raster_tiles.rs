//! Sparse, replacement-capable tile plane for CPU raster state.
//! Missing cells read as the supplied default; no canvas-sized allocation.
//! Snapshots share immutable tile payloads and detach on the first write.
//! This is runtime backing storage, not a serialized project format.
use std::{collections::BTreeMap,sync::Arc};

const TILE:u32=128;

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
            data[local]=value;
            tile.dirty.include(lx,ly);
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
        self.tiles.insert((tx,ty),Tile{data:Arc::new(data),dirty:DirtyRect::pixel(lx,ly)});
        self.allocated_cells=total;
        Ok(true)
    }
}

#[cfg(test)]
mod tests{
    use super::*;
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
