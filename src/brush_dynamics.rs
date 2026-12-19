//! Filter pressure by path length in canvas units, independent of zoom, input
//! frequency and refresh rate. Persist only ordinary points for file compatibility.
use crate::project::StrokePoint;

pub struct Dynamics {
    pub smoothing: f32,
    pub taper: f32,
}

impl Default for Dynamics {
    fn default() -> Self { Self { smoothing: 0.32, taper: 0.0 } }
}

impl Dynamics {
    pub fn filter(&self, previous: &StrokePoint, point: &mut StrokePoint, width: f32) {
        if self.smoothing <= 0.0 || point.pressure == previous.pressure { return; }
        let distance = (point.x-previous.x).hypot(point.y-previous.y);
        let radius = width.clamp(3.0, 16.0) * self.smoothing;
        let weight = -(-distance / radius).exp_m1();
        point.pressure = previous.pressure + weight * (point.pressure-previous.pressure);
    }

    /// Shape the two ends once on pen-up. Preserve dots and the middle of
    /// short marks. Multiple samples per side are needed to resolve the curve.
    pub fn finish(&self, points: &mut [StrokePoint], width: f32) {
        if self.taper <= 0.0 || points.len() < 3 { return; }
        let distance = |a:&StrokePoint,b:&StrokePoint| (a.x-b.x).hypot(a.y-b.y);
        let length:f32 = points.windows(2).map(|p|distance(&p[0],&p[1])).sum();
        let reach = (width * 3.0).clamp(6.0,64.0).min(length * 0.4);
        if reach < 1.0 {return;}
        let mut position = 0.0;
        for i in 0..points.len() {
            if i>0 {position += distance(&points[i-1],&points[i]);}
            let t = (position.min(length-position)/reach).clamp(0.0,1.0);
            let curve = t*t*(3.0-2.0*t);
            points[i].pressure *= 1.0 - 0.92*self.taper.clamp(0.0,1.0)*(1.0-curve);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(x:f32,pressure:f32)->StrokePoint { StrokePoint{x,y:0.0,pressure} }

    #[test]
    fn pressure_step_is_bounded_and_sampling_independent() {
        let engine = Dynamics::default();
        let mut end = p(4.0,1.0);
        engine.filter(&p(0.0,0.1),&mut end,10.0);
        let mut prev=p(0.0,0.1);
        for i in 1..=8 {
            let mut next=p(i as f32/2.0,1.0);
            engine.filter(&prev,&mut next,10.0);
            assert!(next.pressure>prev.pressure && next.pressure<1.0);
            prev=next;
        }
        assert!((end.pressure-prev.pressure).abs()<1e-5);
    }

    #[test]
    fn tips_preserve_middle_taps_and_geometry() {
        let engine=Dynamics{smoothing:0.0,taper:1.0};
        let mut points=[p(0.0,1.0),p(2.0,1.0),p(10.0,0.8),p(18.0,1.0),p(20.0,1.0)];
        engine.finish(&mut points,8.0);
        assert!(points[0].pressure>0.0 && points[0].pressure<points[1].pressure);
        assert_eq!(points[1].pressure,points[3].pressure);
        assert_eq!(points[2].pressure,0.8);
        assert_eq!(points[4].x,20.0);
        let mut dot=[p(0.0,0.7)];
        engine.finish(&mut dot,8.0);
        assert_eq!(dot[0].pressure,0.7);
    }
}
