use anyhow::Result;

use crate::flow::FlowVertex;

/// 海流の流線を描画するGPUパイプライン。
pub struct FlowPipeline {
    pipeline: wgpu::RenderPipeline,
}

impl FlowPipeline {
    /// 海流の流線用パイプラインを作成する。
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        shader: &wgpu::ShaderModule,
        camera_layout: &wgpu::BindGroupLayout,
    ) -> Result<Self> {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("flow_pipeline_layout"),
            bind_group_layouts: &[camera_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("flow_pipeline"),
            layout: Some(&layout),

            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[FlowVertex::layout()],
            },

            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),

            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                ..Default::default()
            },

            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: false,
                // 流線は海底地形で遮蔽する（LessEqual）。これで水槽が
                // 固体として見え、地形の裏側の流線が地形の上に透けて
                // 「水槽の外を流れる」ように見えるアーティファクトを防ぐ。
                // 海面は半透明で深度を書き込まないため、水中の流線が
                // 海面に隠れることはない。以前の「流線が見えない」問題は
                // 軌跡がサブピクセル長だったことが原因で、見た目歩幅の
                // 正規化（flow_generator）で解決済み。Always（常に最前面）
                // は海底に潜り込んだ流線まで地形の上に描いてしまうため使わない。
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),

            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        Ok(Self { pipeline })
    }

    /// 作成済みの描画パイプラインを取得する。
    pub fn pipeline(&self) -> &wgpu::RenderPipeline {
        &self.pipeline
    }
}
