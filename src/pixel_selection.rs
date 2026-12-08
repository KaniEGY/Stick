//! Pixel-selection core for the smart/manual selection and raster painting tools.
//! Pixels passed to this module use premultiplied RGBA, as in tiny-skia.
//! Independent of egui and the project schema, so the selection logic can be
//! tested without a window or mutating existing documents.

const MAX_DENSE_PIXELS: usize = 16 * 1024 * 1024;
const MAX_MASK_SIDE:u32=8192;
const MAX_MASK_PIXELS:usize=64*1024*1024;

/// Exact binary selection, one bit per canvas pixel. Word range edits
/// avoid per-pixel work for long scanline spans. Tail bits stay zero.
#[derive(Clone,Debug,PartialEq,Eq)]
struct PackedMask{len:usize,words:Vec<u64>}
impl PackedMask{
    fn new(len:usize)->Option<Self>{
        let count=len.div_ceil(64);
        let mut words=Vec::new();
        words.try_reserve_exact(count).ok()?;
        words.resize(count,0);
        Some(Self{len,words})
    }
    fn len(&self)->usize{self.len}
    fn get(&self,i:usize)->bool{
        i<self.len&&(self.words[i/64]&(1u64<<(i%64)))!=0
    }
    fn set(&mut self,i:usize,value:bool){
        debug_assert!(i<self.len);
        let bit=1u64<<(i%64);
        if value{self.words[i/64]|=bit;}else{self.words[i/64]&=!bit;}
    }
    fn clear(&mut self){self.words.fill(0);}
    fn count(&self)->usize{self.words.iter().map(|w|w.count_ones() as usize).sum()}
    fn range_mask(start:usize,end:usize)->u64{
        let low=u64::MAX<<(start%64);
        let high=if end%64==0{u64::MAX}else{(1u64<<(end%64))-1};
        low&high
    }
    fn set_range(&mut self,start:usize,end:usize,value:bool){
        if start>=end{return;}
        debug_assert!(end<=self.len);
        let first=start/64;let last=(end-1)/64;
        for i in first..=last{
            let l=start.max(i*64);let r=end.min((i+1)*64);
            let mask=Self::range_mask(l,r);
            if value{self.words[i]|=mask;}else{self.words[i]&=!mask;}
        }
    }
    fn any_range(&self,start:usize,end:usize)->bool{
        if start>=end{return false;}
        debug_assert!(end<=self.len);
        (start/64..=(end-1)/64).any(|i|{
            let mask=Self::range_mask(start.max(i*64),end.min((i+1)*64));
            self.words[i]&mask!=0
        })
    }
    fn ones(&self)->impl Iterator<Item=usize>+'_{
        self.words.iter().copied().enumerate().flat_map(|(i,mut bits)|{
            std::iter::from_fn(move ||{
                if bits==0{return None;}
                let bit=bits.trailing_zeros() as usize;
                bits&=bits-1;
                Some(i*64+bit)
            })
        })
    }
}
const MAX_POLYGON_POINTS: usize = 4096;
const MAX_SMART_EDGES: usize = 1_048_576;

