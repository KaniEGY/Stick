//! Retained, pressure-sensitive texture dabs. Only the final expansion of
//! each tip runs on the GPU. The sampler, masks and export path remain shared.
use super::{BrushTipShape, Stroke, TextureBrush, SIZE};
use crate::brushes::{geometry_hash, same_geometry};
use eframe::{egui_wgpu, wgpu as w};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    sync::Arc,
};
use w::util::DeviceExt;

const SHADER: &str = include_str!("brush.wgsl");
const CACHE_BYTES: usize = 24 * 1024 * 1024;
const CACHE_ENTRIES: usize = 512;
const VIEW_LIMIT: usize = 256;
type Instance = [f32; 7];
type View = [f32; 12];

struct Geometry {
    buffer: w::Buffer,
    count: u32,
}
struct Entry {
    source: Stroke,
    geometry: Arc<Geometry>,
    bytes: usize,
    frame: u64,
}
struct Engine {
    device: Arc<w::Device>,
    queue: Arc<w::Queue>,
    format: w::TextureFormat,
    pipeline: Arc<w::RenderPipeline>,
    masks: HashMap<(u8, u8), Arc<w::BindGroup>>,
    views: HashMap<[u32; 12], Arc<w::BindGroup>>,
    geometry: HashMap<u64, Entry>,
    order: VecDeque<u64>,
    bytes: usize,
    frame: u64,
}
struct Draw {
    pipeline: Arc<w::RenderPipeline>,
    mask: Arc<w::BindGroup>,
    view: Arc<w::BindGroup>,
    geometry: Arc<Geometry>,
}
impl Draw {
    fn render(&self, pass: &mut w::RenderPass<'_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.mask, &[]);
        pass.set_bind_group(1, &self.view, &[]);
        pass.set_vertex_buffer(0, self.geometry.buffer.slice(..));
        pass.draw(0..6, 0..self.geometry.count);
    }
}
impl egui_wgpu::CallbackTrait for Draw {
    fn paint(
        &self,
        _: egui::epaint::PaintCallbackInfo,
        pass: &mut w::RenderPass<'static>,
        _: &egui_wgpu::CallbackResources,
    ) {
        self.render(pass)
    }
}

