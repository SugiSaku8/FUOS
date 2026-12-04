#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct FlowVertex {
    pub position: [f32; 3],
    pub color: [f32; 3],
}

impl FlowVertex {
    // 海流（流線）をオレンジ系に変更し、地形や等高線と明確に区別できるようにする
    pub const CYAN: [f32; 3] = [1.0, 0.55, 0.2];
    // 等高線を白に変更し、どの深度・背景色でも視認性を高める
    pub const CONTOUR: [f32; 3] = [1.0, 1.0, 1.0];
    pub fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<FlowVertex>() as u64,

            step_mode: wgpu::VertexStepMode::Vertex,

            attributes: &[
                wgpu::VertexAttribute { offset: 0, shader_location: 0, format: wgpu::VertexFormat::Float32x3 },
                wgpu::VertexAttribute { offset: 12, shader_location: 1, format: wgpu::VertexFormat::Float32x3 },
            ],
        }
    }
}
