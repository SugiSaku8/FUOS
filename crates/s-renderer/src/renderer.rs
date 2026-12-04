use anyhow::{Context, Result};
use std::sync::Arc;

use wgpu;
use winit::{dpi::PhysicalSize, window::Window};

use crate::{
    camera::Camera, context::RenderContext, depth::DepthTexture, flow::FlowVertex,
    flow_mesh::GpuFlowMesh, flow_pipeline::FlowPipeline, mesh::GpuMesh, pipeline::RenderPipeline,
    shader::Shader, surface::RenderSurface, terrain_mesh::TerrainVertex,
    terrain_style::{TerrainStyle, TerrainStyleBuffer}, uniform::CameraBuffer,
    velocity_mesh::GpuVelocityMesh, velocity_pipeline::VelocityPipeline,
};

/// Suruga Ocean Simulatorのメインレンダラー。
///
/// 描画対象:
/// - 海底地形（深度別カラー・陰影起伏にも対応）
/// - 半透明の海面
/// - 等深線
/// - 海流の流線
/// - 海流粒子
/// - 速度場
pub struct Renderer {
    context: RenderContext,
    surface: RenderSurface,

    // 地形
    pipeline: RenderPipeline,
    terrain_style: TerrainStyleBuffer,
    background: wgpu::Color,

    // 等深線
    contour_pipeline: wgpu::RenderPipeline,

    // 海流
    flow_pipeline: FlowPipeline,
    flow_dot_pipeline: wgpu::RenderPipeline,

    // 鉛直断面の背景ヒートマップ（半透明カーテン）
    section_fill_pipeline: wgpu::RenderPipeline,

    // 海面
    ocean_pipeline: wgpu::RenderPipeline,

    // 速度場
    pub velocity_pipeline: VelocityPipeline,

    // 深度
    depth: DepthTexture,

    // カメラ
    pub camera: Camera,
    camera_buffer: CameraBuffer,
}