// A mixed boundary pixel belongs partly to the target color and partly to
// a different color (for example, the blue outline around a red circle).
// Preserve the non-target contribution when applying new opaque paint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SmartEdge {
    index: usize,
    original: [u8;4],
    reference: [u8;4],
    coverage: u8,
    correct_composite: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditMode {
    Replace,
    Add,
    Subtract,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelSelection {
    width: u32,
    height: u32,
    selected: PackedMask,
    smart_edges: Vec<SmartEdge>,
}

impl PixelSelection {
    pub fn empty(width: u32, height: u32) -> Option<Self> {
        let count = (width as usize).checked_mul(height as usize)?;
        if count==0||count>MAX_MASK_PIXELS||width>MAX_MASK_SIDE||height>MAX_MASK_SIDE{return None;}
        Some(Self { width, height, selected: PackedMask::new(count)?, smart_edges: Vec::new() })
    }

    // Dense color/flood/paint callers retain the old allocation ceiling.
    pub(crate) fn supports_dense(width:u32,height:u32)->bool{
        let count=u64::from(width)*u64::from(height);
        count>0&&count<=MAX_DENSE_PIXELS as u64&&width<=MAX_MASK_SIDE&&height<=MAX_MASK_SIDE
    }

    fn index(&self, x: u32, y: u32) -> Option<usize> {
        if x >= self.width || y >= self.height { return None; }
        Some(y as usize * self.width as usize + x as usize)
    }

    fn valid_pixels(&self, rgba: &[u8]) -> bool {
        Self::supports_dense(self.width,self.height)&&rgba.len() == self.selected.len() * 4
    }

    pub fn contains(&self, x: u32, y: u32) -> bool {
        self.index(x, y).is_some_and(|i| self.selected.get(i))
    }

    pub fn count(&self) -> usize {
        self.selected.count()
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.smart_edges.clear();
    }

    /// Generate a bounded RGBA overlay for the editor. Edges get a stronger
    /// alpha, while the interior stays transparent enough to see the artwork.
    /// Large canvases downsample only the preview, never the actual mask.
    pub fn preview_rgba(&self, rgb: [u8;3]) -> (usize,usize,Vec<u8>) {
        let step = self.width.max(self.height).div_ceil(2048).max(1);
        let width = self.width.div_ceil(step);
        let height = self.height.div_ceil(step);
        let mut rgba = vec![0; width as usize * height as usize * 4];
        for y in 0..height {
            for x in 0..width {
                let sx = x*step;
                let sy = y*step;
                let any = (sy..(sy+step).min(self.height)).any(|yy|{
                    let row=yy as usize*self.width as usize;
                    self.selected.any_range(row+sx as usize,row+(sx+step).min(self.width) as usize)
                });
                if !any { continue; }
                let edge = sx == 0 || sy == 0 || sx+step >= self.width || sy+step >= self.height
                    || !self.contains(sx.saturating_sub(1),sy)
                    || !self.contains(sx,sy.saturating_sub(1))
                    || !self.contains((sx+step).min(self.width-1),sy)
                    || !self.contains(sx,(sy+step).min(self.height-1));
                let i=(y as usize * width as usize+x as usize)*4;
                rgba[i..i+4].copy_from_slice(&[rgb[0],rgb[1],rgb[2],if edge {205} else {35}]);
            }
        }
        (width as usize,height as usize,rgba)
    }

    /// Magic-wand selection of all pixels of the sampled color, including
    /// disconnected islands. Compare straight RGBA so changing opacity does
    /// not inadvertently turn bright colors into dark matching colors.
    pub fn select_color(&mut self, rgba: &[u8], seed: (u32,u32), tolerance: u8,
                        mode: EditMode) -> bool {
        if !self.valid_pixels(rgba) { return false; }
        let Some(index) = self.index(seed.0, seed.1) else { return false; };
        let reference = straight_rgba(&rgba[index*4..index*4+4]);
        self.smart_edges.clear();
        for (i,pixel) in rgba.chunks_exact(4).enumerate() {
            let matches = if reference[3] == 0 {
                pixel[3] == 0
            } else if pixel[3] == 0 {
                false
            } else {
                let candidate = straight_rgba(pixel);
                candidate.iter().zip(reference).all(|(&a,b)| a.abs_diff(b) <= tolerance)
            };
            let old=self.selected.get(i);
            self.selected.set(i,match mode {
                EditMode::Replace => matches,
                EditMode::Add => old || matches,
                EditMode::Subtract => old && !matches,
            });
        }
        true
    }

    /// Global magic wand with edge-aware antialias recovery. Do not simply
    /// dilate the mask: a solid contrasting outline, even one pixel wide,
    /// must stay protected. Only recover adjacent pixels explainable as
    /// mixtures of the selected color and a local, unselected color.
    pub fn select_smart_color(&mut self, rgba:&[u8], seed:(u32,u32),
        tolerance:u8, correct_composite:bool) -> bool {
        if !self.valid_pixels(rgba) {return false;}
        let Some(start)=self.index(seed.0,seed.1) else {return false;};
        let reference=straight_rgba(&rgba[start*4..start*4+4]);
        if !self.select_color(rgba,seed,tolerance,EditMode::Replace) {return false;}
        let w=self.width as usize; let h=self.height as usize;
        let core=self.selected.clone();
        let mut edges=Vec::new();
        // Inspect one native-pixel band, including diagonal neighbors.
        // This bounds the refinement and prevents gradient chaining.
        for i in 0..core.len() {
            if core.get(i) {continue;}
            let x=i%w; let y=i/w;
            let x0=x.saturating_sub(1); let x1=(x+1).min(w-1);
            let y0=y.saturating_sub(1); let y1=(y+1).min(h-1);
            if !(y0..=y1).any(|yy|(x0..=x1).any(|xx|core.get(yy*w+xx))) {continue;}
            if let Some(edge)=smart_edge_at(i,w,x0,x1,y0,y1,&core,reference,tolerance,correct_composite,
                |j|straight_rgba(&rgba[j*4..j*4+4])){
                if edges.len()>=MAX_SMART_EDGES{break;}
                edges.push(edge);
            }
        }
        for edge in &edges {self.selected.set(edge.index,true);}
        self.smart_edges=edges;
        true
    }

    /// Four-connected color flood, unlike the global magic wand.
    pub fn select_connected_color(&mut self, rgba:&[u8], seed:(u32,u32), tolerance:u8)->bool {
        if !self.valid_pixels(rgba) {return false;}
        let Some(start)=self.index(seed.0,seed.1) else {return false;};
        let reference=straight_rgba(&rgba[start*4..start*4+4]);
        let Some(mut visited)=PackedMask::new(self.selected.len()) else{return false;};
        self.clear();
        let mut queue=std::collections::VecDeque::new();
        queue.push_back(start);
        visited.set(start,true);
        let w=self.width as usize; let h=self.height as usize;
        while let Some(i)=queue.pop_front() {
            let candidate=straight_rgba(&rgba[i*4..i*4+4]);
            if reference[3]==0 {
                if candidate[3]!=0 {continue;}
            } else if candidate[3]==0 || !candidate.iter().zip(reference).all(|(&a,b)|a.abs_diff(b)<=tolerance) {
                continue;
            }
            self.selected.set(i,true);
            let x=i%w; let y=i/w;
            for next in [(x>0).then(||i-1),(x+1<w).then(||i+1),(y>0).then(||i-w),(y+1<h).then(||i+w)].into_iter().flatten() {
                if !visited.get(next) {visited.set(next,true);queue.push_back(next);}
            }
        }
        true
    }

    /// Global color selection on a bounded sparse reference. Missing tiles
    /// are transparent. Build the new mask off-document before publishing.
    pub(crate) fn select_sparse_smart_color(&mut self,image:&crate::raster_tiles::RgbaTiles,
        seed:(u32,u32),tolerance:u8,correct_composite:bool)->Result<(),String>{
        if (self.width,self.height)!=(image.width(),image.height()){return Err("Sparse reference dimensions differ".into());}
        let reference=straight_rgba(&image.pixel_xy(seed.0,seed.1).ok_or("Invalid color seed")?);
        let w=self.width as usize;let h=self.height as usize;
        let mut core=PackedMask::new(self.selected.len()).ok_or("Could not allocate sparse color mask")?;
        // The transparent background is a compact complement of painted
        // cells; no full RGBA canvas and no scan of absent tile payloads.
        if reference[3]==0{core.set_range(0,core.len(),true);}
        image.visit_nonempty_tiles(|(ox,oy),tile|{
            for (i,px) in tile.data().chunks_exact(4).enumerate(){
                let x=ox as usize+i%tile.width() as usize;
                let y=oy as usize+i/tile.width() as usize;
                core.set(y*w+x,color_matches(reference,straight_rgba(px),tolerance));
            }
            Ok(())
        })?;
        let mut edges=Vec::new();
        if reference[3]!=0{
            // An entirely transparent original pixel cannot qualify for
            // fringe recovery, so inspecting allocated tiles is sufficient.
            image.visit_nonempty_tiles(|(ox,oy),tile|{
                for (i,px) in tile.data().chunks_exact(4).enumerate(){
                    if px[3]==0{continue;}
                    let x=ox as usize+i%tile.width() as usize;
                    let y=oy as usize+i/tile.width() as usize;
                    let j=y*w+x;
                    if core.get(j){continue;}
                    let (x0,x1)=(x.saturating_sub(1),(x+1).min(w-1));
                    let (y0,y1)=(y.saturating_sub(1),(y+1).min(h-1));
                    if !(y0..=y1).any(|yy|(x0..=x1).any(|xx|core.get(yy*w+xx))){continue;}
                    if let Some(edge)=smart_edge_at(j,w,x0,x1,y0,y1,&core,reference,tolerance,correct_composite,
                        |k|straight_rgba(&image.pixel(k).unwrap_or([0;4]))){
                        if edges.len()>=MAX_SMART_EDGES{return Err("Sparse smart edge budget exceeded".into());}
                        edges.try_reserve(1).map_err(|_|"Could not allocate sparse smart edge")?;
                        edges.push(edge);
                    }
                }
                Ok(())
            })?;
        }
        // Tile traversal is not global row-major order. Paint expects
        // strictly increasing edge indices.
        edges.sort_unstable_by_key(|e|e.index);
        for edge in &edges{core.set(edge.index,true);}
        self.selected=core;self.smart_edges=edges;
        Ok(())
    }

    /// Build a native-resolution mask from bounded full-width strips.
    /// The second pass includes one row on both sides so smart edges are
    /// identical across strip boundaries. No published state until success.
    pub(crate) fn select_banded_color(&mut self,seed:(u32,u32),tolerance:u8,
        connected:bool,correct_composite:bool,
        mut render:impl FnMut(u32,u32)->Result<tiny_skia::Pixmap,String>)->Result<(),String>{
        const BAND:u32=256;
        let start=self.index(seed.0,seed.1).ok_or("Invalid banded seed")?;
        let w=self.width as usize;let h=self.height as usize;
        let sample=render(seed.1,seed.1+1)?;
        if (sample.width(),sample.height())!=(self.width,1){return Err("Invalid reference sample dimensions".into());}
        let x=seed.0 as usize*4;
        let reference=straight_rgba(&sample.data()[x..x+4]);
        drop(sample);
        let mut core=PackedMask::new(self.selected.len()).ok_or("Could not allocate banded mask")?;
        for top in (0..self.height).step_by(BAND as usize){
            let bottom=(top+BAND).min(self.height);
            let band=render(top,bottom)?;
            if (band.width(),band.height())!=(self.width,bottom-top){return Err("Invalid reference band dimensions".into());}
            for (i,pixel) in band.data().chunks_exact(4).enumerate(){
                if color_matches(reference,straight_rgba(pixel),tolerance){core.set(top as usize*w+i,true);}
            }
        }
        if connected{
            return self.select_bounded_connected(start,|i|Ok(core.get(i)));
        }
        let mut edges=Vec::new();
        if reference[3]!=0{
            for top in (0..self.height).step_by(BAND as usize){
                let bottom=(top+BAND).min(self.height);
                let a=top.saturating_sub(1);let b=(bottom+1).min(self.height);
                let band=render(a,b)?;
                if (band.width(),band.height())!=(self.width,b-a){return Err("Invalid padded reference band".into());}
                let sample=|i:usize|{let offset=(i-a as usize*w)*4;straight_rgba(&band.data()[offset..offset+4])};
                for y in top as usize..bottom as usize{
                    for x in 0..w{
                        let i=y*w+x;
                        if core.get(i)||band.data()[(i-a as usize*w)*4+3]==0{continue;}
                        let (x0,x1)=(x.saturating_sub(1),(x+1).min(w-1));
                        let (y0,y1)=(y.saturating_sub(1),(y+1).min(h-1));
                        if !(y0..=y1).any(|yy|(x0..=x1).any(|xx|core.get(yy*w+xx))){continue;}
                        if let Some(edge)=smart_edge_at(i,w,x0,x1,y0,y1,&core,reference,tolerance,correct_composite,sample){
                            if edges.len()>=MAX_SMART_EDGES{return Err("Banded smart edge budget exceeded".into());}
                            edges.try_reserve(1).map_err(|_|"Could not allocate banded smart edge")?;
                            edges.push(edge);
                        }
                    }
                }
            }
        }
        for edge in &edges{core.set(edge.index,true);}
        self.selected=core;self.smart_edges=edges;
        Ok(())
    }

    /// Four-connected flood on sparse input with bounded pending queue and
    /// work. Failure leaves the old selection unchanged.
    pub(crate) fn select_sparse_connected_color(&mut self,image:&crate::raster_tiles::RgbaTiles,
        seed:(u32,u32),tolerance:u8)->Result<(),String>{
        if (self.width,self.height)!=(image.width(),image.height()){return Err("Sparse reference dimensions differ".into());}
        let start=self.index(seed.0,seed.1).ok_or("Invalid flood seed")?;
        let reference=straight_rgba(&image.pixel(start).ok_or("Invalid flood sample")?);
        self.select_bounded_connected(start,|i|{
            let pixel=image.pixel(i).ok_or("Invalid flood sample")?;
            Ok(color_matches(reference,straight_rgba(&pixel),tolerance))
        })
    }
    fn select_bounded_connected(&mut self,start:usize,mut matches:impl FnMut(usize)->Result<bool,String>)->Result<(),String>{
        const MAX_FLOOD_SAMPLES:usize=1024*1024;
        const MAX_QUEUE:usize=65_536;
        let mut selected=PackedMask::new(self.selected.len()).ok_or("Could not allocate flood mask")?;
        let mut visited=PackedMask::new(self.selected.len()).ok_or("Could not allocate flood visited mask")?;
        let mut queue=std::collections::VecDeque::new();
        queue.try_reserve_exact(MAX_QUEUE).map_err(|_|"Could not allocate flood queue")?;
        queue.push_back(start);visited.set(start,true);
        let w=self.width as usize;let h=self.height as usize;
        let mut work=0usize;
        while let Some(i)=queue.pop_front(){
            work+=1;
            if work>MAX_FLOOD_SAMPLES{return Err("Sparse flood exceeds sample budget".into());}
            if !matches(i)?{continue;}
            selected.set(i,true);
            let x=i%w;let y=i/w;
            for next in [(x>0).then(||i-1),(x+1<w).then(||i+1),(y>0).then(||i-w),(y+1<h).then(||i+w)].into_iter().flatten(){
                if !visited.get(next){
                    if queue.len()>=MAX_QUEUE{return Err("Sparse flood exceeds queue budget".into());}
                    visited.set(next,true);queue.push_back(next);
                }
            }
        }
        self.selected=selected;self.smart_edges.clear();
        Ok(())
    }

    /// Generate premultiplied paint only for selected pixels. Reuse the
    /// same smart-edge correction as dense paint_color.
    pub(crate) fn visit_paint_pixels(&self,color:[u8;4],
        mut visit:impl FnMut(usize,[u8;4])->Result<(),String>)->Result<(),String>{
        let a=color[3];
        let paint=[mul_alpha(color[0],a),mul_alpha(color[1],a),mul_alpha(color[2],a),a];
        let mut edges=self.smart_edges.iter().peekable();
        for i in self.selected.ones(){
            let mut pixel=paint;
            if edges.peek().is_some_and(|e|e.index==i){
                if let Some(edge)=edges.next(){refine_paint_pixel(&mut pixel,edge);}
            }
            visit(i,pixel)?;
        }
        Ok(())
    }

    /// Clip geometry without importing sampled smart-edge RGB from a different source.
    pub(crate) fn intersect_geometry(&mut self,other:&Self)->bool{
        if self.width!=other.width||self.height!=other.height{return false;}
        for (a,&b) in self.selected.words.iter_mut().zip(&other.selected.words){*a &= b;}
        self.smart_edges.clear();
        true
    }

    pub fn intersect(&mut self, other:&Self) -> bool {
        if self.width!=other.width || self.height!=other.height {return false;}
        for (a,&b) in self.selected.words.iter_mut().zip(&other.selected.words) {*a &= b;}
        self.smart_edges.retain(|e|self.selected.get(e.index));
        if self.smart_edges.is_empty() {
            self.smart_edges.extend(other.smart_edges.iter().copied().filter(|e|self.selected.get(e.index)));
        }
        true
    }

    /// Manual polygon selection using even-odd scan conversion of pixel
    /// centers. Supports concave and self-crossing polygons without filling
    /// their bounding rectangles. Add and Subtract refine the existing mask.
    pub fn edit_polygon(&mut self, points: &[(f32,f32)], mode: EditMode) -> bool {
        if points.len() < 3 || points.len() > MAX_POLYGON_POINTS
            || points.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
            return false;
        }
        let min_y = points.iter().map(|p| p.1).fold(f32::INFINITY, f32::min)
            .floor().clamp(0.0, self.height as f32) as u32;
        let max_y = points.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max)
            .ceil().clamp(0.0, self.height as f32) as u32;
        // Limit edge/scanline work before modifying the existing selection.
        if u64::from(max_y-min_y) * points.len() as u64 > 32_000_000 { return false; }
        if mode == EditMode::Replace { self.clear(); }
        let mut intersections = Vec::with_capacity(points.len());
        for y in min_y..max_y {
            let py = y as f64 + 0.5;
            intersections.clear();
            for i in 0..points.len() {
                let (ax,ay) = points[i];
                let (bx,by) = points[(i+1)%points.len()];
                let (ax,ay,bx,by) = (ax as f64,ay as f64,bx as f64,by as f64);
                if (ay > py) != (by > py) {
                    intersections.push(ax + (py-ay)*(bx-ax)/(by-ay));
                }
            }
            intersections.sort_unstable_by(f64::total_cmp);
            for pair in intersections.chunks_exact(2) {
                let start = (pair[0]-0.5).ceil().clamp(0.0,self.width as f64) as usize;
                let end = (pair[1]-0.5).ceil().clamp(0.0,self.width as f64) as usize;
                let row = y as usize * self.width as usize;
                self.selected.set_range(row+start,row+end,mode != EditMode::Subtract);
            }
        }
        self.smart_edges.retain(|e|self.selected.get(e.index));
        true
    }

    /// Clip a cropped premultiplied render buffer using canvas coordinates.
    pub fn clip_crop(&self, rgba: &mut [u8], origin: (u32,u32), size: (u32,u32), invert: bool) -> bool {
        let Some(expected) = (size.0 as usize).checked_mul(size.1 as usize).and_then(|n|n.checked_mul(4)) else { return false; };
        if size.0 == 0 || rgba.len() != expected { return false; }
        for (i,pixel) in rgba.chunks_exact_mut(4).enumerate() {
            let x=origin.0.saturating_add((i%size.0 as usize) as u32);
            let y=origin.1.saturating_add((i/size.0 as usize) as u32);
            if self.contains(x,y)==invert { pixel.fill(0); }
        }
        true
    }

    /// Brush clipping differs from object movement. At an opaque mixed edge,
    /// reconstruct the correct new composite color instead of leaving red
    /// hairlines or painting the entire blue outline pixel purple.
    pub fn clip_brush_crop(&self, rgba:&mut [u8], origin:(u32,u32), size:(u32,u32))->bool {
        if !self.clip_crop(rgba,origin,size,false) {return false;}
        for edge in &self.smart_edges {
            let (x,y)=((edge.index%self.width as usize) as u32,(edge.index/self.width as usize) as u32);
            if x<origin.0 || y<origin.1 || x-origin.0>=size.0 || y-origin.1>=size.1 {continue;}
            let i=((y-origin.1) as usize*size.0 as usize+(x-origin.0) as usize)*4;
            refine_paint_pixel(&mut rgba[i..i+4],edge);
        }
        true
    }

    pub fn translate_mask(&mut self, dx:i32, dy:i32) {
        if dx==0 && dy==0 {return;}
        let Some(mut next)=PackedMask::new(self.selected.len()) else{return;};
        for i in self.selected.ones() {
            let x=(i%self.width as usize) as i64+i64::from(dx);
            let y=(i/self.width as usize) as i64+i64::from(dy);
            if x>=0 && y>=0 && x<i64::from(self.width) && y<i64::from(self.height) {
                next.set(y as usize*self.width as usize+x as usize,true);
            }
        }
        self.selected=next;
        // The reference composite no longer describes the translated edge.
        self.smart_edges.clear();
    }

    /// Zero out all pixels outside the mask. Intended for a temporary brush
    /// render buffer, not for the existing layer's original artwork.
    pub fn clip_paint(&self, rgba: &mut [u8]) -> bool {
        if !self.valid_pixels(rgba) { return false; }
        for (i,pixel) in rgba.chunks_exact_mut(4).enumerate() {
            if !self.selected.get(i) { pixel.fill(0); }
        }
        true
    }

    /// Apply a straight RGBA color to the selected pixels with source-over
    /// blending. This is a genuine raster fill on a premultiplied pixel layer.
    pub fn paint_color(&self, rgba: &mut [u8], color: [u8;4]) -> bool {
        if !self.valid_pixels(rgba) { return false; }
        let a = color[3];
        let premultiplied = [
            mul_alpha(color[0], a), mul_alpha(color[1], a), mul_alpha(color[2], a), a
        ];
        let mut edges=self.smart_edges.iter().peekable();
        for i in self.selected.ones(){
            let pixel=&mut rgba[i*4..i*4+4];
            let mut paint=premultiplied;
            if edges.peek().is_some_and(|e|e.index==i) {
                if let Some(edge)=edges.next() {refine_paint_pixel(&mut paint,edge);}
            }
            source_over(pixel,&paint);
        }
        true
    }

    /// Move only selected pixels and move the selection with them. The source
    /// is copied before any destination write so overlapping translations are
    /// deterministic. Pixels outside the destination canvas are clipped.
    pub fn translate(&mut self, rgba: &mut [u8], dx: i32, dy: i32) -> bool {
        if !self.valid_pixels(rgba) { return false; }
        if dx == 0 && dy == 0 { return true; }
        let Some(mut next)=PackedMask::new(self.selected.len()) else{return false;};
        let old = rgba.to_vec();
        for i in self.selected.ones(){rgba[i*4..i*4+4].fill(0);}
        for i in self.selected.ones(){
            let x = (i % self.width as usize) as i64 + i64::from(dx);
            let y = (i / self.width as usize) as i64 + i64::from(dy);
            if x < 0 || y < 0 || x >= i64::from(self.width) || y >= i64::from(self.height) {
                continue;
            }
            let j = y as usize * self.width as usize + x as usize;
            source_over(&mut rgba[j*4..j*4+4], &old[i*4..i*4+4]);
            next.set(j,true);
        }
        self.selected = next;
        self.smart_edges.clear();
        true
    }
}

