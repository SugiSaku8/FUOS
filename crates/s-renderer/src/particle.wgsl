struct Camera {
    view_proj: mat4x4<f32>,
};

@group(0)
@binding(0)
var<uniform> camera: Camera;


struct VertexInput {
    @location(0)
    position: vec3<f32>,

    @location(1)
    color: vec3<f32>,
};


struct VertexOutput {
    @builtin(position)
    position: vec4<f32>,

    @location(0)
    color: vec3<f32>,

    @builtin(point_size)
    point_size: f32,
};


@vertex
fn vs_main(
    input: VertexInput
) -> VertexOutput {
    var out: VertexOutput;

    let clip_pos = camera.view_proj * vec4<f32>(input.position, 1.0);
    out.position = clip_pos;
    out.color = input.color;

    // 粒子のサイズを透視投影に基づいて計算
    // clip_pos.w はビュー空間の深度に比例するため、
    // 近い粒子は大きく、遠い粒子は小さく表示される
    let base_size: f32 = 8.0;
    let perspective_scale = 800.0 / max(clip_pos.w, 0.1);
    out.point_size = clamp(base_size * perspective_scale, 4.0, 32.0);

    return out;
}


@fragment
fn fs_main(input: VertexOutput)
-> @location(0) vec4<f32> {
    // アルファは1.0固定で不透明に描画（粒子の視認性を確保）
    return vec4<f32>(input.color, 1.0);
}