impl Renderer {
    /// Rendererを初期化する。
    pub async fn new(
        window: Arc<Window>,
        shader_source: &str,
        vertex_layouts: &[wgpu::VertexBufferLayout<'static>],
    ) -> Result<Self> {
        let context = RenderContext::new().await?;

        let surface = RenderSurface::new(&context, window)?;
        let size = surface.size();

        let device = context.device();
        let surface_format = surface.format();

        // --------------------------------------------------
        // Terrain Pipeline（group 0 = camera, group 1 = style）
        // --------------------------------------------------

        let terrain_shader = Shader::from_wgsl(device, shader_source, "terrain_shader")?;
        let terrain_style = TerrainStyleBuffer::new(device);

        let pipeline = RenderPipeline::with_extra_layouts(
            device,
            surface_format,
            Some(wgpu::TextureFormat::Depth32Float),
            vertex_layouts,
            terrain_shader.module(),
            &[&terrain_style.layout],
        )?;

        // --------------------------------------------------
        // Flow Pipeline
        // --------------------------------------------------

        let flow_shader = Shader::from_wgsl(device, include_str!("flow.wgsl"), "flow_shader")?;

        let flow_pipeline = FlowPipeline::new(
            device,
            surface_format,
            flow_shader.module(),
            pipeline.camera_layout(),
        )?;

        // --------------------------------------------------
        // Bathymetry Contour Pipeline
        // --------------------------------------------------

        let contour_shader =
            Shader::from_wgsl(device, include_str!("contour.wgsl"), "contour_shader")?;

        let contour_pipeline = create_auxiliary_pipeline(
            device,
            surface_format,
            Some(wgpu::TextureFormat::Depth32Float),
            contour_shader.module(),
            pipeline.camera_layout(),
            &FlowVertex::layout(),
            wgpu::PrimitiveTopology::LineList,
            false,
            false,
        );

        // --------------------------------------------------
        // Section Fill Pipeline（断面背景の半透明ヒートマップ）
        // --------------------------------------------------

        let section_fill_shader = Shader::from_wgsl(
            device,
            include_str!("section_fill.wgsl"),
            "section_fill_shader",
        )?;

        let section_fill_pipeline = create_auxiliary_pipeline(
            device,
            surface_format,
            Some(wgpu::TextureFormat::Depth32Float),
            section_fill_shader.module(),
            pipeline.camera_layout(),
            &FlowVertex::layout(),
            wgpu::PrimitiveTopology::TriangleList,
            true,
            false,
        );

        // --------------------------------------------------
        // Ocean Surface Pipeline
        // --------------------------------------------------

        let ocean_shader = Shader::from_wgsl(
            device,
            include_str!("ocean_surface.wgsl"),
            "ocean_surface_shader",
        )?;

        let ocean_pipeline = create_auxiliary_pipeline(
            device,
            surface_format,
            Some(wgpu::TextureFormat::Depth32Float),
            ocean_shader.module(),
            pipeline.camera_layout(),
            &TerrainVertex::layout(),
            wgpu::PrimitiveTopology::TriangleList,
            true,
            false,
        );

        // --------------------------------------------------
        // Flow Particle Pipeline
        // --------------------------------------------------

        let particle_shader =
            Shader::from_wgsl(device, include_str!("particle.wgsl"), "particle_shader")?;

        let flow_dot_pipeline = create_auxiliary_pipeline(
            device,
            surface_format,
            Some(wgpu::TextureFormat::Depth32Float),
            particle_shader.module(),
            pipeline.camera_layout(),
            &FlowVertex::layout(),
            wgpu::PrimitiveTopology::PointList,
            false,
            false,
        );

        // --------------------------------------------------
        // Velocity Pipeline
        // --------------------------------------------------

        let velocity_shader =
            Shader::from_wgsl(device, include_str!("velocity.wgsl"), "velocity_shader")?;

        let velocity_pipeline = VelocityPipeline::new(
            device,
            surface_format,
            velocity_shader.module(),
            pipeline.camera_layout(),
        )?;

        // --------------------------------------------------
        // Depth / Camera
        // --------------------------------------------------

        let depth = DepthTexture::new(device, size.width, size.height)?;

        let camera = Camera::new(size.width, size.height);

        let camera_buffer = CameraBuffer::new(device, pipeline.camera_layout());

        Ok(Self {
            context,
            surface,
            pipeline,
            terrain_style,
            background: wgpu::Color { r: 0.02, g: 0.08, b: 0.15, a: 1.0 },
            contour_pipeline,
            flow_pipeline,
            flow_dot_pipeline,
            section_fill_pipeline,
            ocean_pipeline,
            velocity_pipeline,
            depth,
            camera,
            camera_buffer,
        })
    }

    /// GPUデバイスを取得する。
    pub fn device(&self) -> &wgpu::Device {
        self.context.device()
    }

    /// GPUキューを取得する。
    pub fn queue(&self) -> &wgpu::Queue {
        self.context.queue()
    }

    /// カメラを可変参照で取得する。
    pub fn camera_mut(&mut self) -> &mut Camera {
        &mut self.camera
    }

    /// 地形の表示スタイル（深度別カラー・陰影起伏）を設定する。
    pub fn set_terrain_style(&mut self, style: TerrainStyle) {
        self.terrain_style.set(self.context.queue(), style);
    }

    /// 背景（クリア）色を設定する。スライド用の明色背景などに使う。
    pub fn set_background(&mut self, rgb: [f32; 3]) {
        self.background = wgpu::Color {
            r: rgb[0] as f64,
            g: rgb[1] as f64,
            b: rgb[2] as f64,
            a: 1.0,
        };
    }

    /// ウィンドウサイズの変更に対応する。
    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }

        self.surface.resize(&self.context, size);

        self.depth
            .resize(self.context.device(), size.width, size.height)
            .unwrap();