// Shared fringe recovery: source supplies straight RGBA from either a
// dense image or the sparse reference tile plane.
fn smart_edge_at(i:usize,w:usize,x0:usize,x1:usize,y0:usize,y1:usize,
    core:&PackedMask,reference:[u8;4],tolerance:u8,correct_composite:bool,
    sample:impl Fn(usize)->[u8;4])->Option<SmartEdge>{
            let original=sample(i);
            let mut best=None::<(f32,u8)>;
            if reference[3]==255 && original[3]==255 {
                // Find a genuine neighboring non-target endpoint. Prefer the
                // strongest compatible contrast instead of another fringe pixel.
                let mut strength=0.0_f32;
                for yy in y0..=y1 {
                    for xx in x0..=x1 {
                        let j=yy*w+xx;
                        if j==i || core.get(j) {continue;}
                        let outside=sample(j);
                        if outside[3]!=255 {continue;}
                        if let Some((coverage,contrast,error))=mixed_color(reference,original,outside) {
                            if best.is_none() || contrast>strength && error<=best.unwrap().0+25.
                                || error+25.<best.unwrap().0 {
                                best=Some((error,coverage)); strength=contrast;
                            }
                        }
                    }
                }
            } else if reference[3]>0 && original[3]>0 && original[3]<reference[3]
                && original[..3].iter().zip(&reference[..3]).all(|(&a,&b)|a.abs_diff(b)<=tolerance.max(16)) {
                // Transparent antialiasing with the same pigment.
                best=Some((0.,((original[3] as u16*255)/reference[3] as u16) as u8));
            }
            if let Some((_,coverage))=best {
                return Some(SmartEdge{index:i,original,reference,coverage,
                    correct_composite:correct_composite && original[3]==255 && reference[3]==255});
            }
    None
}

