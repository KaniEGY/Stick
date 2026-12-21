// One instance is a pressure-shaped tip in canvas coordinates. Transform in
// the vertex shader so a pan, zoom, rotation or tint never rebuilds the dabs.
struct View {
    axes: vec4<f32>,
    offset: vec4<f32>,
    ink: vec4<f32>,
};
@group(0) @binding(0) var mask_tex: texture_2d<f32>;
@group(0) @binding(1) var tip_sampler: sampler;
@group(1) @binding(0) var<uniform> view: View;

struct DabVertex {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) ink: vec4<f32>,
};

@vertex
fn tip(@builtin(vertex_index) index: u32,
       @location(0) center: vec2<f32>, @location(1) along: vec2<f32>,
       @location(2) across: vec2<f32>, @location(3) flow: f32) -> DabVertex {
    var corners = array<vec2<f32>, 6>(
        vec2(0.,0.), vec2(1.,0.), vec2(1.,1.),
        vec2(0.,0.), vec2(1.,1.), vec2(0.,1.));
    let uv = corners[index];
    let p = center + along * (uv.x * 2. - 1.) + across * (uv.y * 2. - 1.);
    let ndc = view.axes.xy * p.x + view.axes.zw * p.y + view.offset.xy;
    let alpha = round(view.ink.a * flow * 255.) / 255.;
    return DabVertex(vec4(ndc,0.,1.), uv, vec4(view.ink.rgb, alpha));
}

@fragment
fn paint(input: DabVertex) -> @location(0) vec4<f32> {
    let alpha = textureSample(mask_tex, tip_sampler, input.uv).r * input.ink.a;
    return vec4(input.ink.rgb * alpha, alpha);
}