        self.camera.resize(size.width, size.height);
    }

    /// 既存の呼び出しとの互換性を保つ描画関数。
    pub fn render<V>(
        &mut self,
        terrain: &GpuMesh<V>,
        ocean: Option<&GpuMesh<TerrainVertex>>,
        flow: Option<&GpuFlowMesh>,
        velocity: Option<&GpuVelocityMesh>,
    ) -> Result<()>
    where
        V: bytemuck::Pod,
    {
        self.render_with_ocean_and_particles(terrain, ocean, None, flow, None, velocity)
    }

    /// 海底地形、海面、等深線、流線、粒子、速度場を描画する。
    pub fn render_with_ocean_and_particles<V>(
        &mut self,
        terrain: &GpuMesh<V>,
        ocean: Option<&GpuMesh<TerrainVertex>>,
        contours: Option<&GpuFlowMesh>,
        flow: Option<&GpuFlowMesh>,
        particle_dots: Option<&GpuFlowMesh>,
        velocity: Option<&GpuVelocityMesh>,
    ) -> Result<()>
    where
        V: bytemuck::Pod,
    {
        self.render_with_section(
            terrain,
            ocean,
            contours,
            flow,
            particle_dots,
            None,
            velocity,
        )
    }

    /// 鉛直断面カーテン（湧昇観察用の表示オーバーレイ）付きで描画する。
    pub fn render_with_section<V>(
        &mut self,
        terrain: &GpuMesh<V>,
        ocean: Option<&GpuMesh<TerrainVertex>>,
        contours: Option<&GpuFlowMesh>,
        flow: Option<&GpuFlowMesh>,
        particle_dots: Option<&GpuFlowMesh>,
        section: Option<&GpuFlowMesh>,
        velocity: Option<&GpuVelocityMesh>,
    ) -> Result<()>
    where
        V: bytemuck::Pod,
    {
        self.render_with_overlays(
            terrain, ocean, contours, flow, particle_dots, None, section, None, None, None, velocity,
        )
    }

    /// 断面背景ヒートマップと湧昇中心マーカー、河川流入マーカー付きで描画する。
    ///
    /// - `section_fill`: 断面の半透明 TriangleList カーテン（wなどの面内分布）。
    /// - `upwelling`: 湧昇中心の鉛直マーカー（流線と同じ LineList）。
    /// - `river_markers`: 河口ビーコンと河道岸線（LineList）。
    /// - `river_fill`: 陸地に描く実河道の半透明リボン（TriangleList）。
    /// どれも表示専用で、ソルバー・データには影響しない。
    #[allow(clippy::too_many_arguments)]
    pub fn render_with_overlays<V>(
        &mut self,
        terrain: &GpuMesh<V>,
        ocean: Option<&GpuMesh<TerrainVertex>>,
        contours: Option<&GpuFlowMesh>,
        flow: Option<&GpuFlowMesh>,
        particle_dots: Option<&GpuFlowMesh>,
        section_fill: Option<&GpuFlowMesh>,
        section: Option<&GpuFlowMesh>,
        upwelling: Option<&GpuFlowMesh>,
        river_markers: Option<&GpuFlowMesh>,
        river_fill: Option<&GpuFlowMesh>,
        velocity: Option<&GpuVelocityMesh>,
    ) -> Result<()>
    where
        V: bytemuck::Pod,
    {
        self.update_camera();

        let frame = self.surface.get_current_texture()?;
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder =
            self.context
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("sos_render_encoder"),
                });

        self.encode_scene(
            &mut encoder, &view, terrain, ocean, contours, flow, particle_dots,
            section_fill, section, upwelling, river_markers, river_fill, velocity,
        );

        self.context.queue().submit(Some(encoder.finish()));
        frame.present();
        Ok(())
    }

    /// 現在のシーンをオフスクリーンテクスチャへ描画し、RGBA8 バイト列として
    /// 読み戻す（スライド用の PNG 保存に使う）。サーフェスと同じ解像度・
    /// フォーマットで描くので、画面に見えているのと同一の絵が得られる。
    ///
    /// 返り値は (width, height, RGBA8 bytes)。BGRA サーフェスは RGBA へ
    /// 変換し、行パディング（256 バイト境界）は除去する。
    #[allow(clippy::too_many_arguments)]
    pub fn capture_rgba<V>(
        &mut self,
        terrain: &GpuMesh<V>,
        ocean: Option<&GpuMesh<TerrainVertex>>,
        contours: Option<&GpuFlowMesh>,
        flow: Option<&GpuFlowMesh>,
        particle_dots: Option<&GpuFlowMesh>,
        section_fill: Option<&GpuFlowMesh>,
        section: Option<&GpuFlowMesh>,
        upwelling: Option<&GpuFlowMesh>,
        river_markers: Option<&GpuFlowMesh>,
        river_fill: Option<&GpuFlowMesh>,
        velocity: Option<&GpuVelocityMesh>,
    ) -> Result<(u32, u32, Vec<u8>)>
    where
        V: bytemuck::Pod,
    {
        self.update_camera();

        let size = self.surface.size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let format = self.surface.format();

        let device = self.context.device();
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sos_capture_texture"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("sos_capture_encoder"),
        });

        self.encode_scene(
            &mut encoder, &view, terrain, ocean, contours, flow, particle_dots,
            section_fill, section, upwelling, river_markers, river_fill, velocity,
        );

        let unpadded_bytes_per_row = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sos_capture_readback"),
            size: (padded_bytes_per_row * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );

        self.context.queue().submit(Some(encoder.finish()));

        let (tx, rx) = std::sync::mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        self.context
            .device()
            .poll(wgpu::PollType::Wait)
            .context("キャプチャの GPU 完了待機に失敗しました")?;
        rx.recv()
            .context("キャプチャのマップコールバックを受信できません")?
            .map_err(|_| anyhow::anyhow!("キャプチャバッファのマップに失敗しました"))?;

        let bgra = matches!(
            format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        {
            let data = buffer.get_mapped_range(..);
            for row in 0..height {
                let start = (row * padded_bytes_per_row) as usize;
                let row_bytes = &data[start..start + unpadded_bytes_per_row as usize];
                for px in row_bytes.chunks_exact(4) {
                    if bgra {
                        rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                    } else {
                        rgba.extend_from_slice(px);
                    }
                }
            }
        }
        buffer.unmap();

        Ok((width, height, rgba))
    }

    /// 全描画パスを指定のカラービューへ記録する（画面描画とキャプチャで共有）。
    /// カメラ更新・submit・present は呼び出し側で行う。
    #[allow(clippy::too_many_arguments)]
    fn encode_scene<V>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        terrain: &GpuMesh<V>,
        ocean: Option<&GpuMesh<TerrainVertex>>,
        contours: Option<&GpuFlowMesh>,
        flow: Option<&GpuFlowMesh>,
        particle_dots: Option<&GpuFlowMesh>,
        section_fill: Option<&GpuFlowMesh>,
        section: Option<&GpuFlowMesh>,
        upwelling: Option<&GpuFlowMesh>,
        river_markers: Option<&GpuFlowMesh>,
        river_fill: Option<&GpuFlowMesh>,
        velocity: Option<&GpuVelocityMesh>,
    ) where
        V: bytemuck::Pod,
    {
        // --------------------------------------------------
        // Terrain Pass
        // --------------------------------------------------
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("terrain_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(self.background),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: self.depth.view(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            pass.set_pipeline(self.pipeline.pipeline());
            pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
            pass.set_bind_group(1, &self.terrain_style.bind_group, &[]);
            pass.set_vertex_buffer(0, terrain.vertex_buffer().slice(..));
            pass.set_index_buffer(terrain.index_buffer().slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..terrain.index_count(), 0, 0..1);
        }

        // --------------------------------------------------
        // Bathymetry Contour Pass
        // --------------------------------------------------
        if let Some(contours) = contours {
            if contours.vertex_count() > 0 {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("bathymetry_contour_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: self.depth.view(),
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });

                pass.set_pipeline(&self.contour_pipeline);
                pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
                pass.set_vertex_buffer(0, contours.vertex_buffer().slice(..));
                pass.draw(0..contours.vertex_count(), 0..1);
            }
        }

        // --------------------------------------------------
        // Transparent Ocean Pass
        // --------------------------------------------------
        if let Some(ocean) = ocean {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("transparent_ocean_surface_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: self.depth.view(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            pass.set_pipeline(&self.ocean_pipeline);
            pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
            pass.set_vertex_buffer(0, ocean.vertex_buffer().slice(..));
            pass.set_index_buffer(ocean.index_buffer().slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..ocean.index_count(), 0, 0..1);
        }

        // --------------------------------------------------
        // Flow Pass
        // --------------------------------------------------
        if let Some(flow) = flow {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("flow_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: self.depth.view(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            pass.set_pipeline(self.flow_pipeline.pipeline());
            pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
            pass.set_vertex_buffer(0, flow.vertex_buffer().slice(..));
            pass.draw(0..flow.vertex_count(), 0..1);
        }

        // --------------------------------------------------
        // Section Fill Pass（断面背景の半透明ヒートマップ）
        // --------------------------------------------------
        if let Some(fill) = section_fill {
            if fill.vertex_count() > 0 {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("section_fill_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: self.depth.view(),
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });

                pass.set_pipeline(&self.section_fill_pipeline);
                pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
                pass.set_vertex_buffer(0, fill.vertex_buffer().slice(..));
                pass.draw(0..fill.vertex_count(), 0..1);
            }
        }

        // --------------------------------------------------
        // Section Curtain Pass（鉛直断面・湧昇観察）
        // --------------------------------------------------
        if let Some(section) = section {
            if section.vertex_count() > 0 {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("section_curtain_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: self.depth.view(),
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });

                pass.set_pipeline(self.flow_pipeline.pipeline());
                pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
                pass.set_vertex_buffer(0, section.vertex_buffer().slice(..));
                pass.draw(0..section.vertex_count(), 0..1);
            }
        }

        // --------------------------------------------------
        // Upwelling Hotspot Pass（湧昇中心の鉛直マーカー）
        // --------------------------------------------------
        if let Some(upwelling) = upwelling {
            if upwelling.vertex_count() > 0 {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("upwelling_hotspot_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: self.depth.view(),
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });

                pass.set_pipeline(self.flow_pipeline.pipeline());
                pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
                pass.set_vertex_buffer(0, upwelling.vertex_buffer().slice(..));
                pass.draw(0..upwelling.vertex_count(), 0..1);
            }
        }

        // --------------------------------------------------
        // River Channel Fill Pass（陸地に描く実河道の半透明リボン）
        // --------------------------------------------------
        if let Some(river_fill) = river_fill {
            if river_fill.vertex_count() > 0 {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("river_channel_fill_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: self.depth.view(),
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });

                pass.set_pipeline(&self.section_fill_pipeline);
                pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
                pass.set_vertex_buffer(0, river_fill.vertex_buffer().slice(..));
                pass.draw(0..river_fill.vertex_count(), 0..1);
            }
        }

        // --------------------------------------------------
        // River Markers Pass（河口ビーコンと河道岸線）
        // --------------------------------------------------
        if let Some(river_markers) = river_markers {
            if river_markers.vertex_count() > 0 {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("river_markers_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: self.depth.view(),
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });

                pass.set_pipeline(&self.contour_pipeline);
                pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
                pass.set_vertex_buffer(0, river_markers.vertex_buffer().slice(..));
                pass.draw(0..river_markers.vertex_count(), 0..1);
            }
        }

        // --------------------------------------------------
        // Flow Particle Pass
        // --------------------------------------------------
        if let Some(dots) = particle_dots {
            if dots.vertex_count() > 0 {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("flow_particle_dots_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: self.depth.view(),
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });

                pass.set_pipeline(&self.flow_dot_pipeline);
                pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
                pass.set_vertex_buffer(0, dots.vertex_buffer().slice(..));
                pass.draw(0..dots.vertex_count(), 0..1);
            }
        }

        // --------------------------------------------------
        // Velocity Pass
        // --------------------------------------------------
        if let Some(velocity) = velocity {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("velocity_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: self.depth.view(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            pass.set_pipeline(self.velocity_pipeline.pipeline());
            pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
            pass.set_vertex_buffer(0, velocity.vertex_buffer().slice(..));
            pass.draw(0..velocity.vertex_count(), 0..1);
        }
    }

    /// カメラのユニフォームを更新する。
    pub fn update_camera(&mut self) {
        self.camera_buffer
            .uniform
            .update(self.camera.build_matrix());

        self.camera_buffer.update(self.context.queue());
    }

    /// 速度場だけを描画する。
    pub fn render_velocity(&mut self, velocity: &GpuVelocityMesh) -> Result<()> {
        self.camera_buffer
            .uniform
            .update(self.camera.build_matrix());

        self.camera_buffer.update(self.context.queue());

        let frame = self.surface.get_current_texture()?;

        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder =
            self.context
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("velocity_encoder"),
                });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("velocity_only_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.02,
                            g: 0.05,
                            b: 0.1,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: self.depth.view(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            pass.set_pipeline(self.velocity_pipeline.pipeline());
            pass.set_bind_group(0, &self.camera_buffer.bind_group, &[]);
            pass.set_vertex_buffer(0, velocity.vertex_buffer().slice(..));
            pass.draw(0..velocity.vertex_count(), 0..1);
        }

        self.context.queue().submit(Some(encoder.finish()));

        frame.present();

        Ok(())
    }
}

/// 海面・粒子・等深線などの補助描画パイプラインを作成する。
#[allow(clippy::too_many_arguments)]
fn create_auxiliary_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    depth_format: Option<wgpu::TextureFormat>,
    shader: &wgpu::ShaderModule,
    camera_layout: &wgpu::BindGroupLayout,
    vertex_layout: &wgpu::VertexBufferLayout<'static>,
    topology: wgpu::PrimitiveTopology,
    alpha_blending: bool,
    depth_write_enabled: bool,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("sos_auxiliary_pipeline_layout"),
        bind_group_layouts: &[camera_layout],
        push_constant_ranges: &[],
    });

    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sos_auxiliary_pipeline"),
        layout: Some(&layout),

        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            buffers: std::slice::from_ref(vertex_layout),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },

        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(if alpha_blending {
                    wgpu::BlendState::ALPHA_BLENDING
                } else {
                    wgpu::BlendState::REPLACE
                }),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),

        primitive: wgpu::PrimitiveState {
            topology,
            cull_mode: None,
            ..Default::default()
        },

        depth_stencil: depth_format.map(|format| wgpu::DepthStencilState {
            format,
            depth_write_enabled,
            depth_compare: wgpu::CompareFunction::LessEqual,
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),

        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    })
}
