//! Shared Windows resource, taskbar and launcher mark. Rasterize in logical
//! coordinates with four samples per pixel to keep small icons crisp.
pub fn pixels(size:u32)->Vec<u8>{
    let mut out=Vec::with_capacity((size*size*4) as usize);
    for y in 0..size {
        for x in 0..size {
            let mut color=[0u32;3];
            let mut n=0;
            for (dx,dy) in [(0.25,0.25),(0.25,0.75),(0.75,0.25),(0.75,0.75)] {
                let x=(x as f32+dx)*64./size as f32-32.;
                let y=(y as f32+dy)*64./size as f32-32.;
                let radius=(x.abs()-17.).max(0.).hypot((y.abs()-17.).max(0.));
                if radius>13. {continue;}
                let t=(y+x+60.)/120.;
                let u=(x+y)*std::f32::consts::FRAC_1_SQRT_2;
                let v=(y-x)*std::f32::consts::FRAC_1_SQRT_2;
                let bar=|offset:f32,length:f32,thickness:f32| {
                    ((u.abs()-length).max(0.)).hypot(v-offset)<=thickness
                };
                let rgb=if bar(0.,17.,4.3) {
                    [255,(229.-56.*t) as u32,57]
                } else if bar(10.,9.,1.9) || bar(-10.,9.,1.9) {
                    [96,206,255]
                } else if radius>12. { [65,86,120] }
                else {[(37.-22.*t) as u32,(52.-30.*t) as u32,(83.-46.*t) as u32]};
                for i in 0..3 {color[i]+=rgb[i];}
                n+=1;
            }
            for channel in color {out.push((channel/n.max(1)) as u8);}
            out.push((255*n/4) as u8);
        }
    }
    out
}
