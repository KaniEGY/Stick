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
// Retained shapes outlive the window. Only the font atlas is guaranteed
// to be alive on the next paint pass. A nested image or a callback may
// refer to GPU resources the editor freed in this pass.
fn reusable(shape: &egui::Shape) -> bool {
    match shape {
        egui::Shape::Callback(_) => false,
        egui::Shape::Vec(items) => items.iter().all(reusable),
        _ => shape.texture_id() == egui::TextureId::default(),
    }
}
// egui-wgpu 0.29 destroys freed textures before submitting the render
// commands. Keep the last handle until a later frame, including when
// egui performs a second sizing pass in the same frame.
#[derive(Clone, Default)]
struct Retired(Vec<(u64, egui::TextureHandle)>);

pub fn retire(ctx: &Context, preview: egui::TextureHandle) {
    let after = ctx
        .cumulative_pass_nr()
        .saturating_add(ctx.options(|o| o.max_passes.get() as u64));
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Retired>(egui::Id::new("stick-retired"))
            .0
            .push((after, preview));
    });
    ctx.request_repaint();
}

// Read the drag handles before the window moves or closes. Resize edges
// extend *outside* area_rect and thus escape layer_id_at on their own.
pub fn window_bounds(ctx: &Context) -> Vec<egui::Rect> {
    let style = ctx.style();
    let margin = style
        .interaction
        .resize_grab_radius_corner
        .max(style.interaction.resize_grab_radius_side)
        + 1.;
    ctx.memory(|m| {
        m.layer_ids()
            .filter(|id| {
                matches!(id.order, Order::Middle | Order::Foreground) && m.areas().is_visible(id)
            })
            .filter_map(|id| m.area_rect(id.id))
            .map(|r| r.expand(margin))
            .collect()
    })
}

// Scrubbing, changing documents or drawing more ink than a cache can
// hold may evict a texture after painting its mesh in this pass.
type Painted = HashMap<egui::TextureId, egui::TextureHandle>;

pub fn pin(ctx: &Context, texture: &egui::TextureHandle) {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Painted>(egui::Id::new("stick-painted"))
            .entry(texture.id())
            .or_insert_with(|| texture.clone());
    });
}

pub fn install(ctx: &Context) {
    ctx.on_begin_pass(
        "Stick texture retirement",
        Arc::new(|ctx| {
            let now = ctx.cumulative_pass_nr();
            let pending = ctx.data_mut(|d| {
                d.get_temp_mut_or_default::<Painted>(egui::Id::new("stick-painted")).clear();
                let q = &mut d
                    .get_temp_mut_or_default::<Retired>(egui::Id::new("stick-retired"))
                    .0;
                q.retain(|(after, _)| now < *after);
                !q.is_empty()
            });
            if pending {
                ctx.request_repaint();
            }
        }),
    );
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
            // A captured pointer already schedules new paints. Do not duplicate
            // text meshes while dragging a panel or scrubbing a slider.
            if ctx.dragged_id().is_some() {
                overlays.clear();
                return;
            }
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
                    entry.shapes.extend(
                        list.all_entries()
                            .filter(|item| reusable(&item.shape))
                            .cloned(),
                    );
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