fn color_matches(reference:[u8;4],candidate:[u8;4],tolerance:u8)->bool{
    if reference[3]==0{candidate[3]==0}
    else{candidate[3]!=0&&candidate.iter().zip(reference).all(|(&a,b)|a.abs_diff(b)<=tolerance)}
}

/// Return target coverage for a pixel lying on the color line between
/// target and neighboring non-target pigment. Reject solid non-target pixels
/// and unrelated colors; tolerate small 8-bit rasterization rounding errors.
fn mixed_color(target:[u8;4],pixel:[u8;4],outside:[u8;4])->Option<(u8,f32,f32)> {
    let mut contrast=0.; let mut dot=0.;
    for c in 0..3 {
        let d=target[c] as f32-outside[c] as f32;
        contrast+=d*d; dot+=(pixel[c] as f32-outside[c] as f32)*d;
    }
    if contrast<32.*32. {return None;}
    let t=dot/contrast;
    if !(0.035..0.985).contains(&t) {return None;}
    let mut error=0.;
    for c in 0..3 {
        let expected=outside[c] as f32+(target[c] as f32-outside[c] as f32)*t;
        error+=(pixel[c] as f32-expected).powi(2);
    }
    if error>3.*10.*10. {return None;}
    Some(((t*255.).round() as u8,contrast,error))
}

