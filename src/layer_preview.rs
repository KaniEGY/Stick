//! Offscreen group opacity. Use the export rasterizer, then compare its real
//! premultiplied pixels so erases, complex tips and transforms invalidate the
//! correct region too. A held frame with unchanged symbols needs no raster.
use crate::{exporter, AniProject, FrameData, Layer, LayerEffectPreset, Stroke};
use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use std::{collections::HashMap, sync::Arc};
use tiny_skia::Pixmap;

pub(crate) struct LayerPreviewCacheEntry {
    effect: LayerEffectPreset,
    background: Option<[u8; 4]>,
    data: Arc<FrameData>,
    symbol_strokes: Vec<Option<Vec<Stroke>>>,
    texture: TextureHandle,
    // Empty rows allocate no pixel storage. The preview slot budget in the
    // editor bounds the worst case at 64 MiB across dense layers.
    rows: Vec<Box<[u8]>>,
    #[cfg(test)]
    pub(crate) revision: u64,
}

#[derive(Clone, Copy)]
struct Region {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

fn update_rows(rows: &mut [Box<[u8]>], map: &Pixmap) -> Option<Region> {
    let w = map.width() as usize;
    let clear = vec![0u8; w * 4];
    let mut area = Region {
        left: w,
        right: 0,
        top: rows.len(),
        bottom: 0,
    };
    for (y, (row, slot)) in map.data().chunks_exact(w * 4).zip(rows).enumerate() {
        let prior = if slot.is_empty() {
            &clear[..]
        } else {
            &slot[..]
        };
        if prior == row {
            continue;
        }
        // Compare runs of 32 pixels instead of testing individual channels.
        // The last, short run also participates on odd canvas widths.
        let mut runs = row.chunks(128).zip(prior.chunks(128)).enumerate();
        let Some((first, _)) = runs.find(|(_, (a, b))| a != b) else {
            continue;
        };
        let last = runs
            .rfind(|(_, (a, b))| a != b)
            .map_or(first, |(index, _)| index);
        area.left = area.left.min(first * 32);
        area.right = area.right.max(((last + 1) * 32).min(w));
        area.top = area.top.min(y);
        area.bottom = y + 1;
        if row == clear {
            *slot = Box::default();
        } else if slot.is_empty() {
            *slot = row.into();
        } else {
            slot.copy_from_slice(row);
        }
    }
    (area.bottom > 0).then_some(area)
}

fn image(map: &Pixmap, area: Region) -> ColorImage {
    let width = map.width() as usize;
    let size = [area.right - area.left, area.bottom - area.top];
    let mut pixels = Vec::with_capacity(size[0] * size[1]);
    for y in area.top..area.bottom {
        let start = width * y + area.left;
        pixels.extend(
            map.pixels()[start..start + size[0]]
                .iter()
                .map(|p| match p.alpha() {
                    0 => Color32::TRANSPARENT,
                    255 => Color32::from_rgb(p.red(), p.green(), p.blue()),
                    a => {
                        // tiny-skia and egui premultiply in different color spaces.
                        let c = p.demultiply();
                        Color32::from_rgba_unmultiplied(c.red(), c.green(), c.blue(), a)
                    }
                }),
        );
    }
    ColorImage { size, pixels }
}

// Ordinary painting appends to the last visible cel. Reuse its exact
// premultiplied pixels and draw only the suffix. For reordered content,
// media, text, symbols or effects the full rasterizer remains authoritative.
fn append_ink(
    old: &LayerPreviewCacheEntry,
    layer: &Layer,
    data: &FrameData,
    size: [usize; 2],
) -> Option<Pixmap> {
    let plain = |f: &FrameData| {
        f.media_items.is_empty() && f.text_items.is_empty() && f.symbol_instances.is_empty()
    };
    if layer.effect != LayerEffectPreset::None
        || old.effect != layer.effect
        || old.background != layer.background
        || !plain(&old.data)
        || !plain(data)
        || old.data.strokes.len() >= data.strokes.len()
        || !data.strokes.starts_with(&old.data.strokes)
    {
        return None;
    }
    let mut map = Pixmap::new(size[0] as u32, size[1] as u32)?;
    for (row, saved) in map.data_mut().chunks_exact_mut(size[0] * 4).zip(&old.rows) {
        if !saved.is_empty() {
            row.copy_from_slice(saved);
        }
    }
    for stroke in &data.strokes[old.data.strokes.len()..] {
        exporter::draw_skia_stroke(&mut map, stroke, tiny_skia::Transform::identity());
    }
    Some(map)
}

pub(crate) fn composited_layer_preview(
    cache: &mut HashMap<usize, LayerPreviewCacheEntry>,
    project: &AniProject,
    layer: &Layer,
    layer_index: usize,
    frame_index: usize,
    data: &FrameData,
    ctx: &egui::Context,
) -> Option<TextureHandle> {
    let size = [
        project.width.max(1) as usize,
        project.height.max(1) as usize,
    ];
    let symbols = |instance: &crate::project::SymbolInstance| {
        project
            .library_symbols
            .get(&instance.symbol_name)
            .map(|symbol| project.evaluate_symbol_strokes(symbol, frame_index))
    };
    let entry = cache
        .get_mut(&layer_index)
        .filter(|e| e.texture.size() == size);
    if let Some(e) = entry.as_deref() {
        if e.effect == layer.effect
            && e.background == layer.background
            && (std::ptr::eq(&*e.data, data) || &*e.data == data)
            && e.symbol_strokes.len() == data.symbol_instances.len()
            && e.symbol_strokes
                .iter()
                .zip(&data.symbol_instances)
                .all(|(old, instance)| old.as_deref() == symbols(instance))
        {
            return Some(e.texture.clone());
        }
    }
    let map = entry
        .as_deref()
        .and_then(|old| append_ink(old, layer, data, size))
        .or_else(|| exporter::render_layer_pixmap(project, layer, data, frame_index))?;
    let symbol_strokes = data
        .symbol_instances
        .iter()
        .map(|i| symbols(i).map(<[Stroke]>::to_vec))
        .collect();
    let data = layer
        .keyframes
        .by_number()
        .range(..=frame_index)
        .next_back()
        .map(|(_, key)| key)
        .filter(|key| std::ptr::eq(key.as_ref(), data))
        .cloned()
        .unwrap_or_else(|| Arc::new(data.clone()));

    if let Some(e) = entry {
        if let Some(area) = update_rows(&mut e.rows, &map) {
            e.texture.set_partial(
                [area.left, area.top],
                image(&map, area),
                TextureOptions::LINEAR,
            );
        }
        e.effect = layer.effect;
        e.background = layer.background;
        e.data = data;
        e.symbol_strokes = symbol_strokes;
        #[cfg(test)]
        {
            e.revision += 1;
        }
        return Some(e.texture.clone());
    }

    let mut rows = vec![Box::default(); size[1]];
    update_rows(&mut rows, &map);
    let texture = ctx.load_texture(
        format!("stick_composited_layer_{layer_index}"),
        image(
            &map,
            Region {
                left: 0,
                top: 0,
                right: size[0],
                bottom: size[1],
            },
        ),
        TextureOptions::LINEAR,
    );
    cache.insert(
        layer_index,
        LayerPreviewCacheEntry {
            effect: layer.effect,
            background: layer.background,
            data,
            symbol_strokes,
            texture: texture.clone(),
            rows,
            #[cfg(test)]
            revision: 1,
        },
    );
    Some(texture)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    #[test]
    fn partial_upload_matches_export_after_append_replace_clear_and_effect_change() {
        let ctx = egui::Context::default();
        let mut cache = HashMap::new();
        let mut p = AniProject::default();
        p.width = 259;
        p.height = 165;
        let mut cel = FrameData::default();
        let mut canvas = ColorImage::new([259, 165], Color32::TRANSPARENT);
        let mut id = None;
        let stroke = |x| {
            let mut s = crate::build_geometric_stroke(
                crate::GeometricShapeKind::StraightLine,
                pos2(x, 3.),
                pos2(x + 24., 32.),
                [72, 12, 184, 160],
                7.,
            );
            s.is_vector = false;
            s
        };
        for step in 0..9 {
            match step {
                0 => cel.strokes.push(stroke(1.)),
                1 => cel.strokes.push(stroke(225.)),
                2 => {} // cached hold
                3 => cel.strokes = vec![stroke(253.)],
                4 => cel.strokes.clear(),
                5 => p.layers[0].background = Some([177, 123, 99, 108]),
                6 => cel.strokes.push(stroke(127.)),
                7 => cel.strokes.push(stroke(131.)),
                _ => p.layers[0].effect = LayerEffectPreset::Monochrome,
            }
            let layer = &p.layers[0];
            let output = ctx.run(Default::default(), |ctx| {
                let t = composited_layer_preview(&mut cache, &p, layer, 0, 1, &cel, ctx).unwrap();
                assert_eq!(*id.get_or_insert(t.id()), t.id());
            });
            let changes: Vec<_> = output
                .textures_delta
                .set
                .iter()
                .filter(|(k, _)| Some(*k) == id)
                .collect();
            assert_eq!(changes.len(), usize::from(step != 2));
            assert_eq!(cache[&0].revision, step + 1 - u64::from(step >= 2));
            for (_, delta) in changes {
                let egui::ImageData::Color(img) = &delta.image else {
                    panic!("Expected color data")
                };
                let [x, y] = delta.pos.unwrap_or_default();
                if step == 1 {
                    assert!(x > 128 && img.size[0] <= 67 && img.size[1] < 45);
                }
                for (dy, row) in img.pixels.chunks_exact(img.size[0]).enumerate() {
                    let start = (dy + y) * canvas.size[0] + x;
                    canvas.pixels[start..start + row.len()].copy_from_slice(row);
                }
            }
            let expected = exporter::render_layer_rgba(&p, layer, &cel, 1).unwrap();
            assert_eq!(
                canvas,
                ColorImage::from_rgba_unmultiplied(canvas.size, expected.as_raw()),
                "step {step}"
            );
        }
    }
}
