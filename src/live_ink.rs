//! Bounded, replaceable previews. They never enter history or the document.
use crate::project::{AniProject, Stroke, StrokePoint};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
const LIMIT: usize = 96;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Preview {
    layer: usize,
    #[serde(default)]
    layer_key: u64,
    frame: usize,
    color: [u8; 4],
    width: f32,
    points: Vec<[f32; 2]>,
}

fn sample(points: &[StrokePoint]) -> Vec<[f32; 2]> {
    let n = points.len().min(LIMIT);
    // Keep a high resolution nib even after thousands of tablet samples.
    // Older points stay bounded by the existing wire budget.
    let tail = if points.len() > LIMIT { 16 } else { 0 };
    let prefix = n - tail;
    (0..n)
        .map(|i| {
            let index = if i < prefix {
                i * (points.len() - tail - 1) / (prefix - 1).max(1)
            } else {
                points.len() - n + i
            };
            let p = &points[index];
            [p.x, p.y]
        })
        .collect()
}

impl Preview {
    pub fn valid(&self) -> bool {
        self.layer < 256
            && (1..=20000).contains(&self.frame)
            && (0.01..=4096.).contains(&self.width)
            && (1..=LIMIT).contains(&self.points.len())
            && self.points.iter().flatten().all(|x| x.abs() <= 65536.)
    }
    fn target<'a>(&self, doc: &'a AniProject) -> Option<&'a crate::Layer> {
        if self.layer_key == 0 {
            return doc.layers.get(self.layer);
        }
        doc.layers.iter().find(|l| l.room_key == self.layer_key)
    }
    pub fn paint(
        &self,
        doc: &AniProject,
        frame: usize,
        painter: &egui::Painter,
        scale: f32,
        to_screen: &impl Fn(egui::Pos2) -> egui::Pos2,
    ) {
        let Some(layer) = self.target(doc) else {
            return;
        };
        if !layer.visible || frame != self.frame {
            return;
        }
        let [r, g, b, a] = layer.effect.apply_rgba(self.color);
        let color =
            egui::Color32::from_rgba_unmultiplied(r, g, b, (a as f32 * layer.opacity) as u8);
        let pts: Vec<_> = self
            .points
            .iter()
            .map(|[x, y]| to_screen(egui::pos2(*x, *y)))
            .collect();
        let w = (self.width * scale).clamp(0.5, 2048.);
        if pts.len() == 1 {
            painter.circle_filled(pts[0], w * 0.5, color);
        } else {
            painter.add(egui::Shape::line(pts, egui::Stroke::new(w, color)));
        }
    }
}

#[derive(Default)]
pub struct Sender {
    last: Option<Preview>,
    sent: Option<Instant>,
}
impl Sender {
    pub fn next(
        &mut self,
        layer: usize,
        layer_key: u64,
        frame: usize,
        stroke: Option<&Stroke>,
        now: Instant,
    ) -> Option<Option<Preview>> {
        let Some(s) = stroke.filter(|s| !s.points.is_empty()) else {
            self.sent = None;
            return self.last.take().map(|_| None);
        };
        let elapsed = self
            .sent
            .map_or(Duration::MAX, |t| now.saturating_duration_since(t));
        if elapsed < Duration::from_millis(40) {
            return None;
        }
        let mut color = s.color;
        color[3] = (color[3] as f32 * s.opacity.clamp(0., 1.)) as u8;
        let p = Preview {
            layer,
            layer_key,
            frame,
            color,
            width: s.base_width,
            points: sample(&s.points),
        };
        if !p.valid() || (elapsed < Duration::from_secs(1) && self.last.as_ref() == Some(&p)) {
            return None;
        }
        self.sent = Some(now);
        self.last = Some(p.clone());
        Some(Some(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn brush_preview_follows_layer_reordering_and_vanishes_on_deletion() {
        let mut doc = AniProject::default();
        doc.layers.push(doc.layers[0].clone());
        crate::owned_layers::start(&mut doc);
        let key = doc.layers[0].room_key;
        let preview = Preview {
            layer: 0,
            layer_key: key,
            frame: 1,
            width: 2.,
            color: [0; 4],
            points: vec![[0., 0.]],
        };
        doc.layers.swap(0, 1);
        assert_eq!(preview.target(&doc).unwrap().room_key, key);
        doc.layers.pop();
        assert!(preview.target(&doc).is_none());
        let mut json = serde_json::to_value(preview).unwrap();
        json.as_object_mut().unwrap().remove("layer_key");
        assert_eq!(
            serde_json::from_value::<Preview>(json)
                .unwrap()
                .target(&doc),
            doc.layers.first()
        );
    }
    #[test]
    fn preview_has_bounded_payload_keeps_endpoints_and_clears_immediately() {
        let mut s: Stroke = serde_json::from_str("{}").unwrap();
        s.points = (0..20000)
            .map(|i| StrokePoint {
                x: i as f32,
                y: 1.,
                pressure: 1.,
            })
            .collect();
        let mut tx = Sender::default();
        let now = Instant::now();
        let p = tx.next(0, 0, 1, Some(&s), now).unwrap().unwrap();
        assert_eq!(p.points.len(), LIMIT);
        assert_eq!(p.points[0][0], 0.);
        assert_eq!(p.points.last().unwrap()[0], 19999.);
        assert_eq!(p.points[LIMIT - 2][0], 19998.);
        assert_eq!(tx.next(0, 0, 1, Some(&s), now), None);
        assert_eq!(tx.next(0, 0, 1, None, now), Some(None));
        assert_eq!(tx.next(0, 0, 1, None, now), None);
        assert!(tx.next(0, 0, 1, Some(&s), now).is_some());
    }
}