impl Engine {
    fn new(device: Arc<w::Device>, queue: Arc<w::Queue>, format: w::TextureFormat) -> Self {
        let shader = device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("Stick texture brush"),
            source: w::ShaderSource::Wgsl(SHADER.into()),
        });
        let attributes = w::vertex_attr_array![0=>Float32x2,1=>Float32x2,2=>Float32x2,3=>Float32];
        let pipeline = device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label: Some("Stick brush instances"),
            layout: None,
            vertex: w::VertexState {
                module: &shader,
                entry_point: "tip",
                compilation_options: Default::default(),
                buffers: &[w::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Instance>() as u64,
                    step_mode: w::VertexStepMode::Instance,
                    attributes: &attributes,
                }],
            },
            fragment: Some(w::FragmentState {
                module: &shader,
                entry_point: "paint",
                compilation_options: Default::default(),
                targets: &[Some(w::ColorTargetState {
                    format,
                    blend: Some(w::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: w::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            multisample: Default::default(),
            depth_stencil: None,
            multiview: None,
            cache: None,
        });
        Self {
            device,
            queue,
            format,
            pipeline: Arc::new(pipeline),
            masks: Default::default(),
            views: Default::default(),
            geometry: Default::default(),
            order: Default::default(),
            bytes: 0,
            frame: 0,
        }
    }

    fn mask(&mut self, brush: TextureBrush, tip: BrushTipShape) -> Arc<w::BindGroup> {
        self.masks
            .entry((brush as u8, tip as u8))
            .or_insert_with(|| {
                let tex = self.device.create_texture_with_data(
                    &self.queue,
                    &w::TextureDescriptor {
                        label: Some("Stick alpha tip"),
                        size: w::Extent3d {
                            width: SIZE as u32,
                            height: SIZE as u32,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: w::TextureDimension::D2,
                        format: w::TextureFormat::R8Unorm,
                        usage: w::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    },
                    w::util::TextureDataOrder::LayerMajor,
                    brush.mask(tip),
                );
                let sampler = self.device.create_sampler(&w::SamplerDescriptor {
                    mag_filter: w::FilterMode::Linear,
                    min_filter: w::FilterMode::Linear,
                    ..Default::default()
                });
                Arc::new(self.device.create_bind_group(&w::BindGroupDescriptor {
                    label: Some("Brush mask"),
                    layout: &self.pipeline.get_bind_group_layout(0),
                    entries: &[
                        w::BindGroupEntry {
                            binding: 0,
                            resource: w::BindingResource::TextureView(
                                &tex.create_view(&Default::default()),
                            ),
                        },
                        w::BindGroupEntry {
                            binding: 1,
                            resource: w::BindingResource::Sampler(&sampler),
                        },
                    ],
                }))
            })
            .clone()
    }
    fn view(&mut self, values: View) -> Arc<w::BindGroup> {
        let key = values.map(f32::to_bits);
        if let Some(group) = self.views.get(&key) {
            return group.clone();
        }
        if self.views.len() >= VIEW_LIMIT {
            self.views.clear();
        }
        let buffer = self
            .device
            .create_buffer_init(&w::util::BufferInitDescriptor {
                label: Some("Canvas and tint"),
                contents: bytemuck::cast_slice(&values),
                usage: w::BufferUsages::UNIFORM,
            });
        let group = Arc::new(self.device.create_bind_group(&w::BindGroupDescriptor {
            label: Some("Canvas view"),
            layout: &self.pipeline.get_bind_group_layout(1),
            entries: &[w::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        }));
        self.views.insert(key, group.clone());
        group
    }
    fn geometry(
        &mut self,
        brush: TextureBrush,
        stroke: &Stroke,
        retain: bool,
    ) -> Option<Arc<Geometry>> {
        let key = retain.then(|| geometry_hash(stroke));
        if let Some(entry) = key.and_then(|k| self.geometry.get_mut(&k)) {
            entry.frame = self.frame;
            // A collision always falls back to the original renderer.
            return same_geometry(&entry.source, stroke).then(|| entry.geometry.clone());
        }
        let mut dabs = Vec::<Instance>::new();
        brush.stamps(stroke, |d| {
            dabs.push([
                d.center[0],
                d.center[1],
                d.along[0],
                d.along[1],
                d.across[0],
                d.across[1],
                d.flow,
            ])
        });
        if dabs.is_empty() {
            return None;
        }
        let data = bytemuck::cast_slice(&dabs);
        let geometry = Arc::new(Geometry {
            buffer: self
                .device
                .create_buffer_init(&w::util::BufferInitDescriptor {
                    label: Some("Textured canvas stroke"),
                    contents: data,
                    usage: w::BufferUsages::VERTEX,
                }),
            count: dabs.len() as u32,
        });
        let bytes = data.len()
            + std::mem::size_of_val(stroke.points.as_slice())
            + std::mem::size_of::<Entry>();
        if let Some(k) = key.filter(|_| bytes <= CACHE_BYTES && (stroke.brush_texture_id.is_none() || crate::hybrid::pencil(stroke.brush_texture_id.as_deref()).is_some())) {
            while self.bytes + bytes > CACHE_BYTES || self.geometry.len() >= CACHE_ENTRIES {
                // Never evict another visible stroke to cache this one. Otherwise
                // 513 strokes in stable draw order would miss every frame.
                let Some(&old) = self.order.front() else {
                    break;
                };
                if self
                    .geometry
                    .get(&old)
                    .is_some_and(|e| e.frame == self.frame)
                {
                    return Some(geometry);
                }
                self.order.pop_front();
                if let Some(expired) = self.geometry.remove(&old) {
                    self.bytes -= expired.bytes;
                }
            }
            self.geometry.insert(
                k,
                Entry {
                    source: stroke.clone(),
                    geometry: geometry.clone(),
                    bytes,
                    frame: self.frame,
                },
            );
            self.order.push_back(k);
            self.bytes += bytes;
        }
        Some(geometry)
    }
    fn draw(
        &mut self,
        brush: TextureBrush,
        stroke: &Stroke,
        view: View,
        retain: bool,
    ) -> Option<Draw> {
        let geometry = self.geometry(brush, stroke, retain)?;
        Some(Draw {
            pipeline: self.pipeline.clone(),
            geometry,
            mask: self.mask(brush, stroke.tip_shape),
            view: self.view(view),
        })
    }
}

thread_local! {
    static ENGINE:RefCell<Option<Engine>>=const{RefCell::new(None)};
}

pub(crate) fn available()->bool{ENGINE.with(|v|v.borrow().is_some())}

pub(crate) fn begin(state: Option<&egui_wgpu::RenderState>, enabled: bool) {
    ENGINE.with(|e| {
        let mut current = e.borrow_mut();
        let Some(state) = state.filter(|s| {
            enabled
                && matches!(
                    s.target_format,
                    w::TextureFormat::Bgra8Unorm | w::TextureFormat::Rgba8Unorm
                )
        }) else {
            *current = None;
            return;
        };
        if let Some(e) = current.as_mut() {
            if Arc::ptr_eq(&e.device, &state.device) && e.format == state.target_format {
                e.frame = e.frame.wrapping_add(1);
                return;
            }
        }
        *current = Some(Engine::new(
            state.device.clone(),
            state.queue.clone(),
            state.target_format,
        ));
    })
}

fn transform(
    screen: egui::Rect,
    rgba: [u8; 4],
    to_screen: impl Fn(f32, f32) -> egui::Pos2,
) -> Option<View> {
    if !screen.is_positive() || !screen.is_finite() {
        return None;
    }
    let scale = egui::vec2(2. / screen.width(), -2. / screen.height());
    let origin = to_screen(0., 0.);
    let x = (to_screen(1024., 0.) - origin) / 1024. * scale;
    let y = (to_screen(0., 1024.) - origin) / 1024. * scale;
    let p = (origin - screen.center()) * scale;
    let [r, g, b, a] = rgba.map(|v| v as f32 / 255.);
    let view = [x.x, x.y, y.x, y.y, p.x, p.y, 0., 0., r, g, b, a];
    view.iter().all(|v| v.is_finite()).then_some(view)
}

pub(crate) fn preview(
    brush: TextureBrush,
    painter: &egui::Painter,
    stroke: &Stroke,
    rgba: [u8; 4],
    to_screen: impl Fn(f32, f32) -> egui::Pos2,
    retain: bool,
) -> bool {
    // Tiny strokes and swatches batch more efficiently in egui's mesh path.
    if stroke.points.len() < if retain { 8 } else { 64 } {
        return false;
    }
    let screen = painter.ctx().screen_rect();
    let Some(view) = transform(screen, rgba, to_screen) else {
        return false;
    };
    let draw = ENGINE.with(|e| e.borrow_mut().as_mut()?.draw(brush, stroke, view, retain));
    if let Some(draw) = draw {
        // Full viewport for the stage transform. egui applies the canvas scissor.
        painter.add(egui_wgpu::Callback::new_paint_callback(screen, draw));
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{KritaBrushPreset, StrokePoint};

    #[test]
    fn validates_shader_and_rotated_stage() {
        let module = naga::front::wgsl::parse_str(SHADER).unwrap();
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 500.));
        let v = transform(screen, [255, 128, 0, 255], |x, y| {
            egui::pos2(400. - 2. * y, 250. + 2. * x)
        })
        .unwrap();
        let p = egui::pos2(
            v[0] * 125. + v[2] * 200. + v[4],
            v[1] * 125. + v[3] * 200. + v[5],
        );
        assert!(p.distance(egui::pos2(-1., -1.)) < 0.0001);
        assert!(transform(screen, [255; 4], |_, _| egui::pos2(f32::NAN, 1.)).is_none());
    }

    fn readback(engine: &Engine, draw: &Draw) -> Vec<u8> {
        let device = &engine.device;
        let size = w::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        };
        let tex = device.create_texture(&w::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: engine.format,
            usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out = device.create_buffer(&w::BufferDescriptor {
            label: None,
            size: 64 * 256,
            usage: w::BufferUsages::MAP_READ | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: &tex.create_view(&Default::default()),
                    resolve_target: None,
                    ops: w::Operations {
                        load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                        store: w::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_scissor_rect(12, 0, 52, 64);
            draw.render(&mut pass);
        }
        encoder.copy_texture_to_buffer(
            tex.as_image_copy(),
            w::ImageCopyBuffer {
                buffer: &out,
                layout: w::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(64),
                },
            },
            size,
        );
        engine.queue.submit([encoder.finish()]);
        let slice = out.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(w::MapMode::Read, move |result| tx.send(result).unwrap());
        device.poll(w::Maintain::Wait);
        rx.recv().unwrap().unwrap();
        let bytes = slice.get_mapped_range().to_vec();
        out.unmap();
        bytes
    }
    #[test]
    fn render_and_read_pixels_when_adapter_requested() {
        if std::env::var_os("STICK_TEST_GPU").is_none() {
            return;
        }
        let adapter = pollster::block_on(
            w::Instance::default().request_adapter(&w::RequestAdapterOptions::default()),
        )
        .unwrap();
        eprintln!("Brush readback {:?}", adapter.get_info());
        let (device, queue) =
            pollster::block_on(adapter.request_device(&w::DeviceDescriptor::default(), None))
                .unwrap();
        let mut engine = Engine::new(
            Arc::new(device),
            Arc::new(queue),
            w::TextureFormat::Rgba8Unorm,
        );
        let mut s = Stroke {
            ink_id: 1,
            points: (0..24)
                .map(|i| StrokePoint {
                    x: 8. + 2. * i as f32,
                    y: 32.,
                    pressure: 1.,
                })
                .collect(),
            color: [240, 40, 10, 192],
            base_width: 18.,
            fill_color: None,
            brush_preset: KritaBrushPreset::Bristle,
            is_vector: false,
            opacity: 1.,
            brush_texture_id: None,
            tip_shape: BrushTipShape::Round,
        };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(64., 64.));
        let plain = transform(screen, s.color, egui::pos2).unwrap();
        let shifted = transform(screen, [0, 255, 0, 255], |x, y| egui::pos2(x, y - 10.)).unwrap();
        let mut families = 0;
        for (preset, _, _) in KritaBrushPreset::MENU {
            s.brush_preset = preset;
            let Some(brush) = TextureBrush::for_stroke(&s) else {
                continue;
            };
            families += 1;
            let first = engine.draw(brush, &s, plain, true).unwrap();
            let output = readback(&engine, &first);
            let mut reference = tiny_skia::Pixmap::new(64, 64).unwrap();
            brush.export(
                &mut reference,
                &s,
                s.color[3],
                tiny_skia::Transform::identity(),
            );
            let mut alpha = 0u64;
            let mut diff = 0u64;
            for (i, (p, r)) in output
                .chunks_exact(4)
                .zip(reference.data().chunks_exact(4))
                .enumerate()
            {
                if i % 64 < 12 {
                    assert_eq!(p, [0; 4]);
                    continue;
                }
                assert!(p[0] >= p[1] && p[1] >= p[2] && p[0] <= p[3]);
                alpha += p[3] as u64;
                diff += p[3].abs_diff(r[3]) as u64;
            }
            eprintln!("{preset:?} coverage={alpha} difference={diff}");
            assert!(
                alpha > 1000 && diff * 10 < alpha,
                "{preset:?} alpha coverage diverged"
            );
            let second = engine.draw(brush, &s, shifted, true).unwrap();
            assert!(Arc::ptr_eq(&first.geometry, &second.geometry));
            let moved = readback(&engine, &second);
            assert!(moved
                .chunks_exact(4)
                .skip(22 * 64)
                .take(64)
                .any(|p| p[1] > 0 && p[0] == 0));
            s.points[2].pressure = 0.1;
            let third = engine.draw(brush, &s, shifted, true).unwrap();
            assert!(!Arc::ptr_eq(&third.geometry, &second.geometry));
            s.points[2].pressure = 1.;
        }
        assert!(families >= 16);
        for i in 0..600 {
            s.points[0].x = i as f32 * 0.01;
            engine
                .draw(TextureBrush::for_stroke(&s).unwrap(), &s, plain, true)
                .unwrap();
        }
        assert!(engine.geometry.len() <= CACHE_ENTRIES && engine.bytes <= CACHE_BYTES);
        assert_eq!(engine.order.len(), engine.geometry.len());
        let oldest = *engine.order.front().unwrap();
        assert_eq!(
            engine.geometry[&oldest].source.brush_preset,
            KritaBrushPreset::Watercolor
        );
        engine.frame += 1;
        s.points[0].x = 42.;
        engine
            .draw(TextureBrush::for_stroke(&s).unwrap(), &s, plain, true)
            .unwrap();
        assert!(!engine.geometry.contains_key(&oldest));
    }
}
