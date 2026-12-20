//! egui fades areas in. Retain their last small paint list briefly on close,
//! with no widgets, input targets, or additional drawing when idle.
use egui::{epaint::ClippedShape, Color32, Context, LayerId, Order};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
#[derive(Default)]
struct Overlay {
    closed_at: Option<f64>,
    shapes: Vec<ClippedShape>,
}
pub fn install(ctx: &Context) {
    let memory = Mutex::new(HashMap::<LayerId, Overlay>::new());
    ctx.on_end_pass(
        "Stick menus",
        Arc::new(move |ctx| {
            let duration = (ctx.style().animation_time as f64 * 0.7).min(0.16);
            if duration <= 0. {
                return;
            }
            let now = ctx.input(|i| i.time);
            let ids = ctx.memory(|m| {
                m.layer_ids()
                    .filter(|id| {
                        matches!(id.order, Order::Middle | Order::Foreground)
                            && m.areas().is_visible(id)
                    })
                    .collect::<Vec<_>>()
            });
            let Ok(mut overlays) = memory.lock() else {
                return;
            };
            let mut animate = false;
            ctx.graphics_mut(|g| {
                for id in &ids {
                    let Some(list) = g.get(*id).filter(|l| !l.is_empty()) else {
                        continue;
                    };
                    if list.all_entries().len() > 1200 {
                        overlays.remove(id);
                        continue;
                    }
                    let entry = overlays.entry(*id).or_default();
                    entry.closed_at = None;
                    entry.shapes.clear();
                    entry.shapes.extend(list.all_entries().cloned());
                }
                overlays.retain(|id, overlay| {
                    if g.get(*id).is_some_and(|l| !l.is_empty()) {
                        return true;
                    }
                    let elapsed = now - *overlay.closed_at.get_or_insert(now);
                    if elapsed >= duration {
                        return false;
                    }
                    let alpha = (1. - (elapsed / duration) as f32).powi(2);
                    let delta = egui::vec2(0., -5. * (1. - alpha));
                    let list = g.entry(*id);
                    for item in &overlay.shapes {
                        let mut shape = item.shape.clone();
                        shape.translate(delta);
                        egui::epaint::shape_transform::adjust_colors(&mut shape, move |color| {
                            if *color != Color32::PLACEHOLDER {
                                *color = color.gamma_multiply(alpha);
                            }
                        });
                        list.add(item.clip_rect.translate(delta), shape);
                    }
                    animate = true;
                    true
                });
            });
            if animate {
                ctx.request_repaint();
            }
        }),
    );
}
