// Compositor de MultiCast Studio
struct U {
    dst: vec4<f32>,    // x, y, w, h en píxeles del lienzo
    uv: vec4<f32>,     // u0, v0, u1, v1
    tint: vec4<f32>,   // multiplicador de color
    canvas: vec4<f32>, // ancho, alto, opacidad, 0
};

@group(0) @binding(0) var<uniform> u: U;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VO {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_quad(@builtin(vertex_index) i: u32) -> VO {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0));
    let c = corners[i];
    let px = u.dst.xy + c * u.dst.zw;
    var o: VO;
    o.pos = vec4<f32>(px.x / u.canvas.x * 2.0 - 1.0, 1.0 - px.y / u.canvas.y * 2.0, 0.0, 1.0);
    o.uv = mix(u.uv.xy, u.uv.zw, c);
    return o;
}

@fragment
fn fs_quad(v: VO) -> @location(0) vec4<f32> {
    // canvas.w: 0 = RGBA, 1 = BGRA, 2 = BGRA con alfa premultiplicado (páginas web),
    // 3 = YUVA 4:2:0 empaquetado en R8 (vídeo con transparencia, BT.601 rango limitado)
    if (u.canvas.w > 2.5) {
        let d = textureDimensions(tex);
        let w = i32(d.x);
        let h = i32(d.y) * 2 / 5;
        let p = clamp(vec2<i32>(v.uv * vec2<f32>(f32(w), f32(h))), vec2<i32>(0), vec2<i32>(w - 1, h - 1));
        let ci = (p.y / 2) * (w / 2) + p.x / 2;
        let y = textureLoad(tex, p, 0).r;
        let cu = textureLoad(tex, vec2<i32>(ci % w, h + ci / w), 0).r;
        let cv = textureLoad(tex, vec2<i32>(ci % w, h + h / 4 + ci / w), 0).r;
        let a = textureLoad(tex, vec2<i32>(p.x, h + h / 2 + p.y), 0).r;
        let yy = (y - 16.0 / 255.0) * 1.164;
        let cb = cu - 0.5;
        let cr = cv - 0.5;
        let rgb = clamp(vec3<f32>(yy + 1.596 * cr, yy - 0.392 * cb - 0.813 * cr, yy + 2.017 * cb), vec3<f32>(0.0), vec3<f32>(1.0));
        let c = vec4<f32>(rgb, a) * u.tint;
        return vec4<f32>(c.rgb, c.a * u.canvas.z);
    }
    var s = textureSample(tex, samp, v.uv);
    if (u.canvas.w > 0.5) {
        s = s.bgra;
    }
    if (u.canvas.w > 1.5 && s.a > 0.0) {
        s = vec4<f32>(s.rgb / s.a, s.a);
    }
    let c = s * u.tint;
    return vec4<f32>(c.rgb, c.a * u.canvas.z);
}

// ---------------------------------------------------------- RGB -> NV12 (BT.709, rango limitado)
@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> VO {
    // triángulo que cubre toda la pantalla
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    var o: VO;
    o.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    o.uv = vec2<f32>(x, y);
    return o;
}

@fragment
fn fs_y(v: VO) -> @location(0) vec4<f32> {
    let c = textureSample(tex, samp, v.uv).rgb;
    let y = 16.0 / 255.0 + dot(c, vec3<f32>(0.2126, 0.7152, 0.0722)) * (219.0 / 255.0);
    return vec4<f32>(y, 0.0, 0.0, 1.0);
}

@fragment
fn fs_uv(v: VO) -> @location(0) vec4<f32> {
    // muestreo bilineal en el centro del bloque 2x2 = promedio de 4 píxeles
    let c = textureSample(tex, samp, v.uv).rgb;
    let cb = 128.0 / 255.0 + dot(c, vec3<f32>(-0.1146, -0.3854, 0.5)) * (224.0 / 255.0);
    let cr = 128.0 / 255.0 + dot(c, vec3<f32>(0.5, -0.4542, -0.0458)) * (224.0 / 255.0);
    return vec4<f32>(cb, cr, 0.0, 1.0);
}
