// 鉛直断面の背景ヒートマップ（半透明カーテン）。
//
// 流線と同じ FlowVertex（位置＋色）を TriangleList で描き、
// 一定のアルファで合成する。w / 水温 / 流速の面内分布を
// 「面」として見せるための表示専用シェーダー。

struct Camera {
    view_proj: mat4x4<f32>,
};

@group(0) @binding(0)
var<uniform> camera: Camera;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) color: vec3<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec3<f32>,
};

@vertex
fn vs_main(input: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    out.position = camera.view_proj * vec4<f32>(input.position, 1.0);
    out.color = input.color;
    return out;
}

@fragment
fn fs_main(input: VertexOutput) -> @location(0) vec4<f32> {
    // 半透明のカーテン。背後の流線・地形がうっすら透けて見える。
    return vec4<f32>(input.color, 0.55);
}
