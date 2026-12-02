struct Camera {
    view_proj: mat4x4<f32>,
};

@group(0)
@binding(0)
var<uniform> camera: Camera;

// 地形の表示スタイル（terrain_style.rs の TerrainStyle と 1:1・48 バイト）。
struct TerrainStyle {
    mode: u32,
    palette: u32,
    land: u32,
    flags: u32,
    depth_min: f32,
    depth_max: f32,
    hillshade: f32,
    contour_interval: f32,
    ambient: f32,
    light_azimuth: f32,
    light_elevation: f32,
    _pad: f32,
};

@group(1)
@binding(0)
var<uniform> style: TerrainStyle;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) height: f32,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) height: f32,
    @location(1) world: vec3<f32>,
};

@vertex
fn vs_main(input: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.position = camera.view_proj * vec4<f32>(input.position, 1.0);
    out.height = input.height;
    out.world = input.position;
    return out;
}

// sRGB → linear（フレームバッファが sRGB のため、意図した色で出すには
// 着色前に linear へ戻す必要がある）。
fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

// 5 stop の区分線形ランプ（terrain_style.rs の ramp5 と一致）。
fn ramp5(t: f32, c0: vec3<f32>, c1: vec3<f32>, c2: vec3<f32>, c3: vec3<f32>, c4: vec3<f32>) -> vec3<f32> {
    let x = clamp(t, 0.0, 1.0) * 4.0;
    let i = u32(floor(x));
    let f = x - f32(i);
    var stops = array<vec3<f32>, 5>(c0, c1, c2, c3, c4);
    let a = stops[i];
    let b = stops[min(i + 1u, 4u)];
    return mix(a, b, f);
}

// 深度カラー（sRGB）。stop は terrain_style.rs の stops() と一致させる。
fn bathy_srgb(t: f32, palette: u32) -> vec3<f32> {
    if (palette == 1u) {
        return ramp5(t,
            vec3<f32>(0.91, 0.97, 0.87), vec3<f32>(0.56, 0.88, 0.75),
            vec3<f32>(0.21, 0.69, 0.67), vec3<f32>(0.09, 0.43, 0.53),
            vec3<f32>(0.03, 0.19, 0.31));
    } else if (palette == 2u) {
        return ramp5(t,
            vec3<f32>(0.99, 0.91, 0.15), vec3<f32>(0.43, 0.79, 0.37),
            vec3<f32>(0.13, 0.58, 0.56), vec3<f32>(0.21, 0.31, 0.56),
            vec3<f32>(0.27, 0.01, 0.33));
    } else if (palette == 3u) {
        return ramp5(t,
            vec3<f32>(0.93, 0.95, 0.97), vec3<f32>(0.72, 0.75, 0.79),
            vec3<f32>(0.50, 0.53, 0.58), vec3<f32>(0.29, 0.32, 0.37),
            vec3<f32>(0.10, 0.12, 0.16));
    }
    return ramp5(t,
        vec3<f32>(0.80, 0.94, 0.97), vec3<f32>(0.46, 0.79, 0.89),
        vec3<f32>(0.17, 0.53, 0.75), vec3<f32>(0.07, 0.29, 0.56),
        vec3<f32>(0.02, 0.10, 0.30));
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    // 従来モード（後方互換）: 海=青 / 陸=緑 のフラット配色。
    if (style.mode == 0u) {
        if (input.height < 0.0) {
            return vec4<f32>(0.0, 0.15, 0.35, 1.0);
        }
        return vec4<f32>(0.2, 0.6, 0.2, 1.0);
    }

    let depth = -input.height; // 海は正（下向き）。
    var srgb: vec3<f32>;

    if (input.height >= 0.0) {
        // 陸地。
        if (style.land == 1u) {
            discard;
        }
        if (style.land == 2u) {
            srgb = vec3<f32>(0.30, 0.62, 0.30);
        } else {
            srgb = vec3<f32>(0.55, 0.52, 0.47);
        }
    } else {
        let span = max(style.depth_max - style.depth_min, 1.0);
        let t = clamp((depth - style.depth_min) / span, 0.0, 1.0);
        srgb = bathy_srgb(t, style.palette);

        // 等深線バンド: 深度が間隔の整数倍に近い画素をわずかに暗くする。
        if ((style.flags & 1u) != 0u && style.contour_interval > 0.0) {
            let f = depth / style.contour_interval;
            let d = abs(f - round(f));
            let w = max(fwidth(f), 1.0e-4);
            let line = smoothstep(0.0, w * 1.5, d);
            srgb = srgb * mix(0.62, 1.0, line);
        }
    }

    var lin = srgb_to_linear(srgb);

    // 陰影起伏（スクリーン空間微分から幾何法線を求める）。
    if (style.hillshade > 0.0) {
        var n = normalize(cross(dpdx(input.world), dpdy(input.world)));
        if (n.y < 0.0) {
            n = -n;
        }
        let az = style.light_azimuth;
        let el = style.light_elevation;
        let light = normalize(vec3<f32>(cos(el) * cos(az), sin(el), cos(el) * sin(az)));
        let diff = max(dot(n, light), 0.0);
        let shade = style.ambient + (1.0 - style.ambient) * diff;
        lin = lin * mix(1.0, shade, style.hillshade);
    }

    return vec4<f32>(lin, 1.0);
}