fn refine_paint_pixel(p:&mut [u8],edge:&SmartEdge) {
    if p[3]==0 {return;}
    if edge.correct_composite {
        let a=p[3];
        let paint=straight_rgba(p);
        for c in 0..3 {
            let delta=paint[c] as f32-edge.reference[c] as f32;
            let corrected=(edge.original[c] as f32+delta*edge.coverage as f32/255.).round().clamp(0.,255.) as u8;
            p[c]=mul_alpha(corrected,a);
        }
    } else {
        for c in p { *c=mul_alpha(*c,edge.coverage); }
    }
}

fn mul_alpha(value: u8, alpha: u8) -> u8 {
    ((u16::from(value) * u16::from(alpha) + 127) / 255) as u8
}

fn straight_rgba(pixel: &[u8]) -> [u8;4] {
    let a = u16::from(pixel[3]);
    if a == 0 { return [0;4]; }
    let un = |c| ((u16::from(c)*255 + a/2)/a).min(255) as u8;
    [un(pixel[0]), un(pixel[1]), un(pixel[2]), pixel[3]]
}

fn source_over(dst: &mut [u8], src: &[u8]) {
    let inverse = 255 - src[3];
    for i in 0..4 {
        dst[i] = src[i].saturating_add(mul_alpha(dst[i], inverse));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_color_and_flood_match_dense_reference_with_cross_tile_fringe(){
        let mut pix=tiny_skia::Pixmap::new(260,4).unwrap();
        for (x,y,c) in [(126,1,[255,0,0,255]),(127,1,[255,0,0,255]),(128,1,[128,0,127,255]),
            (129,1,[0,0,255,255]),(250,2,[255,0,0,255])]{
            let i=(y*260+x)*4;
            pix.data_mut()[i..i+4].copy_from_slice(&c);
        }
        let image=crate::raster_tiles::RgbaTiles::from_pixmap(&pix).unwrap();
        let mut dense=PixelSelection::empty(260,4).unwrap();
        let mut sparse=dense.clone();
        for seed in [(127,1),(0,0)]{
            assert!(dense.select_smart_color(pix.data(),seed,8,true));
            sparse.select_sparse_smart_color(&image,seed,8,true).unwrap();
            assert_eq!(sparse,dense);
        }
        assert!(dense.select_connected_color(pix.data(),(127,1),0));
        sparse.select_sparse_connected_color(&image,(127,1),0).unwrap();
        assert_eq!(sparse,dense);
        assert!(!sparse.contains(250,2));
        dense.select_smart_color(pix.data(),(127,1),8,true);
        sparse.select_sparse_smart_color(&image,(127,1),8,true).unwrap();
        let mut a=vec![0;260*4*4];let mut b=a.clone();
        dense.paint_color(&mut a,[0,255,0,255]);
        sparse.visit_paint_pixels([0,255,0,255],|i,p|{b[i*4..i*4+4].copy_from_slice(&p);Ok(())}).unwrap();
        assert_eq!(a,b);
    }
    #[test]
    fn large_sparse_color_complement_and_flood_budget_are_transactional(){
        let (w,h)=(7680,4320);
        let mut image=crate::raster_tiles::RgbaTiles::new(w,h).unwrap();
        for (x,y) in [(127,128),(128,128),(7679,4319)]{
            image.replace(y as usize*w as usize+x as usize,[255,0,0,255]).unwrap();
        }
        let mut s=PixelSelection::empty(w,h).unwrap();
        s.select_sparse_smart_color(&image,(127,128),0,true).unwrap();
        assert_eq!(s.count(),3);
        s.select_sparse_connected_color(&image,(127,128),0).unwrap();
        assert_eq!(s.count(),2);
        let before=s.clone();
        assert!(s.select_sparse_connected_color(&image,(0,0),0).is_err());
        assert_eq!(s,before);
        s.select_sparse_smart_color(&image,(0,0),0,true).unwrap();
        assert_eq!(s.count(),w as usize*h as usize-3);
        assert!(s.contains(7678,4319)&&!s.contains(7679,4319));
    }
    #[test]
    fn packed_ranges_match_boolean_reference_across_words_and_tail(){
        let mut p=PackedMask::new(197).unwrap();
        let mut reference=vec![false;197];
        for (start,end,value) in [(0,197,true),(63,65,false),(64,128,true),(127,193,false),
            (0,1,false),(196,197,false),(130,131,true),(0,0,true),(64,64,false)]{
            p.set_range(start,end,value);
            reference[start..end].fill(value);
            assert_eq!(p.count(),reference.iter().filter(|&&v|v).count());
            assert_eq!(p.ones().collect::<Vec<_>>(),reference.iter().enumerate().filter_map(|(i,&v)|v.then_some(i)).collect::<Vec<_>>());
            for l in (0..197).step_by(7){
                for r in (l..=197).step_by(11){
                    assert_eq!(p.any_range(l,r),reference[l..r].iter().any(|&v|v));
                }
            }
        }
        assert!(!p.get(197));
        p.clear();assert_eq!(p.count(),0);
    }
    #[test]
    fn large_manual_mask_exact_lasso_clip_intersection_and_translation(){
        let (w,h)=(7680,4320);
        let mut mask=PixelSelection::empty(w,h).unwrap();
        assert_eq!(mask.selected.words.len()*8,4_147_200);
        assert!(!PixelSelection::supports_dense(w,h));
        assert!(PixelSelection::empty(8192,8192).is_some());
        assert!(PixelSelection::empty(8193,1).is_none());
        assert!(mask.edit_polygon(&[(126.,127.),(131.,127.),(131.,130.),(126.,130.)],EditMode::Replace));
        assert!(mask.edit_polygon(&[(7678.,4318.),(7680.,4318.),(7680.,4320.),(7678.,4320.)],EditMode::Add));
        assert_eq!(mask.count(),19);
        assert!(mask.edit_polygon(&[(127.,128.),(129.,128.),(129.,129.),(127.,129.)],EditMode::Subtract));
        assert_eq!(mask.count(),17);
        let mut crop=[255u8;20];
        assert!(mask.clip_crop(&mut crop,(126,128),(5,1),false));
        assert_eq!(crop,[255,255,255,255,0,0,0,0,0,0,0,0,255,255,255,255,255,255,255,255]);
        let before=mask.clone();
        assert!(!mask.select_connected_color(&[0;4],(0,0),0));
        assert_eq!(mask,before);
        let (pw,ph,rgba)=mask.preview_rgba([255,0,0]);
        assert_eq!((pw,ph),(1920,1080));
        assert!(rgba[(1079*pw+1919)*4+3]>0);
        mask.translate_mask(1,1);
        assert_eq!(mask.count(),14);
        assert!(mask.contains(127,128)&&mask.contains(7679,4319));
        assert!(!mask.contains(126,127));
        let mut other=PixelSelection::empty(w,h).unwrap();
        other.edit_polygon(&[(127.,128.),(132.,128.),(132.,131.),(127.,131.)],EditMode::Replace);
        assert!(mask.intersect(&other));assert_eq!(mask.count(),13);
    }
    #[test]
    fn same_color_selects_disconnected_islands_and_not_other_colors() {
        let rgba = [255,0,0,255, 0,0,255,255, 255,0,0,255, 0,0,0,0];
        let mut s = PixelSelection::empty(4,1).unwrap();
        assert!(s.select_color(&rgba,(0,0),0,EditMode::Replace));
        assert_eq!(s.count(),2);
        assert!(s.contains(0,0) && s.contains(2,0));
        assert!(!s.contains(1,0) && !s.contains(3,0));
    }

    #[test]
    fn smart_selection_recovers_antialiased_red_blue_edge_without_covering_outline() {
        let rgba=[255,0,0,255, 255,0,0,255, 128,0,127,255, 0,0,255,255, 0,0,255,255];
        let mut s=PixelSelection::empty(5,1).unwrap();
        assert!(s.select_smart_color(&rgba,(0,0),8,true));
        assert_eq!(s.count(),3);
        assert!(s.contains(2,0)); assert!(!s.contains(3,0));
        let mut paint=[0u8;20];s.paint_color(&mut paint,[0,255,0,255]);
        assert_eq!(&paint[0..4],&[0,255,0,255]);
        assert_eq!(&paint[8..12],&[0,128,127,255]);
        assert_eq!(&paint[12..16],&[0,0,0,0]);
        let mut brush=[0,255,0,255].repeat(5);
        assert!(s.clip_brush_crop(&mut brush,(0,0),(5,1)));
        assert_eq!(brush,paint);
    }

    #[test]
    fn smart_selection_recovers_real_antialiased_circle_edges() {
        use tiny_skia::{Pixmap,Paint,PathBuilder,Transform,FillRule};
        let mut source=Pixmap::new(64,64).unwrap();
        source.fill(tiny_skia::Color::from_rgba8(0,0,255,255));
        let mut pb=PathBuilder::new();
        pb.push_circle(32.25,32.25,19.4);
        let path=pb.finish().unwrap();
        let mut paint=Paint::default();
        paint.anti_alias=true;
        paint.set_color_rgba8(255,0,0,255);
        source.fill_path(&path,&paint,FillRule::Winding,Transform::identity(),None);
        let mut old=PixelSelection::empty(64,64).unwrap();
        old.select_color(source.data(),(32,32),8,EditMode::Replace);
        let mut smart=PixelSelection::empty(64,64).unwrap();
        smart.select_smart_color(source.data(),(32,32),8,true);
        assert!(smart.count()>old.count(),"circle should recover mixed edge pixels");
        let mut result=source.data().to_vec();
        smart.paint_color(&mut result,[0,255,0,255]);
        let mut recovered=0;
        for (i,p) in source.data().chunks_exact(4).enumerate() {
            let q=&result[i*4..i*4+4];
            if p[0]==0 { assert_eq!(q,p,"solid blue contour must stay unchanged"); }
            if p[0]>0 && p[2]>0 && !old.selected.get(i) && smart.selected.get(i) {
                assert!(q[0]<=2,"recovered edge must not retain red");
                assert!(q[1].abs_diff(p[0])<=2);
                assert!(q[2].abs_diff(p[2])<=2);
                recovered+=1;
            }
        }
        assert!(recovered>20);
    }

    #[test]
    fn smart_selection_does_not_bridge_a_solid_one_pixel_outline() {
        let rgba=[255,0,0,255, 0,0,255,255, 255,0,0,255, 0,255,0,255];
        let mut s=PixelSelection::empty(4,1).unwrap();
        s.select_smart_color(&rgba,(0,0),8,true);
        assert_eq!(s.count(),2);
        assert!(!s.contains(1,0) && !s.contains(3,0));
    }

    #[test]
    fn smart_selection_recovers_diagonal_edges_and_keeps_manual_subtract() {
        let mut rgba=[0,0,255,255].repeat(9);
        rgba[0..4].copy_from_slice(&[255,0,0,255]);
        rgba[16..20].copy_from_slice(&[64,0,191,255]);
        let mut s=PixelSelection::empty(3,3).unwrap();
        s.select_smart_color(&rgba,(0,0),8,true);
        assert!(s.contains(1,1));
        s.edit_polygon(&[(1.,1.),(2.,1.),(2.,2.),(1.,2.)],EditMode::Subtract);
        assert!(!s.contains(1,1)); assert!(s.smart_edges.is_empty());
    }

    #[test]
    fn raster_flood_selects_only_the_connected_island() {
        let rgba=[255,0,0,255,0,0,255,255,255,0,0,255];
        let mut s=PixelSelection::empty(3,1).unwrap();
        assert!(s.select_connected_color(&rgba,(0,0),0));
        assert_eq!(s.count(),1);
        assert!(!s.contains(2,0));
    }

    #[test]
    fn transparent_pixels_are_distinct_from_opaque_black() {
        let rgba = [0,0,0,0, 0,0,0,255];
        let mut s = PixelSelection::empty(2,1).unwrap();
        assert!(s.select_color(&rgba,(0,0),255,EditMode::Replace));
        assert_eq!(s.count(),1);
    }

    #[test]
    fn manual_polygon_can_add_and_subtract_without_erasing_other_islands() {
        let mut s = PixelSelection::empty(6,6).unwrap();
        let square = |x:f32,y:f32| [(x,y),(x+2.,y),(x+2.,y+2.),(x,y+2.)];
        assert!(s.edit_polygon(&square(0.,0.),EditMode::Replace));
        assert!(s.edit_polygon(&square(4.,4.),EditMode::Add));
        assert_eq!(s.count(),8);
        assert!(s.edit_polygon(&square(0.,0.),EditMode::Subtract));
        assert_eq!(s.count(),4);
        assert!(s.contains(5,5));
    }

    #[test]
    fn concave_polygon_does_not_select_empty_notch() {
        let mut s = PixelSelection::empty(5,5).unwrap();
        assert!(s.edit_polygon(&[(0.,0.),(5.,0.),(5.,2.),(2.,2.),(2.,5.),(0.,5.)],EditMode::Replace));
        assert_eq!(s.count(),16);
        assert!(!s.contains(4,4));
    }

    #[test]
    fn painting_only_changes_selected_pixels() {
        let mut s = PixelSelection::empty(2,1).unwrap();
        s.edit_polygon(&[(0.,0.),(1.,0.),(1.,1.),(0.,1.)],EditMode::Replace);
        let mut rgba = [0u8;8];
        assert!(s.paint_color(&mut rgba,[255,0,0,128]));
        assert_eq!(rgba,[128,0,0,128,0,0,0,0]);
        let mut brush = [255u8;8];
        assert!(s.clip_paint(&mut brush));
        assert_eq!(brush,[255,255,255,255,0,0,0,0]);
    }

    #[test]
    fn moving_overlapping_region_preserves_source_and_selection() {
        let mut s = PixelSelection::empty(4,1).unwrap();
        s.edit_polygon(&[(0.,0.),(2.,0.),(2.,1.),(0.,1.)],EditMode::Replace);
        let mut rgba = [255,0,0,255, 0,255,0,255, 0,0,255,255, 0,0,0,0];
        assert!(s.translate(&mut rgba,1,0));
        assert_eq!(rgba,[0,0,0,0, 255,0,0,255, 0,255,0,255, 0,0,0,0]);
        assert!(s.contains(1,0) && s.contains(2,0) && !s.contains(0,0));
    }

    #[test]
    fn cropped_brush_mask_clips_at_canvas_offset_and_can_invert() {
        let mut s=PixelSelection::empty(4,4).unwrap();
        s.edit_polygon(&[(2.,2.),(3.,2.),(3.,3.),(2.,3.)],EditMode::Replace);
        let mut paint=[255u8;16];let mut rest=paint;
        assert!(s.clip_crop(&mut paint,(1,2),(2,2),false));
        assert_eq!(paint,[0,0,0,0,255,255,255,255,0,0,0,0,0,0,0,0]);
        assert!(s.clip_crop(&mut rest,(1,2),(2,2),true));
        assert_eq!(rest,[255,255,255,255,0,0,0,0,255,255,255,255,255,255,255,255]);
        s.translate_mask(-1,1);
        assert!(s.contains(1,3)); assert_eq!(s.count(),1);
    }

    #[test]
    fn invalid_sizes_and_buffers_leave_existing_selection_unchanged() {
        assert!(PixelSelection::empty(u32::MAX,u32::MAX).is_none());
        let mut s = PixelSelection::empty(2,2).unwrap();
        s.edit_polygon(&[(0.,0.),(1.,0.),(1.,1.),(0.,1.)],EditMode::Replace);
        let before = s.clone();
        assert!(!s.select_color(&[0;4],(0,0),0,EditMode::Replace));
        assert_eq!(s,before);
        assert!(!s.edit_polygon(&[(f32::NAN,0.),(1.,0.),(0.,1.)],EditMode::Replace));
        assert_eq!(s,before);
    }
}
