//! SOS コントロールパネル（時間ファインダー窓を拡張した egui パネル）。
//!
//! 「観測 / 範囲・深度 / 河川 / 解析 / 地形・保存」の5タブと、ワンクリック
//! 観察プリセット（淡水プルーム / 黒潮・流速 / 湧昇 / プランクトン）で、
//! 長い一本スクロールではなく「やりたいこと」ごとに設定をまとめる。
//! 色分けモード（海流 / 水温 / 湧昇 / 流速 / 起源 / プランクトン / 塩分）、
//! 深度バンド、湧昇抽出、河川流入カードと塩分コントラスト調整、w(z) 鉛直
//! プロファイル、鉛直断面カーテン、タイムラインシーク、表示停止などを
//! 一つの窓からライブ操作できる。すべて表示専用で、ソルバーは変更しない。
//!
//! egui のコアだけを使い、 tessellate した三角形を自前の小さな wgpu
//! パイプラインで描く（egui-wgpu / egui-winit のバージョン依存を避ける）。

use std::collections::HashMap;
use std::time::Instant;

use anyhow::Result;
use winit::{
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    keyboard::{KeyCode, PhysicalKey},
    window::Window,
};

use s_renderer::flow_display::{
    detritus_color, nutrient_color, origin_depth_color, plankton_color, salinity_color,
    silicate_color, speed_color, temperature_anomaly_color, vertical_color,
};
use s_renderer::{BathymetryPalette, LandStyle, SectionAxis, SectionColor};

use crate::view_state::{
    BandPreset, PanelStats, PanelTab, PlanktonSource, Playback, REPLAY_SPEEDS, RiverInfo,
    SECTION_DETRITUS_REFERENCE_MMOL, SECTION_NUTRIENT_REFERENCE_MMOL, SECTION_SILICATE_REFERENCE_MMOL,
    TimelineInfo, TimelineZone, UiActions, ViewMode, ViewState,
};
use s_bio::{CHL_MG_TO_MMOL_N, date_string_from_epoch};

// ---------------------------------------------------------------------------
// 配色（深海の計器パネル風）
// ---------------------------------------------------------------------------
const PANEL: egui::Color32 = egui::Color32::from_rgb(11, 20, 31);
const CARD: egui::Color32 = egui::Color32::from_rgb(16, 29, 44);
const TROUGH: egui::Color32 = egui::Color32::from_rgb(13, 24, 36);
const LINE: egui::Color32 = egui::Color32::from_rgb(32, 52, 72);
const TEXT: egui::Color32 = egui::Color32::from_rgb(214, 228, 238);
const DIM: egui::Color32 = egui::Color32::from_rgb(128, 148, 164);
const CYAN: egui::Color32 = egui::Color32::from_rgb(0, 190, 220);
const ORANGE: egui::Color32 = egui::Color32::from_rgb(255, 122, 40);
const BLUE: egui::Color32 = egui::Color32::from_rgb(60, 130, 255);
const GREEN: egui::Color32 = egui::Color32::from_rgb(40, 200, 120);
const RED: egui::Color32 = egui::Color32::from_rgb(235, 80, 60);

fn color32(c: [f32; 3]) -> egui::Color32 {
    egui::Color32::from_rgb(
        (c[0].clamp(0.0, 1.0) * 255.0) as u8,
        (c[1].clamp(0.0, 1.0) * 255.0) as u8,
        (c[2].clamp(0.0, 1.0) * 255.0) as u8,
    )
}

/// 再生速度の表示（×1 / ×0.5 など）。
fn format_speed(speed: f32) -> String {
    if (speed - speed.round()).abs() < 1.0e-3 {
        format!("{}", speed.round() as i32)
    } else {
        format!("{speed:.1}")
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GuiVertex {
    pos: [f32; 2],
    uv: [f32; 2],
    color: [u8; 4],
}

struct PanelTexture {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

struct DrawCmd {
    clip: egui::Rect,
    texture: egui::TextureId,
    index_start: u32,
    index_end: u32,
}

pub struct ControlPanel {
    ctx: egui::Context,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    screen_buffer: wgpu::Buffer,
    vertex_buffer: wgpu::Buffer,
    vertex_capacity: usize,
    index_buffer: wgpu::Buffer,
    index_capacity: usize,
    textures: HashMap<egui::TextureId, PanelTexture>,
    bind_group_layout: wgpu::BindGroupLayout,
    modifiers: egui::Modifiers,
    focused: bool,
    pointer_pos: egui::Pos2,
    events: Vec<egui::Event>,
    start: Instant,
    pixels_per_point: f32,
    srgb_output: bool,
}

impl ControlPanel {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, pixels_per_point: f32) -> Result<Self> {
        let ctx = egui::Context::default();
        // Retina 等でフォントアトラスをネイティブ解像度でラスタライズする。
        // これを忘れると 1x で焼いたグリフを 2x に引き伸ばすことになり、
        // 文字が荒く（ぼやけて）見える。
        ctx.set_pixels_per_point(pixels_per_point.clamp(0.5, 4.0));
        install_japanese_font(&ctx);
        apply_theme(&ctx);

        let srgb_output = format.is_srgb();
        let shader_source = shader_source(srgb_output);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sos_panel_shader"),
            source: wgpu::ShaderSource::Wgsl(shader_source.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sos_panel_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let screen_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sos_panel_screen"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sos_panel_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sos_panel_pipeline_layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sos_panel_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GuiVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute { offset: 0, shader_location: 0, format: wgpu::VertexFormat::Float32x2 },
                        wgpu::VertexAttribute { offset: 8, shader_location: 1, format: wgpu::VertexFormat::Float32x2 },
                        wgpu::VertexAttribute { offset: 16, shader_location: 2, format: wgpu::VertexFormat::Unorm8x4 },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // egui の色は premultiplied alpha。
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });

        let vertex_capacity = 16_384;
        let index_capacity = 32_768;
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sos_panel_vertices"),
            size: (vertex_capacity * std::mem::size_of::<GuiVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sos_panel_indices"),
            size: (index_capacity * std::mem::size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            ctx,
            pipeline,
            sampler,
            screen_buffer,
            vertex_buffer,
            vertex_capacity,
            index_buffer,
            index_capacity,
            textures: HashMap::new(),
            bind_group_layout,
            modifiers: egui::Modifiers::default(),
            focused: true,
            pointer_pos: egui::Pos2::ZERO,
            events: Vec::new(),
            start: Instant::now(),
            pixels_per_point: pixels_per_point.clamp(0.5, 4.0),
            srgb_output,
        })
    }

    /// winit イベントを egui 入力へ変換する。パネルが消費したら true。
    pub fn handle_event(&mut self, window: &Window, event: &WindowEvent) -> bool {
        self.pixels_per_point = (window.scale_factor() as f32).clamp(0.5, 4.0);
        let ppp = self.pixels_per_point;
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let pos = egui::pos2(position.x as f32 / ppp, position.y as f32 / ppp);
                self.pointer_pos = pos;
                self.events.push(egui::Event::PointerMoved(pos));
                true
            }
            WindowEvent::CursorLeft { .. } => {
                self.events.push(egui::Event::PointerGone);
                true
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => egui::PointerButton::Primary,
                    MouseButton::Right => egui::PointerButton::Secondary,
                    MouseButton::Middle => egui::PointerButton::Middle,
                    _ => return false,
                };
                self.events.push(egui::Event::PointerButton {
                    pos: self.pointer_pos,
                    button,
                    pressed: *state == ElementState::Pressed,
                    modifiers: self.modifiers,
                });
                true
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (unit, delta) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (egui::MouseWheelUnit::Line, egui::vec2(*x, *y)),
                    MouseScrollDelta::PixelDelta(p) => (
                        egui::MouseWheelUnit::Point,
                        egui::vec2(p.x as f32 / ppp, p.y as f32 / ppp),
                    ),
                };
                self.events.push(egui::Event::MouseWheel { unit, delta, modifiers: self.modifiers });
                true
            }
            WindowEvent::ModifiersChanged(mods) => {
                let s = mods.state();
                let mac_cmd = s.super_key();
                self.modifiers = egui::Modifiers {
                    alt: s.alt_key(),
                    ctrl: s.control_key(),
                    shift: s.shift_key(),
                    mac_cmd,
                    command: s.control_key() || mac_cmd,
                };
                true
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                if let PhysicalKey::Code(code) = event.physical_key {
                    if let Some(key) = map_key(code) {
                        self.events.push(egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            modifiers: self.modifiers,
                            repeat: event.repeat,
                        });
                    }
                }
                if pressed && !event.repeat && !self.modifiers.command {
                    if let Some(text) = &event.text {
                        let text = text.to_string();
                        if !text.is_empty() && !text.chars().any(|c| c.is_control()) {
                            self.events.push(egui::Event::Text(text));
                        }
                    }
                }
                true
            }
            WindowEvent::Focused(focused) => {
                self.focused = *focused;
                self.events.push(egui::Event::WindowFocused(*focused));
                true
            }
            _ => false,
        }
    }

    /// パネルを1フレーム描画し、シークなどのアクションを返す。
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        size: winit::dpi::PhysicalSize<u32>,
        view_state: &mut ViewState,
        stats: &PanelStats,
        timeline: &TimelineInfo,
    ) -> UiActions {
        let ppp = self.pixels_per_point;
        // スケールファクタ変化（ディスプレイ移動など）に追従して
        // フォントアトラスを常にネイティブ解像度で焼き直す。
        self.ctx.set_pixels_per_point(ppp);
        let screen_w = size.width as f32 / ppp;
        let screen_h = size.height as f32 / ppp;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(screen_w, screen_h),
            )),
            time: Some(self.start.elapsed().as_secs_f64()),
            predicted_dt: 1.0 / 60.0,
            modifiers: self.modifiers,
            events: std::mem::take(&mut self.events),
            focused: self.focused,
            ..Default::default()
        };

        let mut actions = UiActions::default();
        let output = self.ctx.run(raw, |ctx| {
            build_ui(ctx, view_state, stats, timeline, &mut actions);
        });

        for (id, delta) in &output.textures_delta.set {
            self.apply_texture(device, queue, *id, delta);
        }

        let primitives = self.ctx.tessellate(output.shapes, ppp);
        let mut vertices: Vec<GuiVertex> = Vec::new();
        let mut indices: Vec<u32> = Vec::new();
        let mut commands: Vec<DrawCmd> = Vec::new();
        for prim in &primitives {
            if let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive {
                let base = vertices.len() as u32;
                for v in &mesh.vertices {
                    vertices.push(GuiVertex {
                        pos: [v.pos.x, v.pos.y],
                        uv: [v.uv.x, v.uv.y],
                        color: v.color.to_array(),
                    });
                }
                let start = indices.len() as u32;
                indices.extend(mesh.indices.iter().map(|i| i + base));
                let end = indices.len() as u32;
                commands.push(DrawCmd { clip: prim.clip_rect, texture: mesh.texture_id, index_start: start, index_end: end });
            }
        }

        if vertices.len() > self.vertex_capacity {
            self.vertex_capacity = vertices.len().next_power_of_two();
            self.vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sos_panel_vertices_grown"),
                size: (self.vertex_capacity * std::mem::size_of::<GuiVertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if indices.len() > self.index_capacity {
            self.index_capacity = indices.len().next_power_of_two();
            self.index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sos_panel_indices_grown"),
                size: (self.index_capacity * std::mem::size_of::<u32>()) as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !vertices.is_empty() {
            queue.write_buffer(&self.vertex_buffer, 0, bytemuck::cast_slice(&vertices));
        }
        if !indices.is_empty() {
            queue.write_buffer(&self.index_buffer, 0, bytemuck::cast_slice(&indices));
        }
        queue.write_buffer(&self.screen_buffer, 0, bytemuck::cast_slice(&[screen_w, screen_h, 0.0_f32, 0.0_f32]));

        let clear = if self.srgb_output {
            wgpu::Color { r: 0.003, g: 0.006, b: 0.011, a: 1.0 }
        } else {
            wgpu::Color { r: 8.0 / 255.0, g: 14.0 / 255.0, b: 22.0 / 255.0, a: 1.0 }
        };

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sos_panel_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
            pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint32);

            for cmd in &commands {
                let Some(texture) = self.textures.get(&cmd.texture) else { continue; };
                let x0 = (cmd.clip.min.x * ppp).round().max(0.0) as u32;
                let y0 = (cmd.clip.min.y * ppp).round().max(0.0) as u32;
                let x1 = ((cmd.clip.max.x * ppp).round() as u32).min(size.width).max(x0);
                let y1 = ((cmd.clip.max.y * ppp).round() as u32).min(size.height).max(y0);
                let w = x1 - x0;
                let h = y1 - y0;
                if w == 0 || h == 0 { continue; }
                pass.set_scissor_rect(x0, y0, w, h);
                pass.set_bind_group(0, &texture.bind_group, &[]);
                pass.draw_indexed(cmd.index_start..cmd.index_end, 0, 0..1);
            }
        }

        for id in &output.textures_delta.free {
            self.textures.remove(id);
        }

        actions
    }

    fn apply_texture(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, id: egui::TextureId, delta: &egui::epaint::ImageDelta) {
        let image = match &delta.image {
            egui::epaint::ImageData::Color(image) => image,
        };
        let [w, h] = image.size;
        if w == 0 || h == 0 { return; }
        let bytes: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some((w * 4) as u32),
            rows_per_image: Some(h as u32),
        };
        let extent = wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 };

        match delta.pos {
            None => {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("sos_panel_texture"),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    &bytes, layout, extent,
                );
                let texture_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("sos_panel_texture_bg"),
                    layout: &self.bind_group_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: self.screen_buffer.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&texture_view) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    ],
                });
                self.textures.insert(id, PanelTexture { texture, bind_group });
            }
            Some([x, y]) => {
                if let Some(t) = self.textures.get(&id) {
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &t.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d { x: x as u32, y: y as u32, z: 0 },
                            aspect: wgpu::TextureAspect::All,
                        },
                        &bytes, layout, extent,
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// フォント・テーマ
// ---------------------------------------------------------------------------

fn install_japanese_font(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        "/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc",
        "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        "/System/Library/Fonts/ヒラギノ丸ゴ ProN W4.ttc",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/Library/Fonts/Arial Unicode.ttf",
    ];
    let mut fonts = egui::FontDefinitions::default();
    for path in CANDIDATES {
        if let Ok(bytes) = std::fs::read(path) {
            let mut data = egui::FontData::from_owned(bytes);
            data.index = 0; // .ttc コレクションの先頭フェイス
            fonts.font_data.insert("jp".to_owned(), std::sync::Arc::new(data));
            fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "jp".to_owned());
            fonts.families.get_mut(&egui::FontFamily::Monospace).unwrap().push("jp".to_owned());
            ctx.set_fonts(fonts);
            return;
        }
    }
    eprintln!("警告: 日本語フォントが見つかりません。パネルの日本語が文字化けする可能性があります。");
}

fn apply_theme(ctx: &egui::Context) {
    ctx.style_mut(|style| {
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = PANEL;
        style.visuals.extreme_bg_color = TROUGH;
        style.visuals.faint_bg_color = CARD;
        style.visuals.widgets.noninteractive.bg_fill = CARD;
        style.visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT);
        style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, LINE);
        style.visuals.widgets.inactive.bg_fill = CARD;
        style.visuals.widgets.inactive.weak_bg_fill = CARD;
        style.visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, TEXT);
        style.visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(22, 42, 62);
        style.visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(22, 42, 62);
        style.visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, CYAN);
        style.visuals.widgets.active.bg_fill = egui::Color32::from_rgb(0, 110, 140);
        style.visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(0, 110, 140);
        style.visuals.selection.bg_fill = egui::Color32::from_rgb(0, 120, 150);
        style.visuals.selection.stroke = egui::Stroke::new(1.0, CYAN);
        style.visuals.hyperlink_color = CYAN;
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.slider_width = 170.0;
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        // 既定より少し大きめの文字で可読性を上げる（Retina では
        // ネイティブ解像度のグリフが使われるので輪郭が滑らか）。
        style.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(11.0));
        style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
        style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(17.0));
        style.text_styles.insert(egui::TextStyle::Monospace, egui::FontId::monospace(12.5));
    });
}

fn shader_source(srgb_output: bool) -> String {
    let output = if srgb_output {
        "let lin = vec3<f32>(srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b)); return vec4<f32>(lin, c.a);"
    } else {
        "return c;"
    };
    format!(
        r#"
struct Screen {{ size: vec2<f32>, _pad: vec2<f32> }};
@group(0) @binding(0) var<uniform> screen: Screen;
@group(0) @binding(1) var t: texture_2d<f32>;
@group(0) @binding(2) var s: sampler;
struct VsIn {{ @location(0) pos: vec2<f32>, @location(1) uv: vec2<f32>, @location(2) color: vec4<f32> }};
struct VsOut {{ @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32>, @location(1) color: vec4<f32> }};
@vertex fn vs_main(in: VsIn) -> VsOut {{
    var o: VsOut;
    o.pos = vec4<f32>(2.0 * in.pos.x / screen.size.x - 1.0, 1.0 - 2.0 * in.pos.y / screen.size.y, 0.0, 1.0);
    o.uv = in.uv;
    o.color = in.color;
    return o;
}}
fn srgb_to_linear(x: f32) -> f32 {{
    if (x <= 0.04045) {{ return x / 12.92; }}
    return pow((x + 0.055) / 1.055, 2.4);
}}
@fragment fn fs_main(in: VsOut) -> @location(0) vec4<f32> {{
    let c = in.color * textureSample(t, s, in.uv);
    {output}
}}
"#
    )
}

fn map_key(code: KeyCode) -> Option<egui::Key> {
    use egui::Key;
    Some(match code {
        KeyCode::ArrowDown => Key::ArrowDown,
        KeyCode::ArrowLeft => Key::ArrowLeft,
        KeyCode::ArrowRight => Key::ArrowRight,
        KeyCode::ArrowUp => Key::ArrowUp,
        KeyCode::Escape => Key::Escape,
        KeyCode::Tab => Key::Tab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        KeyCode::Enter => Key::Enter,
        KeyCode::Space => Key::Space,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::KeyA => Key::A, KeyCode::KeyB => Key::B, KeyCode::KeyC => Key::C,
        KeyCode::KeyD => Key::D, KeyCode::KeyE => Key::E, KeyCode::KeyF => Key::F,
        KeyCode::KeyG => Key::G, KeyCode::KeyH => Key::H, KeyCode::KeyI => Key::I,
        KeyCode::KeyJ => Key::J, KeyCode::KeyK => Key::K, KeyCode::KeyL => Key::L,
        KeyCode::KeyM => Key::M, KeyCode::KeyN => Key::N, KeyCode::KeyO => Key::O,
        KeyCode::KeyP => Key::P, KeyCode::KeyQ => Key::Q, KeyCode::KeyR => Key::R,
        KeyCode::KeyS => Key::S, KeyCode::KeyT => Key::T, KeyCode::KeyU => Key::U,
        KeyCode::KeyV => Key::V, KeyCode::KeyW => Key::W, KeyCode::KeyX => Key::X,
        KeyCode::KeyY => Key::Y, KeyCode::KeyZ => Key::Z,
        KeyCode::Digit0 => Key::Num0, KeyCode::Digit1 => Key::Num1, KeyCode::Digit2 => Key::Num2,
        KeyCode::Digit3 => Key::Num3, KeyCode::Digit4 => Key::Num4, KeyCode::Digit5 => Key::Num5,
        KeyCode::Digit6 => Key::Num6, KeyCode::Digit7 => Key::Num7, KeyCode::Digit8 => Key::Num8,
        KeyCode::Digit9 => Key::Num9,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// UI 本体
// ---------------------------------------------------------------------------

fn build_ui(
    ctx: &egui::Context,
    view: &mut ViewState,
    stats: &PanelStats,
    timeline: &TimelineInfo,
    actions: &mut UiActions,
) {
    // タイムラインのキーボードショートカット（←/→ = ±1 スナップショット・
    // Home = 先頭・End = 戻る（最新）・P = 停止/再生）。
    // シークは表示のみで、計算は裏で続く。
    // スライダーなどがキーボードフォーカスを持つときは奪わない。
    if !ctx.wants_keyboard_input() {
        let (delta, home, end, pause) = ctx.input(|i| {
            let delta = if i.key_pressed(egui::Key::ArrowLeft) {
                Some(-1)
            } else if i.key_pressed(egui::Key::ArrowRight) {
                Some(1)
            } else {
                None
            };
            (delta, i.key_pressed(egui::Key::Home), i.key_pressed(egui::Key::End), i.key_pressed(egui::Key::P))
        });
        if let Some(delta) = delta {
            actions.seek_relative = Some(delta);
        }
        if home {
            actions.seek_start = true;
        }
        if end {
            actions.seek_latest = true;
        }
        if pause {
            view.toggle_playback();
        }
    }
    egui::TopBottomPanel::top("status").show(ctx, |ui| {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let accent = color32(view.mode.accent());
            ui.label(egui::RichText::new(format!("● {}", view.mode.label())).color(accent).strong().size(15.0));
            ui.separator();
            ui.label(egui::RichText::new(format!("t = {:>6.2} s", timeline.displayed_time)).monospace().size(18.0).strong().color(match view.playback { Playback::Live => CYAN, Playback::Paused => ORANGE, Playback::Replaying => BLUE }));
            ui.label(egui::RichText::new(format!("/ {:.0} s", timeline.max_time)).monospace().size(12.0).color(DIM));
            ui.separator();
            ui.label(egui::RichText::new(format!("step {} / {}", stats.displayed_step, stats.computed_step)).monospace().size(12.0).color(DIM));
            ui.separator();
            let fps_color = if stats.fps >= 55.0 { GREEN } else if stats.fps >= 30.0 { ORANGE } else { RED };
            ui.label(egui::RichText::new(format!("{:.0} FPS", stats.fps)).monospace().color(fps_color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // 計算の状態（ライブ表示中かどうかに関わらず常に進む）。
                let (compute_label, compute_color) = if stats.finished {
                    ("完了", GREEN)
                } else {
                    ("計算中", CYAN)
                };
                // 表示の状態。停止・再生中は計算状態と併記する（計算は常に進む）。
                let play_state = match view.playback {
                    Playback::Paused => Some(("停止".to_owned(), ORANGE)),
                    Playback::Replaying => Some((format!("再生 ×{}", format_speed(view.replay_speed)), BLUE)),
                    Playback::Live => None,
                };
                if let Some((label, color)) = play_state {
                    ui.label(egui::RichText::new(label).color(color).strong())
                        .on_hover_text(match view.playback {
                            Playback::Replaying => "過去を再生中。計算と履歴の記録は裏で続いています。表示前線に追いつくと自動でライブに戻ります。⏭ ライブ / End でいつでも最新へ。",
                            _ => "時刻だけを停止中（過去を指した既定）。流線はその時刻の流場で流れ続けます。計算は裏で継続。▶ 再生で時刻を進める / ⏭ ライブで最新へ。",
                        });
                    ui.label(egui::RichText::new("・").small().color(DIM));
                }
                // 過去フレームがディスクの保存データ由来なら明示する。
                if !view.playback.follows_live() && timeline.displayed_from_disk {
                    ui.label(egui::RichText::new("💾 保存読込").small().strong().color(GREEN))
                        .on_hover_text("この過去フレームはディスクの保存データ（チェックポイント）から読み込みました。RAM には常駐しません。");
                    ui.label(egui::RichText::new("・").small().color(DIM));
                }
                ui.label(egui::RichText::new(compute_label).color(compute_color).strong());
                ui.label(egui::RichText::new("表示のみ").small().color(DIM));
                // 計算の進捗（計算済み / 計算予定の総時間）。
                let fraction = timeline.computed_fraction();
                let (bar, response) = ui.allocate_exact_size(egui::vec2(70.0, 8.0), egui::Sense::hover());
                ui.painter().rect_filled(bar, egui::CornerRadius::same(4), TROUGH);
                let fill_w = bar.width() * fraction;
                if fill_w > 0.5 {
                    let fill = egui::Rect::from_min_max(bar.min, egui::pos2(bar.left() + fill_w, bar.bottom()));
                    ui.painter().rect_filled(fill, egui::CornerRadius::same(4), ORANGE.gamma_multiply(0.85));
                }
                response.on_hover_text(format!(
                    "計算済み {:.1} / {:.0} s（タイムラインの橙線が計算前線）",
                    timeline.computed_time, timeline.max_time
                ));
                ui.label(egui::RichText::new(format!("{:.0}%", fraction * 100.0)).small().monospace().color(ORANGE));
            });
        });
        ui.add_space(2.0);
    });

    egui::TopBottomPanel::top("presets").show(ctx, |ui| {
        ui.add_space(4.0);
        preset_strip(ui, view, stats);
        ui.add_space(2.0);
    });

    egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
        ui.add_space(2.0);
        tab_bar(ui, view, stats);
        ui.add_space(4.0);
        active_filters_strip(ui, view);
        ui.add_space(2.0);
    });

    egui::TopBottomPanel::bottom("timeline").show(ctx, |ui| {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let (pause_label, pause_hover) = match view.playback {
                Playback::Paused => ("▶ 再生", "時刻をこの地点から前へ進めます（キー P）。流線はすでにこの時刻の流場で流れています。計算は裏で継続。表示前線に追いつくと自動でライブに戻ります。"),
                Playback::Replaying => ("⏸ 停止", "時刻の進行を止めます（キー P）。流線はその時刻の流場で流れ続けます。計算は裏で続いています。"),
                Playback::Live => ("⏸ 停止", "ライブの時刻をこのフレームで止めます（キー P）。流線は流れ続けます。計算は裏で続きます。過去を指すと自動で停止します。"),
            };
            if ui.button(pause_label).on_hover_text(pause_hover).clicked() {
                view.toggle_playback();
            }
            if ui.button("⏮ 先頭").on_hover_text("計算開始時点（t=0）へ戻ります（Home キー）。t=0 はアンカーとして常駐。過去は保存データから読み込みます。計算は止まりません。").clicked() {
                actions.seek_start = true;
            }
            if ui.button("◀ 前").on_hover_text("1 シーク点前へ（← キー）。直近は細かく、過去は保存点（チェックポイント）単位で移動します。計算は止まりません。").clicked() {
                actions.seek_relative = Some(-1);
            }
            if ui.button("次 ▶").on_hover_text("1 シーク点先へ（→ キー）。最新に着くとライブ追従に戻ります。計算は止まりません。").clicked() {
                actions.seek_relative = Some(1);
            }
            // ⏭ ライブボタン。停止・再生中は青く強調して戻り先（表示前線）を明示する。
            let mut live_button = egui::Button::new("⏭ ライブ");
            if !view.playback.follows_live() {
                live_button = live_button
                    .fill(BLUE.gamma_multiply(0.30))
                    .stroke(egui::Stroke::new(1.0, BLUE));
            }
            if ui.add(live_button).on_hover_text("最新の表示（計算の約3秒前 = 表示前線）へ戻り、ライブ追従を再開します（End キー）。計算は止まりません。").clicked() {
                actions.seek_latest = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let fraction = timeline.computed_fraction();
                ui.label(egui::RichText::new(format!("計算済み {:.0}%", fraction * 100.0)).small().strong().monospace().color(ORANGE));
                let (bar, response) = ui.allocate_exact_size(egui::vec2(90.0, 8.0), egui::Sense::hover());
                ui.painter().rect_filled(bar, egui::CornerRadius::same(4), TROUGH);
                let fill_w = bar.width() * fraction;
                if fill_w > 0.5 {
                    let fill = egui::Rect::from_min_max(bar.min, egui::pos2(bar.left() + fill_w, bar.bottom()));
                    ui.painter().rect_filled(fill, egui::CornerRadius::same(4), ORANGE.gamma_multiply(0.85));
                }
                response.on_hover_text(format!(
                    "計算済み {:.1} / {:.0} s。スライダーの橙線が計算前線で、その先は未計算です。",
                    timeline.computed_time, timeline.max_time
                ));
                ui.label(egui::RichText::new(format!("{:.1} / {:.0} s", timeline.computed_time, timeline.max_time)).small().monospace().color(DIM));
            });
        });
        timeline_widget(ui, timeline, view.playback, actions);
        // 再生速度（▶ 再生の進み幅）と状態の案内。独立した行で折り返し可能に。
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("再生速度").small().color(DIM));
            for speed in REPLAY_SPEEDS {
                let selected = (view.replay_speed - speed).abs() < 1.0e-3;
                let label = format!("×{}", format_speed(speed));
                let mut button = egui::Button::new(egui::RichText::new(label).small().color(if selected { TEXT } else { DIM }));
                if selected {
                    button = button.fill(BLUE.gamma_multiply(0.30)).stroke(egui::Stroke::new(1.0, BLUE));
                }
                if ui.add(button).on_hover_text(format!("実時間1秒あたりに {:.1} シミュレーション秒進めて再生します。", speed)).clicked() {
                    view.replay_speed = speed;
                }
            }
            match view.playback {
                Playback::Replaying => {
                    let remaining = (timeline.end_time - timeline.displayed_time).max(0.0)
                        / view.replay_speed.max(0.1) as f64;
                    ui.label(egui::RichText::new(format!("再生中 t {:.1} s — あと約 {:.0} 秒でライブ（前線 {:.1} s）", timeline.displayed_time, remaining, timeline.end_time)).small().strong().color(BLUE))
                }
                Playback::Paused => ui.label(egui::RichText::new(format!("時刻停止 t {:.1} s — 流線はこの時刻の場で流れています / ▶再生で時刻を進める / ⏭ライブで最新へ", timeline.displayed_time)).small().strong().color(ORANGE)),
                Playback::Live => ui.label(egui::RichText::new("ライブ（3秒遅延前線に追従）。過去を指すと時刻が止まります（流線は流れ続けます）").small().color(DIM)),
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("再生可能").small().strong().color(CYAN));
            ui.label(egui::RichText::new(format!("{:.1}–{:.1} s", timeline.start_time, timeline.end_time)).small().monospace().color(CYAN));
            if timeline.checkpoint_dir.is_some() {
                ui.label(egui::RichText::new(format!(
                    "（保存 {} 点 ・ ≈{:.1} s ごと ・ 直近 RAM {} 点 ・ 遅延 {:.0} s）",
                    timeline.checkpoint_count,
                    timeline.checkpoint_interval_steps as f64 * timeline.dt_seconds as f64,
                    timeline.ram_len,
                    timeline.delay_seconds
                )).small().color(DIM));
                ui.label(egui::RichText::new("緑ティック＝保存点。過去は保存データから読み込みます。暗い部分＝未計算。").small().color(DIM));
            } else {
                ui.label(egui::RichText::new(format!(
                    "（履歴 {} 点 ・ 全期間 RAM 保持 ・ 約 {:.2} s ごと ・ 遅延 {:.0} s）",
                    timeline.history_len,
                    timeline.snapshot_interval_steps as f64 * timeline.dt_seconds as f64,
                    timeline.delay_seconds
                )).small().color(DIM));
                ui.label(egui::RichText::new("暗い部分＝未計算。過去は破棄されないので、計算済みならどこへでも戻れます。").small().color(DIM));
            }
        });
        egui::CollapsingHeader::new(
            egui::RichText::new("データ構造と時計（データの流れ）").small().strong().color(DIM),
        )
        .default_open(false)
        .show(ui, |ui| data_structure_section(ui, view, stats, timeline));
        ui.add_space(4.0);
    });

    egui::CentralPanel::default().show(ctx, |ui| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.label(egui::RichText::new(view.panel_tab.hint()).small().color(DIM));
            ui.add_space(2.0);
            match view.panel_tab {
                PanelTab::Observe => {
                    mode_section(ui, view);
                    ui.add_space(6.0);
                    streamline_section(ui, view);
                }
                PanelTab::Area => {
                    band_section(ui, view, stats);
                    ui.add_space(6.0);
                    region_section(ui, view, stats);
                }
                PanelTab::Rivers => rivers_section(ui, view, stats),
                PanelTab::Analysis => {
                    upwelling_section(ui, view, stats);
                    ui.add_space(6.0);
                    profile_section(ui, view, stats);
                    ui.add_space(6.0);
                    section_section(ui, view);
                    ui.add_space(6.0);
                    plankton_section(ui, view, stats, actions);
                }
                PanelTab::Terrain => bathymetry_section(ui, view, actions),
            }
            ui.add_space(8.0);
            ui.separator();
            ui.label(egui::RichText::new("すべての設定は表示のみ。ソルバー・入力データは変更しません。").small().color(DIM));
            ui.label(egui::RichText::new("ショートカット（メイン窓）: 1–7 色分けモード ・ 0 湧昇解除 ・ R 全域表示 ・ B 地形のみ ・ F PNG保存 ・ P 停止/再生 ・ WASD+右ドラッグ カメラ").small().color(DIM));
            ui.label(egui::RichText::new("ショートカット（このパネル）: ←/→ 1スナップショット移動 ・ Home 先頭 ・ End 戻る（最新） ・ P 停止/再生（時刻の停止・流線は流れ続ける・計算は常に継続）").small().color(DIM));
        });
    });
}

fn header(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::CollapsingHeader::new(egui::RichText::new(title).strong().size(14.0).color(TEXT))
        .default_open(true)
        .show(ui, body);
}

/// ワンクリック観察プリセット（常時表示）。
///
/// 「何を見たいか」ごとにモード・深度バンド・色範囲を一度に設定し、
/// 関連するタブへ自動で移動する。すべて表示専用で、ソルバーは不変。
fn preset_strip(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats) {
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("ワンクリック観察").small().strong().color(DIM));
        let presets: [(&str, [f32; 3], &str); 4] = [
            (
                "淡水プルーム",
                ViewMode::Salinity.accent(),
                "塩分モード＋表層 0–200 m＋プルームが見やすい色範囲（30–34.5 PSU）を一度に設定します。「河川」タブへ移動し、河口ごとのズーム観察もできます。",
            ),
            (
                "黒潮・流速",
                ViewMode::Speed.accent(),
                "流速モード＋表層バンド＋基準流速 1.5 m/s を一度に設定します。遅い=青 → 速い=赤 で黒潮の流軸を追えます。",
            ),
            (
                "湧昇",
                ViewMode::Upwelling.accent(),
                "湧昇モード＋鉛直強調50×＋データ依存の抽出しきい値＋中心マーカー＋最強中心への断面を一度に設定します。",
            ),
            (
                "プランクトン",
                ViewMode::Plankton.accent(),
                "プランクトンモード＋P ボリューム表示（全層）＋鉛直断面（P 背景・w 矢印）＋観測初期化 NPZD+Si＋時間加速を一度に設定し、全層バンドへ切り替えます。表層・亜表層・中層のブルームと沈降・深層栄養塩を 3次元で観察。実水温・実塩分・太陽光・河川栄養塩・海底再鉱化に駆動されます。",
            ),
        ];
        for (index, (label, accent, hover)) in presets.iter().enumerate() {
            let accent = color32(*accent);
            let button = egui::Button::new(
                egui::RichText::new(format!("▶ {label}")).strong().size(13.0).color(egui::Color32::WHITE),
            )
            .fill(accent.gamma_multiply(0.22))
            .stroke(egui::Stroke::new(1.0, accent.gamma_multiply(0.8)));
            if ui.add(button).on_hover_text(*hover).clicked() {
                match index {
                    0 => view.apply_salinity_preset(),
                    1 => view.apply_speed_preset(),
                    2 => view.apply_upwelling_preset(stats.max_up_mm_s, stats.hotspots.first()),
                    _ => view.apply_plankton_preset(),
                }
            }
        }
        if ui.button("リセット").on_hover_text(
            "色分け・深度バンド・表示領域・抽出・断面を既定へ戻します。流線本数・軌跡長・生物パラメータは保持。ソルバー・データは変更しません。",
        ).clicked() {
            view.reset_display();
        }
    });
}

/// パネルタブ。設定を「やりたいこと」ごとにまとめ、長い一本スクロールを避ける。
fn tab_bar(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats) {
    ui.horizontal(|ui| {
        let gaps = (PanelTab::ALL.len() - 1) as f32 * ui.spacing().item_spacing.x;
        let width = ((ui.available_width() - gaps) / PanelTab::ALL.len() as f32).max(60.0);
        for tab in PanelTab::ALL {
            let selected = view.panel_tab == tab;
            let label = if tab == PanelTab::Rivers {
                let enabled = stats.rivers.iter().filter(|river| river.enabled).count();
                if enabled > 0 { format!("河川 ({enabled})") } else { tab.label().to_owned() }
            } else {
                tab.label().to_owned()
            };
            let button = egui::Button::new(
                egui::RichText::new(label).size(14.0).strong()
                    .color(if selected { egui::Color32::WHITE } else { TEXT }),
            )
            .fill(if selected { CYAN.gamma_multiply(0.25) } else { CARD })
            .stroke(egui::Stroke::new(1.0, if selected { CYAN } else { LINE }));
            if ui.add_sized([width, 30.0], button).on_hover_text(tab.hint()).clicked() {
                view.panel_tab = tab;
            }
        }
    });
}

/// 「いまの表示」チップ: 効いている表示フィルタを可視化し、ワンクリックで個別解除。
///
/// 深度バンド・領域切り出し・抽出・鉛直強調などの隠れた状態を常に見せることで、
/// 「なぜ流線が見えないのか」を防ぐ。すべて表示専用で、ソルバーは不変。
fn active_filters_strip(ui: &mut egui::Ui, view: &mut ViewState) {
    #[derive(Clone, Copy)]
    enum Clear {
        Band,
        Region,
        UpGate,
        SalGate,
        BioGate,
        Boost,
        Section,
        Terrain,
        Fraction,
        Resume,
        TracerFreeze,
    }
    let mut chips: Vec<(String, egui::Color32, Clear)> = Vec::new();
    if view.depth_band.0 > 0.5 || view.depth_band.1 < view.max_depth_m - 0.5 {
        chips.push((format!("深度 {:.0}–{:.0} m", view.depth_band.0, view.depth_band.1), CYAN, Clear::Band));
    }
    if view.region_active() {
        chips.push(("領域切り出し".to_owned(), CYAN, Clear::Region));
    }
    if view.gate_mm_s > 0.0 {
        chips.push((format!("湧昇抽出 ≥{:.1} mm/s", view.gate_mm_s), ORANGE, Clear::UpGate));
    }
    if view.salinity_gate_psu > 0.0 {
        chips.push((format!("淡水抽出 ≤{:.1} PSU", view.salinity_gate_psu), BLUE, Clear::SalGate));
    }
    if view.plankton_gate_mmol > 0.0 {
        chips.push((format!("ブルーム抽出 ≥{:.2}", view.plankton_gate_mmol), GREEN, Clear::BioGate));
    }
    if view.vertical_boost > 1.01 {
        chips.push((format!("鉛直強調 ×{:.0}", view.vertical_boost), ORANGE, Clear::Boost));
    }
    if view.section.enabled {
        chips.push(("断面".to_owned(), CYAN, Clear::Section));
    }
    if view.bathymetry.enabled {
        chips.push(("地形のみ".to_owned(), BLUE, Clear::Terrain));
    }
    if view.flow_fraction < 0.999 {
        chips.push((format!("流線 {:.0}%", view.flow_fraction * 100.0), CYAN, Clear::Fraction));
    }
    if view.playback == Playback::Paused {
        chips.push(("停止中 → ライブ".to_owned(), ORANGE, Clear::Resume));
    }
    if view.playback == Playback::Replaying {
        chips.push(("再生中 → ライブ".to_owned(), BLUE, Clear::Resume));
    }
    if view.tracer_freeze {
        chips.push(("流線凍結".to_owned(), ORANGE, Clear::TracerFreeze));
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("いまの表示").small().strong().color(DIM));
        if chips.is_empty() {
            ui.label(egui::RichText::new("全域 ・ 全層 ・ フィルタなし（標準表示）").small().color(DIM));
            return;
        }
        for (label, color, clear) in chips {
            let resume = matches!(clear, Clear::Resume);
            let text = if resume { label } else { format!("{label} ×") };
            let button = egui::Button::new(egui::RichText::new(text).small().color(TEXT))
                .fill(color.gamma_multiply(0.16))
                .stroke(egui::Stroke::new(1.0, color.gamma_multiply(0.7)));
            let hover = if resume {
                "クリックでライブ追従に戻ります（計算は裏で続いていました）。"
            } else {
                "クリックでこの設定だけを解除します（表示のみ・他の設定は保持）。"
            };
            if ui.add(button).on_hover_text(hover).clicked() {
                match clear {
                    Clear::Band => view.apply_band_preset(BandPreset::All),
                    Clear::Region => view.reset_region(),
                    Clear::UpGate => {
                        view.gate_mm_s = 0.0;
                        view.upward_only = false;
                    }
                    Clear::SalGate => view.salinity_gate_psu = 0.0,
                    Clear::BioGate => view.plankton_gate_mmol = 0.0,
                    Clear::Boost => view.vertical_boost = 1.0,
                    Clear::Section => view.section.enabled = false,
                    Clear::Terrain => view.set_bathymetry_enabled(false),
                    Clear::Fraction => view.set_fraction(1.0),
                    Clear::Resume => view.go_live(),
                    Clear::TracerFreeze => view.tracer_freeze = false,
                }
            }
        }
    });
}

fn mode_section(ui: &mut egui::Ui, view: &mut ViewState) {
    header(ui, "色分けモード（何で色を付けるか）", |ui| {
        let modes = [
            ViewMode::Neutral,
            ViewMode::Temperature,
            ViewMode::Upwelling,
            ViewMode::Speed,
            ViewMode::Origin,
            ViewMode::Plankton,
            ViewMode::Salinity,
        ];
        for (row_index, row) in modes.chunks(2).enumerate() {
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 8.0) * 0.5;
                for (col_index, &mode) in row.iter().enumerate() {
                    let key = row_index * 2 + col_index + 1;
                    let selected = view.mode == mode;
                    let accent = color32(mode.accent());
                    let fill = if selected { accent.gamma_multiply(0.28) } else { CARD };
                    let text_color = if selected { egui::Color32::WHITE } else { TEXT };
                    let button = egui::Button::new(
                        egui::RichText::new(format!("{key}  {}", mode.label())).size(15.0).color(text_color),
                    )
                    .fill(fill)
                    .stroke(egui::Stroke::new(1.0, if selected { accent } else { LINE }));
                    if ui.add_sized([width, 30.0], button)
                        .on_hover_text(format!("{}（メイン窓のキー {key}）", mode.description()))
                        .clicked()
                    {
                        view.set_mode(mode);
                    }
                }
            });
        }
        ui.label(egui::RichText::new(view.mode.description()).small().color(DIM));
        legend(ui, view);
    });
}

fn legend(ui: &mut egui::Ui, view: &mut ViewState) {
    match view.mode {
        ViewMode::Neutral => {
            ui.horizontal(|ui| {
                swatch(ui, CYAN);
                ui.label(egui::RichText::new("流向トレーサー（一色）").small().color(DIM));
            });
        }
        ViewMode::Temperature => {
            ui.horizontal_wrapped(|ui| {
                for (label, c) in [
                    ("上昇", temperature_anomaly_color(0.0, 0.02)),
                    ("下降", temperature_anomaly_color(0.0, -0.02)),
                    ("暖水", temperature_anomaly_color(0.8, 0.0)),
                    ("冷水", temperature_anomaly_color(-0.8, 0.0)),
                ] {
                    swatch(ui, color32(c));
                    ui.label(egui::RichText::new(label).small().color(DIM));
                }
            });
        }
        ViewMode::Upwelling => {
            let reference = view.vertical_reference_mm_s * 1.0e-3;
            gradient_strip(ui, 14.0, |t| vertical_color((t * 2.0 - 1.0) * reference, reference));
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("-{:.1}", view.vertical_reference_mm_s)).small().monospace().color(BLUE));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("+{:.1} mm/s", view.vertical_reference_mm_s)).small().monospace().color(ORANGE));
                });
            });
            ui.add(egui::Slider::new(&mut view.vertical_reference_mm_s, 0.2..=10.0).text("色スケール").suffix(" mm/s").max_decimals(1));
        }
        ViewMode::Speed => {
            let reference = view.speed_reference_mps;
            gradient_strip(ui, 14.0, |t| speed_color(t * reference, reference));
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("0").small().monospace().color(DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("{:.1} m/s", reference)).small().monospace().color(DIM));
                });
            });
            ui.add(egui::Slider::new(&mut view.speed_reference_mps, 0.2..=2.0).text("基準流速").suffix(" m/s").max_decimals(1));
        }
        ViewMode::Origin => {
            let max_depth = view.max_depth_m;
            gradient_strip(ui, 14.0, |t| origin_depth_color(t * max_depth, max_depth));
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("0 m（浅い起源）").small().monospace().color(DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("{:.0} m（深い起源）", max_depth)).small().monospace().color(color32([0.62, 0.35, 0.95])));
                });
            });
            ui.label(egui::RichText::new("色は粒子の開始点の深さで固定。紫の軌跡が浅い層まで上がって見えれば湧昇です。").small().color(DIM));
        }
        ViewMode::Plankton => {
            let reference = view.plankton_reference_mmol.max(0.01);
            gradient_strip(ui, 14.0, |t| plankton_color(t * reference, reference));
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("0").small().monospace().color(DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("{:.1} mmol/m³", reference)).small().monospace().color(GREEN));
                });
            });
            ui.label(egui::RichText::new("ブルームが黄緑で光ります。粒子は自身の深さの濃度で色付き（表層だけではない）。ボリューム表示・鉛直断面（P/D/N/Si）・鉛直プロファイルで 3次元構造を観察できます。初期場は衛星観測アンカー（以深は仮定）。データソースはプランクトンセクションで切替。").small().color(DIM));
        }
        ViewMode::Salinity => {
            let lo = view.salinity_min_psu;
            let hi = view.salinity_max_psu;
            gradient_strip(ui, 14.0, |t| salinity_color(lo + (hi - lo) * t, lo, hi));
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{:.1} PSU（淡水）", lo)).small().monospace().color(BLUE));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("{:.1} PSU（海水）", hi)).small().monospace().color(RED));
                });
            });
            ui.label(egui::RichText::new("青=淡水 / 白=混合 / 赤=海水。外洋は約 34.5 PSU なので、色範囲を狭めるほど河川の淡水プルームがくっきり見えます。").small().color(DIM));
            if ui.small_button("「河川」タブで色範囲・抽出を調整 →").on_hover_text("塩分コントラストのスライダー・自動コントラスト・淡水抽出は「河川」タブにまとまっています。").clicked() {
                view.panel_tab = PanelTab::Rivers;
            }
        }
    }
}

fn swatch(ui: &mut egui::Ui, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 12.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, egui::CornerRadius::same(3), color);
}

fn gradient_strip(ui: &mut egui::Ui, height: f32, sample: impl Fn(f32) -> [f32; 3]) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::hover());
    let n = 48;
    for i in 0..n {
        let t0 = i as f32 / n as f32;
        let x0 = rect.left() + rect.width() * t0;
        let x1 = rect.left() + rect.width() * (i + 1) as f32 / n as f32;
        ui.painter().rect_filled(
            egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x1 + 0.5, rect.bottom())),
            egui::CornerRadius::ZERO,
            color32(sample(t0)),
        );
    }
}

/// 海底地形のみビュー（スライド作成用・表示専用）。
///
/// 深度別カラー＋陰影起伏で海底を描き、流線などの動的オーバーレイを隠す。
/// PNG 保存ボタンは通常モードでも使える（現在のメインビューを保存）。
fn bathymetry_section(ui: &mut egui::Ui, view: &mut ViewState, actions: &mut UiActions) {
    header(ui, "海底地形ビュー（スライド用）", |ui| {
        let mut enabled = view.bathymetry.enabled;
        if ui.checkbox(&mut enabled, "地形のみ表示（流線・粒子・海面などを隠す）").changed() {
            view.set_bathymetry_enabled(enabled);
        }
        ui.add_enabled_ui(view.bathymetry.enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("深度カラー").small().color(DIM));
                egui::ComboBox::from_id_salt("bathy_palette")
                    .selected_text(view.bathymetry.palette.label())
                    .show_ui(ui, |ui| {
                        for palette in BathymetryPalette::ALL {
                            ui.selectable_value(&mut view.bathymetry.palette, palette, palette.label());
                        }
                    });
            });
            let palette = view.bathymetry.palette;
            gradient_strip(ui, 14.0, |t| palette.color(t));
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("0 m（浅）").small().monospace().color(DIM));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("{:.0} m（深）", view.bathymetry.depth_max_m)).small().monospace().color(CYAN));
                });
            });
            if ui.checkbox(&mut view.bathymetry.auto_depth, "深い端をデータ最大水深に自動設定").changed() {
                view.sync_bathymetry_depth();
            }
            ui.add_enabled_ui(!view.bathymetry.auto_depth, |ui| {
                let mut deep = view.bathymetry.depth_max_m;
                if ui.add(egui::Slider::new(&mut deep, 100.0..=6000.0).text("深い端").suffix(" m").max_decimals(0)).changed() {
                    view.bathymetry.depth_max_m = deep;
                }
            });
            ui.add(egui::Slider::new(&mut view.bathymetry.hillshade, 0.0..=1.0).text("陰影起伏").max_decimals(2));
            ui.add(egui::Slider::new(&mut view.bathymetry.sun_azimuth_deg, 0.0..=360.0).text("光の方位").suffix("°").max_decimals(0));
            ui.add(egui::Slider::new(&mut view.bathymetry.sun_elevation_deg, 10.0..=80.0).text("光の仰角").suffix("°").max_decimals(0));
            ui.checkbox(&mut view.bathymetry.contour_bands, "等深線バンド（深度ごとの暗線）");
            ui.add_enabled_ui(view.bathymetry.contour_bands, |ui| {
                ui.add(egui::Slider::new(&mut view.bathymetry.contour_interval_m, 50.0..=1000.0).text("バンド間隔").suffix(" m").max_decimals(0));
            });
            ui.checkbox(&mut view.bathymetry.show_contour_lines, "等深線（ライン）を重ねる");
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("陸地").small().color(DIM));
                egui::ComboBox::from_id_salt("bathy_land")
                    .selected_text(view.bathymetry.land.label())
                    .show_ui(ui, |ui| {
                        for land in LandStyle::ALL {
                            ui.selectable_value(&mut view.bathymetry.land, land, land.label());
                        }
                    });
            });
            ui.checkbox(&mut view.bathymetry.light_background, "明色背景（スライド・印刷向き）");
        });
        ui.separator();
        let capture = egui::Button::new(
            egui::RichText::new("PNG 保存（スライド用・キー F）").strong().size(14.0).color(egui::Color32::WHITE),
        )
        .fill(CYAN.gamma_multiply(0.30))
        .stroke(egui::Stroke::new(1.0, CYAN));
        if ui.add(capture).on_hover_text(
            "現在のメインビューを runs/<case>/captures/ に PNG 保存します。地形のみモードと組み合わせるとクリーンな海底地形図になります。",
        ).clicked() {
            actions.capture_png = true;
        }
        ui.label(egui::RichText::new("地形のみモードは表示専用です。海底の標高データ（GEBCO）は変更せず、深度で色分けして陰影起伏を付けています。キー B で切替。").small().color(DIM));
    });
}

/// 表示領域（どこからどこまでだけ表示するか）。
/// 流線・断面・湧昇中心をこの経度帯・緯度帯に切り出す。表示専用。
fn region_section(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats) {
    header(ui, "表示領域（この範囲だけ表示）", |ui| {
        ui.horizontal_wrapped(|ui| {
            let is_full = !view.region_active();
            let full_btn = egui::Button::new("全域 (R)")
                .fill(if is_full { CYAN.gamma_multiply(0.25) } else { CARD })
                .stroke(egui::Stroke::new(1.0, if is_full { CYAN } else { LINE }));
            if ui.add(full_btn).on_hover_text("計算領域全体を表示します（キー R）。").clicked() {
                view.reset_region();
            }
            let half_btn = egui::Button::new("中央半分")
                .fill(if !is_full { CYAN.gamma_multiply(0.25) } else { CARD })
                .stroke(egui::Stroke::new(1.0, if !is_full { CYAN } else { LINE }));
            if ui.add(half_btn).on_hover_text("計算領域の中央半分だけを表示します。").clicked() {
                view.apply_region_center_half();
            }
            let badge = if view.region_active() { ("切り出し中", ORANGE) } else { ("全域", DIM) };
            ui.label(egui::RichText::new(badge.0).small().strong().color(badge.1));
        });
        let mut lon0 = view.display_lon.0;
        let mut lon1 = view.display_lon.1;
        let mut lat0 = view.display_lat.0;
        let mut lat1 = view.display_lat.1;
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut lon0, view.lon_range.0..=view.lon_range.1).text("西端").suffix(" °E").max_decimals(2));
            ui.add(egui::Slider::new(&mut lon1, view.lon_range.0..=view.lon_range.1).text("東端").suffix(" °E").max_decimals(2));
        });
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut lat0, view.lat_range.0..=view.lat_range.1).text("南端").suffix(" °N").max_decimals(2));
            ui.add(egui::Slider::new(&mut lat1, view.lat_range.0..=view.lat_range.1).text("北端").suffix(" °N").max_decimals(2));
        });
        view.set_region(lon0, lon1, lat0, lat1);
        ui.label(egui::RichText::new(format!(
            "表示: {:.2}–{:.2}°E / {:.2}–{:.2}°N ・ シード {} 本",
            view.display_lon.0, view.display_lon.1, view.display_lat.0, view.display_lat.1, stats.band_seed_count
        )).small().color(CYAN));
        ui.label(egui::RichText::new("流線・断面・湧昇中心をこの範囲に切り出します。シードは領域内で選び直すので密度は保たれます。計算は変わりません。").small().color(DIM));
    });
}

fn band_section(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats) {
    header(ui, "深度バンド（この深さ帯の流線だけ表示）", |ui| {
        ui.horizontal_wrapped(|ui| {
            for preset in [BandPreset::All, BandPreset::Surface, BandPreset::Middle, BandPreset::Deep] {
                let selected = match preset {
                    BandPreset::All => view.depth_band.0 == 0.0 && view.depth_band.1 == view.max_depth_m,
                    BandPreset::Surface => view.depth_band.0 == 0.0 && view.depth_band.1 <= 200.0,
                    BandPreset::Middle => view.depth_band.0 >= 200.0 && view.depth_band.1 <= 1000.0,
                    BandPreset::Deep => view.depth_band.0 >= 1000.0,
                };
                let btn = egui::Button::new(preset.label())
                    .fill(if selected { CYAN.gamma_multiply(0.25) } else { CARD })
                    .stroke(egui::Stroke::new(1.0, if selected { CYAN } else { LINE }));
                if ui.add(btn).clicked() {
                    view.apply_band_preset(preset);
                }
            }
        });
        let mut shallow = view.depth_band.0;
        let mut deep = view.depth_band.1;
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut shallow, 0.0..=view.max_depth_m).text("浅い側").suffix(" m").max_decimals(0));
            ui.add(egui::Slider::new(&mut deep, 0.0..=view.max_depth_m).text("深い側").suffix(" m").max_decimals(0));
        });
        view.set_band(shallow, deep);
        ui.label(egui::RichText::new(format!("表示: {:.0} – {:.0} m ・ シード {} 本", view.depth_band.0, view.depth_band.1, stats.band_seed_count)).small().color(CYAN));
        ui.label(egui::RichText::new("深度で流線を絞り込みます（計算は変わりません）。モデル層は 250 m 間隔です。").small().color(DIM));
    });
}

/// 河川タブ: 淡水プルーム観察の入口・塩分コントラスト・河川カード。
///
/// 河川の設定（流量・水温・有効/無効）は設定ファイル由来で、ここは
/// 状態の確認と「観察のしかた」の操作に徹する。すべて表示専用。
fn rivers_section(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats) {
    header(ui, "淡水プルーム観察（河川流入を色で追う）", |ui| {
        let preset = egui::Button::new(
            egui::RichText::new("▶ 淡水プルーム観察を開始（ワンクリック設定）").strong().size(14.0).color(egui::Color32::WHITE),
        )
        .fill(BLUE.gamma_multiply(0.30))
        .stroke(egui::Stroke::new(1.0, BLUE));
        if ui.add(preset).on_hover_text(
            "塩分モード・表層バンド（0–200 m）・プルームが見やすい色範囲（30–34.5 PSU）を一度に設定し、湧昇抽出や断面はオフにします。",
        ).clicked() {
            view.apply_salinity_preset();
        }
        ui.label(egui::RichText::new("河川から入った淡水は塩分を下げるので、塩分モードで青いプルームとして見えます。陸地には実河道（OSM の蛇行・分流）が青い帯で描かれ、赤いビーコンが河口を示します。").small().color(DIM));
        ui.checkbox(&mut view.show_river_channels, "陸地に実河道を描く（OSM 中心線・表示のみ）")
            .on_hover_text("OpenStreetMap の河道中心線を地形に沿って幅付きの帯で描きます。オフにすると河口ビーコンのみ。ソルバー・データは不変。");
        if stats.rivers.iter().all(|river| river.channel.is_none()) {
            ui.label(egui::RichText::new("実河道データが未取得です。`cargo run -p simulator -- get --river-channels` で取得すると陸地に実際の蛇行が描かれます（未取得時は河口ビーコンのみ）。").small().color(ORANGE));
        }
        if view.mode != ViewMode::Salinity {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("現在のモードは「{}」。プルームを見るには塩分モードへ。", view.mode.label())).small().color(ORANGE));
                if ui.small_button("塩分モードへ（キー 7）").clicked() {
                    view.set_mode(ViewMode::Salinity);
                }
            });
        }
    });
    ui.add_space(6.0);
    salinity_contrast_section(ui, view, stats);
    ui.add_space(6.0);
    header(ui, "河川一覧（設定ファイル由来）", |ui| {
        if stats.rivers.is_empty() {
            ui.label(egui::RichText::new("河川流入が設定されていません。apps/simulator/config/simulator.json の simulation.rivers に追加してください。").small().color(ORANGE));
        } else {
            for river in &stats.rivers {
                river_card(ui, view, river);
                ui.add_space(4.0);
            }
        }
        ui.label(egui::RichText::new("流量・水温・塩分は simulator.json の simulation.rivers で設定します（平年値 / 時系列CSV / 国交省水文API）。変更は設定ファイルを編集して再起動してください。").small().color(DIM));
    });
}

/// 塩分カラーのコントラスト調整（プルームが見えるかの鍵）。
///
/// 外洋（約 34.5 PSU）とプルームの差は小さいので、色範囲を実データに
/// 合わせて狭めるほど色変化が集中してくっきり見える。表示専用。
fn salinity_contrast_section(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats) {
    header(ui, "塩分色のコントラスト（ここがプルームの見え方の鍵）", |ui| {
        if let Some(surface) = &stats.surface_salinity {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("表層塩分（表示領域内）").small().color(DIM));
                ui.label(egui::RichText::new(format!("最小 {:.2}", surface.min_psu)).small().monospace().color(BLUE));
                ui.label(egui::RichText::new(format!("平均 {:.2}", surface.mean_psu)).small().monospace().color(TEXT));
                ui.label(egui::RichText::new(format!("最大 {:.2} PSU", surface.max_psu)).small().monospace().color(RED));
            });
            let fraction = surface.fresh_fraction.clamp(0.0, 1.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 10.0), egui::Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, egui::CornerRadius::same(4), TROUGH);
            if fraction > 0.0 {
                let fill = egui::Rect::from_min_max(rect.min, egui::pos2(rect.left() + rect.width() * fraction, rect.bottom()));
                painter.rect_filled(fill, egui::CornerRadius::same(4), BLUE);
            }
            ui.label(egui::RichText::new(format!(
                "淡水の影響（33 PSU 未満）: {:.1}% ・ 海域 {} セル",
                fraction * 100.0, surface.water_cells
            )).small().monospace().color(DIM));
        } else {
            ui.label(egui::RichText::new("表層塩分を集計中です（約0.5秒ごとに更新）。").small().color(DIM));
        }
        ui.separator();
        let lo = view.salinity_min_psu;
        let hi = view.salinity_max_psu;
        gradient_strip(ui, 14.0, |t| salinity_color(lo + (hi - lo) * t, lo, hi));
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("{:.1} PSU = 青（淡水）", lo)).small().monospace().color(BLUE));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(format!("{:.1} PSU = 赤（海水）", hi)).small().monospace().color(RED));
            });
        });
        let mut min = view.salinity_min_psu;
        let mut max = view.salinity_max_psu;
        ui.add(egui::Slider::new(&mut min, 0.0..=40.0).text("色範囲の下限（淡水側）").suffix(" PSU").max_decimals(1));
        ui.add(egui::Slider::new(&mut max, 0.0..=40.0).text("色範囲の上限（海水側）").suffix(" PSU").max_decimals(1));
        view.set_salinity_range(min, max);
        ui.horizontal(|ui| {
            let auto = egui::Button::new("自動コントラスト（今の海に合わせる）");
            if ui.add_enabled(stats.surface_salinity.is_some(), auto).on_hover_text(
                "表示領域内の表層塩分の実測最小・最大に合わせて色範囲を狭めます。プルームの小さな塩分差に色が集中します。",
            ).clicked() {
                if let Some(surface) = &stats.surface_salinity {
                    view.auto_salinity_range(surface.min_psu, surface.max_psu);
                }
            }
            if ui.button("プルーム標準（30–34.5）").on_hover_text("河川プルーム観察の標準色範囲へ戻します。").clicked() {
                view.set_salinity_range(30.0, 34.5);
            }
        });
        ui.add(egui::Slider::new(&mut view.salinity_gate_psu, 0.0..=35.0).text("淡水抽出（この塩分以下だけ描く）").suffix(" PSU").max_decimals(1));
        ui.label(egui::RichText::new("抽出 0 でオフ。例えば 33 にすると淡水プルームの流線だけが残ります。色範囲・抽出とも表示専用で、データは変更しません。").small().color(DIM));
    });
}

/// 河川1本の設定カード（状態の確認と河口ズーム観察）。
fn river_card(ui: &mut egui::Ui, view: &mut ViewState, river: &RiverInfo) {
    egui::Frame::new()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0, if river.enabled { LINE } else { TROUGH }))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let status_color = if river.enabled { GREEN } else { DIM };
                ui.label(egui::RichText::new("●").color(status_color));
                ui.label(egui::RichText::new(&river.name).strong().size(15.0).color(if river.enabled { TEXT } else { DIM }))
                    .on_hover_text(format!("設定キー: {}", river.id));
                ui.label(egui::RichText::new(if river.enabled { "有効" } else { "無効" }).small().strong().color(status_color));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(river.source.label()).small().color(CYAN)).on_hover_text("流量データの出どころ（設定ファイル由来）");
                });
            });
            ui.label(egui::RichText::new(format!(
                "流量 {:.0} m³/s ・ 水温 {:.1} °C ・ 塩分 {:.1} PSU",
                river.flow_m3_s, river.temperature_c, river.salinity_psu
            )).monospace().size(12.5).color(TEXT));
            ui.label(egui::RichText::new(format!(
                "栄養塩（平年値の仮定）: N {:.0} ・ Si {:.0} mmol/m³ → 河口施肥",
                river.nitrate_mmol_m3, river.silicate_mmol_m3
            )).small().monospace().color(GREEN))
                .on_hover_text("表示専用のプランクトンモデル（NPZD+Si）の河口施肥に使う N・Si 濃度。海洋ソルバーには影響しません。設定ファイルの simulation.rivers[].nitrate/silicate_mmol_m3 で変更できます。");
            ui.label(egui::RichText::new(format!(
                "河口 {:.4}°E {:.4}°N ・ 注入 {} 層",
                river.longitude, river.latitude, river.depth_layers
            )).small().monospace().color(DIM));
            if let Some(channel) = &river.channel {
                ui.label(egui::RichText::new(format!(
                    "実河道（OSM）: 本流 {:.1} km ・ 中心線 {} 本 / {} 点 ・ 幅 ~{:.0} m",
                    channel.length_km, channel.paths, channel.points, channel.width_m
                )).small().monospace().color(BLUE))
                    .on_hover_text("OpenStreetMap の河道中心線（蛇行・分流を含む実データ）。幅は表示用の近似で、上流へ細くなります。© OpenStreetMap contributors (ODbL)");
            } else {
                ui.label(egui::RichText::new("実河道データなし（get --river-channels で取得）").small().color(DIM));
            }
            ui.horizontal(|ui| {
                let focus = egui::Button::new("この河口を観察（ズーム＋塩分モード）");
                if ui.add_enabled(river.enabled, focus).on_hover_text(
                    "表示領域を河口周辺に切り出し、塩分モード・表層バンド・プルーム色範囲に設定します。",
                ).clicked() {
                    view.apply_river_preset(river.longitude, river.latitude);
                }
                let bloom = egui::Button::new("河口ブルーム（プランクトン）");
                if ui.add_enabled(river.enabled, bloom).on_hover_text(
                    "河口周辺に切り出してプランクトンモード・表層マップ・河川施肥を設定します。河口の施肥 → プルーム縁のブルーム（淡水コアは塩分耐性で抑制）を観察できます。",
                ).clicked() {
                    view.apply_estuary_bloom_preset(river.longitude, river.latitude);
                }
                if !river.enabled {
                    ui.label(egui::RichText::new("設定ファイルで enabled: true にすると流入します").small().color(DIM));
                }
            });
        });
}

fn upwelling_section(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats) {
    header(ui, "湧昇の強調・抽出（表示のみ）", |ui| {
        let preset = egui::Button::new(
            egui::RichText::new("▶ 湧昇観察を開始（ワンクリック設定）").strong().size(14.0).color(egui::Color32::WHITE),
        )
        .fill(ORANGE.gamma_multiply(0.30))
        .stroke(egui::Stroke::new(1.0, ORANGE));
        if ui.add(preset).on_hover_text(
            "湧昇モード・鉛直強調50×・データ依存の抽出しきい値・中心マーカー・最強中心への断面を一度に設定します。",
        ).clicked() {
            view.apply_upwelling_preset(stats.max_up_mm_s, stats.hotspots.first());
        }
        if ui.button("■ 湧昇を解除（通常表示へ戻す）").on_hover_text(
            "モード・鉛直強調・抽出・中心マーカー・断面を通常へ戻します（キー 0）。深度バンド・表示領域は保持します。",
        ).clicked() {
            view.release_upwelling();
        }
        ui.add(egui::Slider::new(&mut view.vertical_boost, 1.0..=200.0).logarithmic(true).text("鉛直移動の強調").suffix("×").max_decimals(0));
        ui.add(egui::Slider::new(&mut view.gate_mm_s, 0.0..=10.0).text("抽出しきい値 |w|").suffix(" mm/s").max_decimals(1));
        ui.checkbox(&mut view.upward_only, "上昇流のみ表示（しきい値適用時）");
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("上昇最大 +{:.2} mm/s", stats.max_up_mm_s)).small().monospace().color(ORANGE));
            ui.label(egui::RichText::new(format!("下降最大 {:.2} mm/s", stats.max_down_mm_s)).small().monospace().color(BLUE));
        });
        ui.separator();
        ui.checkbox(&mut view.show_hotspots, "湧昇中心マーカーを3D表示（深海から上がる矢印柱）");
        ui.add_enabled_ui(view.show_hotspots, |ui| {
            ui.add(egui::Slider::new(&mut view.hotspot_count, 1..=24).text("中心の数"));
        });
        if stats.hotspots.is_empty() {
            ui.label(egui::RichText::new("現在の深度バンドに上昇流の中心はありません。").small().color(DIM));
        } else {
            ui.label(egui::RichText::new("湧昇中心 TOP（強い順・現在の深度バンド内）").small().strong().color(TEXT));
            for (rank, hotspot) in stats.hotspots.iter().take(8).enumerate() {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("#{}", rank + 1)).monospace().color(ORANGE));
                    ui.label(egui::RichText::new(format!("{:.2}°E {:.2}°N", hotspot.longitude, hotspot.latitude)).small().monospace().color(TEXT));
                    ui.label(egui::RichText::new(format!("{:>4.0} m", hotspot.depth_m)).small().monospace().color(DIM));
                    ui.label(egui::RichText::new(format!("+{:.2} mm/s", hotspot.w_mps * 1000.0)).small().monospace().color(ORANGE));
                    if ui.small_button("断面").on_hover_text("この中心に断面を合わせます").clicked() {
                        view.focus_section_on(hotspot.longitude, hotspot.latitude);
                    }
                });
            }
        }
        ui.label(egui::RichText::new("w は入力快照の鉛直流速。強調・抽出・中心検出は表示のみで、計算とデータは変更しません。しきい値 0 で抽出オフ。").small().color(DIM));
    });
}

/// 表層プランクトン（衛星観測アンカー / NPZD+Si モデル・表示専用）。
///
/// データソースは「衛星観測（固定）」「観測初期化モデル」「純モデル」の3種。
/// 衛星クロロフィル a（MODIS-Aqua, NOAA CoastWatch ERDDAP）があれば
/// 表層初期場を実観測でアンカーする。時間発展は実水温・実塩分・
/// 太陽光（季節・昼夜）・河川栄養塩に駆動される NPZD+Si モデル。
/// アンカー後の時間発展はモデルであることを明記する。
fn plankton_section(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats, actions: &mut UiActions) {
    header(ui, "プランクトン（NPZD+Si ・ 3次元 ・ 衛星観測アンカー）", |ui| {
        let preset = egui::Button::new(
            egui::RichText::new("▶ プランクトン 3D 観察を開始（ワンクリック設定）").strong().size(14.0).color(egui::Color32::WHITE),
        )
        .fill(GREEN.gamma_multiply(0.30))
        .stroke(egui::Stroke::new(1.0, GREEN));
        if ui.add(preset).on_hover_text(
            "プランクトンモード・P ボリューム表示（全層カーテン）・鉛直断面（P 背景・w 矢印）・観測初期化 NPZD+Si・時間加速を一度に設定し、全層バンドへ切り替えます。表層だけでなく亜表層・中層のブルーム、砕屑物の沈降、深層栄養塩の蓄積を立体的に観察できます。",
        ).clicked() {
            view.apply_plankton_preset();
        }

        // データソース（観測固定 / 観測初期化 NPZ / 純 NPZ）。
        let has_obs = stats.chl.is_some();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("データソース").small().color(DIM));
            egui::ComboBox::from_id_salt("plankton_source")
                .selected_text(view.plankton_source.label())
                .show_ui(ui, |ui| {
                    ui.add_enabled_ui(has_obs, |ui| {
                        ui.selectable_value(&mut view.plankton_source, PlanktonSource::Observation, PlanktonSource::Observation.label())
                            .on_hover_text(PlanktonSource::Observation.description());
                        ui.selectable_value(&mut view.plankton_source, PlanktonSource::NpzAnchored, PlanktonSource::NpzAnchored.label())
                            .on_hover_text(PlanktonSource::NpzAnchored.description());
                    });
                    ui.selectable_value(&mut view.plankton_source, PlanktonSource::Npz, PlanktonSource::Npz.label())
                        .on_hover_text(PlanktonSource::Npz.description());
                });
            if view.plankton_source == PlanktonSource::Observation {
                ui.label(egui::RichText::new("スナップショット固定").small().strong().color(CYAN));
            }
        });
        ui.label(egui::RichText::new(view.plankton_source.description()).small().color(DIM));

        // 観測メタ情報（読み込めた場合）。時刻・期間・アンカー率を常時表示。
        if let Some(info) = &stats.chl {
            ui.label(egui::RichText::new(&info.source).small().color(TEXT)).on_hover_text(&info.file);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(format!("時刻 {}", info.time)).small().monospace().color(TEXT));
                ui.label(egui::RichText::new(format!("期間 {}", info.window)).small().monospace().color(CYAN));
                ui.label(egui::RichText::new(format!("アンカー {:.0}%", info.anchored_fraction * 100.0)).small().monospace().color(GREEN));
            });
            ui.label(egui::RichText::new(format!(
                "観測クロロフィル: 平均 {:.2} / 最大 {:.2} mg/m³（雲欠測は近傍で補完）",
                info.mean_chl_mg_m3, info.max_chl_mg_m3
            )).small().monospace().color(DIM));
        } else {
            ui.label(egui::RichText::new("観測ファイルなし（runs/<case>/observations/chl_*.csv）。純モデル値を表示します。").small().color(ORANGE));
        }
        ui.separator();

        // 生物時計と環境カップリング（実データ駆動の状態を一目で）。
        ui.label(egui::RichText::new("環境カップリング（実データがモデルを駆動）").small().strong().color(TEXT));
        let bio = &stats.bio;
        let bio_jst = date_string_from_epoch(bio.bio_epoch + 9.0 * 3600.0);
        let (day_label, day_color) = if bio.is_daytime { ("昼", ORANGE) } else { ("夜", BLUE) };
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(format!("生物日時 {} JST", bio_jst)).small().monospace().color(CYAN))
                .on_hover_text("HYCOM 快照の日付から季節・昼夜が進みます。生物時間は加速された別時計です（タイムラインの「データ構造と時計」を参照）。");
            ui.label(egui::RichText::new(day_label).small().strong().color(day_color));
            ui.label(egui::RichText::new(format!("海面 PAR ≈ {:.0} W/m²", bio.surface_par_w_m2)).small().monospace().color(DIM))
                .on_hover_text("太陽幾何（緯度・年積算日・地方時）×大気透過×雲量。夜は 0 で成長もゼロ。");
        });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut view.bio_salinity_stress, "塩分耐性")
                .on_hover_text("珪藻=海洋性（半値 14 PSU）/ 鞭毛藻=広塩性（半値 6 PSU）のロジスティック耐性。ソルバーの実塩分場を使い、プルームの淡水コアでは成長が抑制され、プルーム縁でブルームが立ちます。");
            ui.checkbox(&mut view.bio_plume_turbidity, "プルーム濁度")
                .on_hover_text("淡水率から河川懸濁土砂の代理として光を減衰させます。濁ったプルームコアは光制限になります。");
            ui.checkbox(&mut view.bio_river_nutrients, "河川栄養塩の施肥")
                .on_hover_text("河口セルの N・Si を河川濃度（平年値の仮定）へ海洋エンジンと同じ交換率で緩和します。河口の施肥 → プルーム縁のブルーム。");
        });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut view.bio_diurnal_light, "PAR 日周期")
                .on_hover_text("太陽幾何から瞬間 PAR を計算し、夜は成長ゼロ。オフなら日平均 PAR を使う。");
            ui.checkbox(&mut view.bio_photoacclimation, "光順応")
                .on_hover_text("経験光の指数移動平均（τ≈2日）に実効 I_opt が追従。弱光に順応した群が亜表層で有利になります。");
            ui.checkbox(&mut view.bio_benthic_return, "海底再鉱化")
                .on_hover_text("沈降で海底に届いた有機物・珪酸殻を堆積物フラッフ層にため、温度依存で底層の N・Si へ戻します。浅い湾でも「表層生産→沈降→海底再生→湧昇で再供給」の 3次元ループが閉じます。オフで従来どおり埋没は損失。");
        });
        ui.label(egui::RichText::new(
            "水温はソルバーの実場（Q10=2）。塩分は淡水プルームと連動: コアは耐性＋濁度で成長抑制、施肥されたプルーム縁でブルーム。河川タブの「河口ブルーム」ボタンで観察できます。",
        ).small().color(DIM));
        ui.separator();

        // NPZD+Si の時間発展（観測固定ソースでは無効）。
        let evolve = view.plankton_source != PlanktonSource::Observation;
        ui.add_enabled_ui(evolve, |ui| {
            ui.checkbox(&mut view.bio_enabled, "NPZD+Si モデルを動かす");
            ui.add_enabled_ui(view.bio_enabled, |ui| {
                ui.add(egui::Slider::new(&mut view.bio_time_scale, 0.0..=200_000.0).text("時間加速").suffix("×").max_decimals(0));
                ui.add(egui::Slider::new(&mut view.bio_growth_per_day, 0.2..=4.0).text("珪藻 Vmax").suffix(" /日").max_decimals(2))
                    .on_hover_text("珪藻の最大摂取率。微細鞭毛藻は自動で ×0.6 に追従し、「大型・速い成長 / 小型・低栄養塩に強い」の群特性を保ちます。");
                ui.add(egui::Slider::new(&mut view.bio_grazing_per_day, 0.0..=3.0).text("摂食 Gmax").suffix(" /日").max_decimals(2));
                ui.add(egui::Slider::new(&mut view.bio_sink_m_per_day, 0.0..=10.0).text("珪藻沈降").suffix(" m/日").max_decimals(1));
            });
        });
        ui.separator();
        ui.checkbox(&mut view.show_plankton_map, "P ヒートマップを 3D 表示");
        ui.add_enabled_ui(view.show_plankton_map, |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut view.plankton_map_volume, false, "単一層");
                ui.radio_value(&mut view.plankton_map_volume, true, "ボリューム（全層）");
            });
            if view.plankton_map_volume {
                ui.label(egui::RichText::new("深度バンド内の全層にカーテンを敷き、ブルームを実際の深さに描きます（低濃度の水は透明）。亜表層・中層の構造も立体で見えます。").small().color(DIM));
            } else {
                ui.add(egui::Slider::new(&mut view.plankton_map_depth_m, 0.0..=500.0).text("マップの深さ").suffix(" m").max_decimals(0));
            }
        });
        ui.add(egui::Slider::new(&mut view.plankton_reference_mmol, 0.2..=5.0).text("色スケール").suffix(" mmol/m³").max_decimals(1));
        ui.add(egui::Slider::new(&mut view.plankton_gate_mmol, 0.0..=3.0).text("ブルーム抽出しきい値").suffix(" mmol/m³").max_decimals(2));
        ui.separator();
        // 統計（クロロフィル換算も併記）。換算係数はアンカーに使った
        // 設定値（input.observations.chlorophyll.c_chl_g_g）を使う。
        let bio = &stats.bio;
        let conversion = stats.chl.as_ref()
            .map(|info| info.mg_to_mmol_n as f64)
            .filter(|value| *value > 0.0)
            .unwrap_or(CHL_MG_TO_MMOL_N);
        let c_chl_ratio = stats.chl.as_ref()
            .map(|info| info.c_chl_g_g)
            .filter(|value| *value > 0.0)
            .unwrap_or(50.0);
        let chl_mean = bio.surface_mean_p as f64 / conversion;
        let chl_max = bio.surface_max_p as f64 / conversion;
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(format!("表層平均 P {:.2}", bio.surface_mean_p)).small().monospace().color(GREEN));
            ui.label(egui::RichText::new(format!("最大 {:.2}", bio.surface_max_p)).small().monospace().color(TEXT));
            ui.label(egui::RichText::new(format!("ブルーム面積 {:.0}%", bio.bloom_fraction * 100.0)).small().monospace().color(GREEN));
            ui.label(egui::RichText::new(format!("生物時間 {:.2} 日", bio.bio_days)).small().monospace().color(CYAN));
        });
        // 群組成とケイ酸（珪藻の Si 制限が見える）。
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(format!("珪藻割合 {:.0}%", bio.surface_diatom_fraction * 100.0)).small().monospace().color(TEXT))
                .on_hover_text("表層 P に占める珪藻の割合。高栄養塩・強光では珪藻、貧栄養・弱光・低塩分では鞭毛藻が相対的に有利。");
            ui.label(egui::RichText::new(format!("表層 Si {:.1} mmol/m³", bio.surface_mean_si)).small().monospace().color(BLUE))
                .on_hover_text("溶存ケイ酸。珪藻の殻形成に必要（Si:N=1.5）。枯渇すると珪藻は止まり鞭毛藻が優占。");
            ui.label(egui::RichText::new(format!("在庫 N {:.0} / Si {:.0} kmol", bio.total_n, bio.total_si)).small().monospace().color(DIM))
                .on_hover_text("体積重み付き総在庫。反応項は N・Si とも厳密保存ですが、開境界・沈降埋没・河川施肥で増減します。");
        });
        // 3次元診断: 亜表層極大（DCM）・有光層深度・堆積物フラッフ層・恒久埋没。
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(format!("DCM {:.0} m", bio.dcm_depth_m)).small().monospace().color(GREEN))
                .on_hover_text("亜表層クロロフィル極大（層平均 P が最大の深さ）。0 = 表層が最大。光と栄養塩のトレードオフで決まる鉛直構造の指標。");
            ui.label(egui::RichText::new(format!("有光層 {:.0} m", bio.euphotic_depth_m)).small().monospace().color(CYAN))
                .on_hover_text("中央水柱で PAR が海面の 1% になる深さ。夜は 0。この深さ以深では成長できない。");
            ui.label(egui::RichText::new(format!("堆積物 N {:.1} kmol", bio.sediment_n_kmol)).small().monospace().color(ORANGE))
                .on_hover_text("海底フラッフ層にたまっている有機 N（再鉱化待ち）。沈降 → 海底再生のループの中間プール。");
            ui.label(egui::RichText::new(format!("恒久埋没 N {:.1}", bio.buried_n_kmol)).small().monospace().color(DIM))
                .on_hover_text("海底再鉱化で戻らず深部堆積物へ抜けた N の累計 [kmol]。これが系の正味の損失。");
        });
        ui.label(egui::RichText::new(format!(
            "クロロフィル換算: 平均 {:.2} / 最大 {:.2} mg/m³（C:Chl={:.0}・Redfield 比の仮定換算）",
            chl_mean, chl_max, c_chl_ratio
        )).small().monospace().color(DIM));
        // 表層平均 P のスパークライン。
        if stats.bio_history.len() >= 2 {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, egui::CornerRadius::same(4), TROUGH);
            let max = stats.bio_history.iter().copied().fold(0.1_f32, f32::max);
            let n = stats.bio_history.len();
            let points: Vec<egui::Pos2> = stats.bio_history.iter().enumerate().map(|(i, &value)| {
                let x = rect.left() + rect.width() * i as f32 / (n - 1) as f32;
                let y = rect.bottom() - (value / max).clamp(0.0, 1.0) * (rect.height() - 4.0) - 2.0;
                egui::pos2(x, y)
            }).collect();
            for pair in points.windows(2) {
                painter.line_segment([pair[0], pair[1]], egui::Stroke::new(1.5, GREEN));
            }
            painter.text(egui::pos2(rect.right() - 3.0, rect.top() + 2.0), egui::Align2::RIGHT_TOP, format!("max {:.2}", max), egui::FontId::monospace(9.0), DIM);
        }
        // 鉛直プロファイル（P/D/N）— 3次元構造のチャート。
        bio_profile_chart(ui, view, stats);
        let reset_label = match view.plankton_source {
            PlanktonSource::Npz => "生物をリセット（モデル初期値へ）",
            _ => "生物をリセット（観測アンカーへ）",
        };
        if ui.button(reset_label).on_hover_text("初期場へ戻し、現在の流場からブルームを育て直します。アンカー済みなら衛星観測の初期場へ戻ります。").clicked() {
            actions.bio_reset = true;
        }
        let note = match view.plankton_source {
            PlanktonSource::Observation => "衛星観測スナップショット（固定）。時間発展はありません。衛星は表層のみで、以深は仮定プロファイルです。ソルバー・海流データは変更しません。",
            PlanktonSource::NpzAnchored => "初期場は衛星観測アンカー。その後の時間発展は NPZD+Si モデル（観測ではない）。栄養塩 N・ケイ酸 Si・動物 Z・砕屑物 D はモデル値。過去表示中は生物場は凍結し、ライブ復帰で続きから再開します。",
            PlanktonSource::Npz => "プランクトンは海流・実水温・実塩分・太陽光・河川栄養塩に駆動されるモデル値で、観測ではありません。ソルバー・入力データは変更しません。",
        };
        ui.label(egui::RichText::new(note).small().color(DIM));
    });
}

/// 生物の鉛直プロファイルチャート（P/D/N の層別水平平均）。
///
/// 3次元の NPZD+Si 場を「どの深さに何がどれだけあるか」で見る。
/// 緑=P（植物）・橙=D（砕屑物）・青=N（栄養塩）。亜表層極大（DCM）と
/// 有光層深度をマーカーで重ね、深度バンドを青帯で示す。すべて表示専用。
fn bio_profile_chart(ui: &mut egui::Ui, view: &ViewState, stats: &PanelStats) {
    let profile = &stats.bio_profile;
    if profile.is_empty() {
        ui.label(egui::RichText::new("鉛直プロファイル是集計中です（約0.5秒ごとに更新）。").small().color(DIM));
        return;
    }
    let max_depth = profile.last().map(|l| l.depth_m).unwrap_or(view.max_depth_m).max(1.0);
    let max_p = profile.iter().map(|l| l.mean_p).fold(0.1_f32, f32::max);
    let max_d = profile.iter().map(|l| l.mean_d).fold(0.05_f32, f32::max);
    let max_n = profile.iter().map(|l| l.mean_n).fold(1.0_f32, f32::max);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 160.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::same(6), TROUGH);
    let left = rect.left() + 46.0;
    let right = rect.right() - 10.0;
    let width = (right - left).max(1.0);
    let y_of = |depth: f32| rect.top() + 8.0 + (depth / max_depth).clamp(0.0, 1.0) * (rect.height() - 16.0);
    // 深度バンドの青帯。
    let band = egui::Rect::from_min_max(
        egui::pos2(left, y_of(view.depth_band.0)),
        egui::pos2(right, y_of(view.depth_band.1)),
    );
    painter.rect_filled(band, egui::CornerRadius::ZERO, CYAN.gamma_multiply(0.08));
    // 層ごとの 3 本バー（P/D/N を少しずらして重ねる）。
    for layer in profile {
        if layer.water_cells == 0 {
            continue;
        }
        let y = y_of(layer.depth_m);
        let pw = width * (layer.mean_p / max_p).clamp(0.0, 1.0);
        painter.line_segment([egui::pos2(left, y - 2.5), egui::pos2(left + pw, y - 2.5)], egui::Stroke::new(2.0, GREEN));
        let dw = width * (layer.mean_d / max_d).clamp(0.0, 1.0);
        painter.line_segment([egui::pos2(left, y), egui::pos2(left + dw, y)], egui::Stroke::new(2.0, ORANGE));
        let nw = width * (layer.mean_n / max_n).clamp(0.0, 1.0);
        painter.line_segment([egui::pos2(left, y + 2.5), egui::pos2(left + nw, y + 2.5)], egui::Stroke::new(2.0, BLUE));
    }
    // DCM（緑破線）と有光層（シアン破線）のマーカー。
    let dcm_y = y_of(stats.bio.dcm_depth_m);
    for x in (left as i32..right as i32).step_by(8) {
        painter.line_segment([egui::pos2(x as f32, dcm_y), egui::pos2((x + 4) as f32, dcm_y)], egui::Stroke::new(1.0, GREEN.gamma_multiply(0.7)));
    }
    painter.text(egui::pos2(right, dcm_y - 2.0), egui::Align2::RIGHT_BOTTOM, format!("DCM {:.0}m", stats.bio.dcm_depth_m), egui::FontId::monospace(9.0), GREEN);
    if stats.bio.euphotic_depth_m > 0.0 {
        let ez_y = y_of(stats.bio.euphotic_depth_m);
        for x in (left as i32..right as i32).step_by(8) {
            painter.line_segment([egui::pos2(x as f32, ez_y), egui::pos2((x + 4) as f32, ez_y)], egui::Stroke::new(1.0, CYAN.gamma_multiply(0.7)));
        }
        painter.text(egui::pos2(left + 2.0, ez_y + 2.0), egui::Align2::LEFT_TOP, format!("有光層 {:.0}m", stats.bio.euphotic_depth_m), egui::FontId::monospace(9.0), CYAN);
    }
    painter.text(egui::pos2(rect.left() + 4.0, rect.top() + 8.0), egui::Align2::LEFT_CENTER, "0 m", egui::FontId::monospace(10.0), DIM);
    painter.text(egui::pos2(rect.left() + 4.0, rect.bottom() - 8.0), egui::Align2::LEFT_CENTER, format!("{:.0} m", max_depth), egui::FontId::monospace(10.0), DIM);
    // ホバー: 最近傍層の値。
    let hovered = response.hover_pos().and_then(|pointer| {
        let depth = ((pointer.y - rect.top() - 8.0) / (rect.height() - 16.0)).clamp(0.0, 1.0) * max_depth;
        profile.iter().filter(|l| l.water_cells > 0).min_by(|a, b| (a.depth_m - depth).abs().total_cmp(&(b.depth_m - depth).abs()))
    });
    if let Some(layer) = hovered {
        response.on_hover_text(format!(
            "{:.0} m: P {:.2}（珪藻 {:.2} / 鞭毛 {:.2}）・ D {:.2} ・ N {:.1} ・ Si {:.1} mmol/m³（海域 {} セル）",
            layer.depth_m, layer.mean_p, layer.mean_p1, layer.mean_p2, layer.mean_d, layer.mean_n, layer.mean_si, layer.water_cells
        ));
    }
    ui.horizontal_wrapped(|ui| {
        swatch(ui, GREEN);
        ui.label(egui::RichText::new(format!("P（max {:.1}）", max_p)).small().color(DIM));
        swatch(ui, ORANGE);
        ui.label(egui::RichText::new(format!("D（max {:.2}）", max_d)).small().color(DIM));
        swatch(ui, BLUE);
        ui.label(egui::RichText::new(format!("N（max {:.0}）", max_n)).small().color(DIM));
    });
    ui.label(egui::RichText::new("層別水平平均。表層の P ブルーム → 中層の D 沈降 → 深層の N 蓄積、という 3次元の物質循環の鉛直構造が見えます。緑破線=DCM・シアン破線=有光層・青帯=深度バンド。").small().color(DIM));
}

/// 鉛直プロファイル w(z) のチャート。各モデル層の水平平均（太線）と
/// 最大上昇/下降（細線）を描き、深度バンドを青帯で重ねる。
fn profile_section(ui: &mut egui::Ui, view: &mut ViewState, stats: &PanelStats) {
    header(ui, "鉛直プロファイル w(z)（どの深さで湧昇が卓越するか）", |ui| {
        if stats.w_profile.is_empty() {
            ui.label(egui::RichText::new("集計待ちです（約0.5秒ごとに更新）。").small().color(DIM));
            return;
        }
        let max_depth = stats.w_profile.last().map(|layer| layer.depth_m).unwrap_or(view.max_depth_m).max(1.0);
        let scale = stats.w_profile.iter().fold(0.1_f32, |acc, layer| {
            acc.max(layer.max_up_mm_s.abs()).max(layer.max_down_mm_s.abs()).max(layer.mean_mm_s.abs())
        });
        let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 150.0), egui::Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, egui::CornerRadius::same(6), TROUGH);
        let left = rect.left() + 46.0;
        let right = rect.right() - 10.0;
        let cx = (left + right) * 0.5;
        let half = ((right - left) * 0.5).max(1.0);
        let y_of = |depth: f32| {
            rect.top() + 8.0 + (depth / max_depth).clamp(0.0, 1.0) * (rect.height() - 16.0)
        };
        // 深度バンドの青帯。
        let band = egui::Rect::from_min_max(
            egui::pos2(left, y_of(view.depth_band.0)),
            egui::pos2(right, y_of(view.depth_band.1)),
        );
        painter.rect_filled(band, egui::CornerRadius::ZERO, CYAN.gamma_multiply(0.08));
        // ゼロ軸。
        painter.line_segment(
            [egui::pos2(cx, rect.top() + 6.0), egui::pos2(cx, rect.bottom() - 6.0)],
            egui::Stroke::new(1.0, LINE),
        );
        for layer in &stats.w_profile {
            let y = y_of(layer.depth_m);
            let up_x = cx + (layer.max_up_mm_s / scale).clamp(-1.0, 1.0) * half;
            painter.line_segment([egui::pos2(cx, y), egui::pos2(up_x, y)], egui::Stroke::new(1.0, ORANGE.gamma_multiply(0.45)));
            let down_x = cx + (layer.max_down_mm_s / scale).clamp(-1.0, 1.0) * half;
            painter.line_segment([egui::pos2(cx, y), egui::pos2(down_x, y)], egui::Stroke::new(1.0, BLUE.gamma_multiply(0.45)));
            let mean_x = cx + (layer.mean_mm_s / scale).clamp(-1.0, 1.0) * half;
            let mean_color = if layer.mean_mm_s >= 0.0 { ORANGE } else { BLUE };
            painter.line_segment([egui::pos2(cx, y), egui::pos2(mean_x, y)], egui::Stroke::new(3.0, mean_color));
        }
        painter.text(egui::pos2(rect.left() + 4.0, rect.top() + 8.0), egui::Align2::LEFT_CENTER, "0 m", egui::FontId::monospace(10.0), DIM);
        painter.text(egui::pos2(rect.left() + 4.0, rect.bottom() - 8.0), egui::Align2::LEFT_CENTER, format!("{:.0} m", max_depth), egui::FontId::monospace(10.0), DIM);
        painter.text(egui::pos2(right, rect.top() + 1.0), egui::Align2::RIGHT_TOP, format!("±{:.1} mm/s", scale), egui::FontId::monospace(10.0), DIM);
        let hovered = response.hover_pos().and_then(|pointer| {
            let depth = ((pointer.y - rect.top() - 8.0) / (rect.height() - 16.0)).clamp(0.0, 1.0) * max_depth;
            stats.w_profile.iter().min_by(|a, b| {
                (a.depth_m - depth).abs().total_cmp(&(b.depth_m - depth).abs())
            })
        });
        let hover_text = match hovered {
            Some(layer) => format!(
                "{:.0} m: 平均 {:+.2} ・ 上昇最大 +{:.2} ・ 下降最大 {:.2} mm/s（海域 {} セル）",
                layer.depth_m, layer.mean_mm_s, layer.max_up_mm_s, layer.max_down_mm_s, layer.water_cells
            ),
            None => "層にカーソルを合わせると値を表示します".to_owned(),
        };
        response.on_hover_text(hover_text);
        ui.label(egui::RichText::new("太線=水平平均 ・ 細線=各層の最大上昇/下降 ・ 青帯=深度バンド。ゼロより右が上昇（湧昇卓越）。").small().color(DIM));
    });
}

fn section_section(ui: &mut egui::Ui, view: &mut ViewState) {
    header(ui, "鉛直断面カーテン", |ui| {
        ui.checkbox(&mut view.section.enabled, "断面を表示");
        ui.add_enabled_ui(view.section.enabled, |ui| {
            ui.checkbox(&mut view.section.fill, "背景ヒートマップ（wなどの分布を半透明の面で表示）");
            let mut axis = view.section.axis;
            ui.horizontal(|ui| {
                ui.radio_value(&mut axis, SectionAxis::Longitude, "経度一定（南北）");
                ui.radio_value(&mut axis, SectionAxis::Latitude, "緯度一定（東西）");
            });
            // 軸が変わったら位置を表示領域の中央へ戻す（ViewState 側で処理）。
            view.set_section_axis(axis);
            let (range, suffix) = match view.section.axis {
                SectionAxis::Longitude => (view.display_lon, " °E"),
                SectionAxis::Latitude => (view.display_lat, " °N"),
            };
            ui.add(egui::Slider::new(&mut view.section.position_deg, range.0..=range.1).text("断面位置").suffix(suffix).max_decimals(2));
            view.clamp_section_position();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("色分け").small().color(DIM));
                egui::ComboBox::from_id_salt("section_color")
                    .selected_text(match view.section.color {
                        SectionColor::Vertical => "鉛直流 w",
                        SectionColor::Temperature => "水温",
                        SectionColor::Speed => "流速",
                        SectionColor::Plankton => "プランクトン P",
                        SectionColor::Detritus => "砕屑物 D",
                        SectionColor::Nutrient => "栄養塩 N",
                        SectionColor::Silicate => "ケイ酸 Si",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut view.section.color, SectionColor::Vertical, "鉛直流 w");
                        ui.selectable_value(&mut view.section.color, SectionColor::Temperature, "水温");
                        ui.selectable_value(&mut view.section.color, SectionColor::Speed, "流速");
                        ui.separator();
                        ui.label(egui::RichText::new("生物モデル（3次元・表示専用）").small().color(DIM));
                        ui.selectable_value(&mut view.section.color, SectionColor::Plankton, "プランクトン P")
                            .on_hover_text("植物プランクトン P の鉛直分布。亜表層極大（DCM）や表層ブルームの構造を見る。矢印は w（湧昇との対応）。");
                        ui.selectable_value(&mut view.section.color, SectionColor::Detritus, "砕屑物 D")
                            .on_hover_text("沈降する有機物 D の鉛直分布。表層生産 → 沈降 → 海底のループを見る。矢印は w。");
                        ui.selectable_value(&mut view.section.color, SectionColor::Nutrient, "栄養塩 N")
                            .on_hover_text("溶存栄養塩 N。深層蓄積と湧昇による表層への供給を見る。矢印は w。");
                        ui.selectable_value(&mut view.section.color, SectionColor::Silicate, "ケイ酸 Si")
                            .on_hover_text("溶存ケイ酸 Si。珪藻の殻形成・N より深い nutricline を見る。矢印は w。");
                    });
            });
            // 生物スカラー背景のときは色スケール（基準濃度）を明示する。
            match view.section.color {
                SectionColor::Plankton => {
                    let r = view.plankton_reference_mmol.max(0.01);
                    gradient_strip(ui, 12.0, |t| plankton_color(t * r, r));
                    ui.label(egui::RichText::new(format!("背景 P: 0–{:.1} mmol/m³ ・ 矢印は w（湧昇）", r)).small().color(DIM));
                }
                SectionColor::Detritus => {
                    gradient_strip(ui, 12.0, |t| detritus_color(t * SECTION_DETRITUS_REFERENCE_MMOL, SECTION_DETRITUS_REFERENCE_MMOL));
                    ui.label(egui::RichText::new(format!("背景 D: 0–{:.0} mmol/m³ ・ 矢印は w", SECTION_DETRITUS_REFERENCE_MMOL)).small().color(DIM));
                }
                SectionColor::Nutrient => {
                    gradient_strip(ui, 12.0, |t| nutrient_color(t * SECTION_NUTRIENT_REFERENCE_MMOL, SECTION_NUTRIENT_REFERENCE_MMOL));
                    ui.label(egui::RichText::new(format!("背景 N: 0–{:.0} mmol/m³ ・ 矢印は w", SECTION_NUTRIENT_REFERENCE_MMOL)).small().color(DIM));
                }
                SectionColor::Silicate => {
                    gradient_strip(ui, 12.0, |t| silicate_color(t * SECTION_SILICATE_REFERENCE_MMOL, SECTION_SILICATE_REFERENCE_MMOL));
                    ui.label(egui::RichText::new(format!("背景 Si: 0–{:.0} mmol/m³ ・ 矢印は w", SECTION_SILICATE_REFERENCE_MMOL)).small().color(DIM));
                }
                _ => {}
            }
            ui.add(egui::Slider::new(&mut view.section.horizontal_samples, 8..=48).text("矢印密度"));
        });
        ui.label(egui::RichText::new("断面内の流向ベクトルと背景ヒートマップを表示します。上向き矢印＝湧昇。枠の目盛りは 500 m 間隔。表示領域で切り出されます。生物背景（P/D/N/Si）は 3次元モデルの鉛直構造をそのまま映します。").small().color(DIM));
    });
}

fn streamline_section(ui: &mut egui::Ui, view: &mut ViewState) {
    header(ui, "流線の見た目（本数・軌跡長）", |ui| {
        let mut percent = view.flow_fraction * 100.0;
        ui.add(egui::Slider::new(&mut percent, 5.0..=100.0).text("流線本数").suffix(" %").max_decimals(0));
        view.set_fraction(percent / 100.0);
        ui.add(egui::Slider::new(&mut view.trail_points, 8..=96).text("軌跡の長さ").suffix(" 点"));
        ui.checkbox(&mut view.show_ocean_surface, "海面を表示");
        ui.checkbox(&mut view.show_contours, "等深線を表示");
        ui.checkbox(&mut view.tracer_freeze, "流線を凍結（PNG撮影用）")
            .on_hover_text("流線（トレーサー）の動きだけを完全に止めます。既定はオフで、時刻を停止しても流線はその時刻の流場で流れ続けます。静止画を撮るときだけオンにしてください。");
    });
}

/// 全範囲タイムライン（右端 = 計算する時間全体）。
///
/// スライダーは常にシミュレーション全体 [0, max_time] を表す。橙の線が
/// 「計算前線」。履歴は全期間保持なので、計算済み範囲（0 → 計算前線）は
/// まるごと再生可能（明るいシアン帯）。
/// 未計算（暗）へドラッグしても、離した時点で計算前線にクランプする。
/// シークは表示だけの巻き戻しで、計算と履歴の記録は裏で続く。
fn timeline_widget(ui: &mut egui::Ui, timeline: &TimelineInfo, playback: Playback, actions: &mut UiActions) {
    let track_height = 34.0;
    let label_height = 16.0;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), track_height + label_height),
        egui::Sense::click_and_drag(),
    );
    let track = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), track_height));
    let painter = ui.painter();
    let x_of = |t: f64| track.left() + track.width() * timeline.total_fraction(t);

    // 下地 = 未計算の未来（暗）。計算前線までは薄い橙を敷く。
    painter.rect_filled(track, egui::CornerRadius::same(6), TROUGH);
    let computed_x = x_of(timeline.computed_time);
    if computed_x > track.left() + 0.5 {
        let computed = egui::Rect::from_min_max(track.min, egui::pos2(computed_x, track.bottom()));
        painter.rect_filled(computed, egui::CornerRadius::same(6), ORANGE.gamma_multiply(0.07));
    }

    // 再生可能範囲（表示前線以下・過去 = 保存データ）= 明るいシアン帯。
    // 計算開始から表示前線（計算の約3秒前）までを覆い、計算が進むと右へ伸びる。
    let win_l = x_of(timeline.start_time);
    let win_r = x_of(timeline.end_time).max(win_l + 2.0);
    let window = egui::Rect::from_min_max(
        egui::pos2(win_l, track.top() + 2.0),
        egui::pos2(win_r, track.bottom() - 2.0),
    );
    painter.rect_filled(window, egui::CornerRadius::same(4), CYAN.gamma_multiply(0.14));
    let disp_x = x_of(timeline.displayed_time).clamp(win_l, win_r);
    if disp_x > win_l + 0.5 {
        let progress = egui::Rect::from_min_max(window.min, egui::pos2(disp_x, window.bottom()));
        painter.rect_filled(progress, egui::CornerRadius::same(4), CYAN.gamma_multiply(0.20));
    }
    painter.rect_stroke(window, egui::CornerRadius::same(4), egui::Stroke::new(1.0, CYAN.gamma_multiply(0.55)), egui::StrokeKind::Inside);

    // 直近 RAM の細バッファ窓（シアン帯の右端の明るい部分）。
    // これより左の過去はディスクの保存データから読み込む。
    if let Some(ram_start) = timeline.ram_start_time {
        let ram_l = x_of(ram_start).clamp(win_l, win_r);
        if win_r > ram_l + 0.5 {
            let ram_band = egui::Rect::from_min_max(
                egui::pos2(ram_l, window.top()),
                egui::pos2(win_r, window.bottom()),
            );
            painter.rect_filled(ram_band, egui::CornerRadius::same(4), CYAN.gamma_multiply(0.10));
        }
    }
    // 保存点（チェックポイント）の緑ティック。過去はここから読み込む。
    for &t in &timeline.checkpoint_times {
        let x = x_of(t);
        if x < win_l - 0.5 || x > win_r + 0.5 {
            continue;
        }
        painter.line_segment(
            [egui::pos2(x, track.top() + 3.0), egui::pos2(x, track.top() + 9.0)],
            egui::Stroke::new(1.5, GREEN.gamma_multiply(0.85)),
        );
    }

    // 目盛り（10% ごと）と時刻ラベル（0 / 25 / 50 / 75 / 100%）。
    for i in 0..=10 {
        let x = track.left() + track.width() * i as f32 / 10.0;
        let major = i % 5 == 0;
        painter.line_segment(
            [egui::pos2(x, track.bottom() - if major { 10.0 } else { 7.0 }), egui::pos2(x, track.bottom() - 2.0)],
            egui::Stroke::new(1.0, if major { DIM } else { LINE }),
        );
    }
    for (frac, align) in [
        (0.0_f32, egui::Align2::LEFT_TOP),
        (0.25, egui::Align2::CENTER_TOP),
        (0.5, egui::Align2::CENTER_TOP),
        (0.75, egui::Align2::CENTER_TOP),
        (1.0, egui::Align2::RIGHT_TOP),
    ] {
        painter.text(
            egui::pos2(track.left() + track.width() * frac, track.bottom() + 2.0),
            align,
            format!("{:.0} s", timeline.max_time * frac as f64),
            egui::FontId::monospace(10.0),
            DIM,
        );
    }

    // 計算前線（橙の線 + 旗）。この先は未計算。
    painter.line_segment(
        [egui::pos2(computed_x, track.top() + 2.0), egui::pos2(computed_x, track.bottom() - 2.0)],
        egui::Stroke::new(2.0, ORANGE),
    );
    let flag_dir = if computed_x > track.right() - 9.0 { -1.0 } else { 1.0 };
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(computed_x, track.top() + 2.0),
            egui::pos2(computed_x + 7.0 * flag_dir, track.top() + 5.0),
            egui::pos2(computed_x, track.top() + 8.0),
        ],
        ORANGE,
        egui::Stroke::NONE,
    ));

    // 表示位置（線 + ノブ）。ライブ=シアン / 停止=橙 / 再生=青 で区別する。
    // 橙の計算前線は停止・再生中も進み続ける（計算は止まらない）。
    let knob_color = match playback {
        Playback::Live => CYAN,
        Playback::Paused => ORANGE,
        Playback::Replaying => BLUE,
    };
    painter.line_segment(
        [egui::pos2(disp_x, track.top() + 3.0), egui::pos2(disp_x, track.bottom() - 3.0)],
        egui::Stroke::new(2.0, knob_color),
    );
    painter.circle_filled(egui::pos2(disp_x, track.center().y), 5.0, knob_color);
    let knob_tag = match playback {
        Playback::Paused => Some("停止"),
        Playback::Replaying => Some("再生"),
        Playback::Live => None,
    };
    if let Some(tag) = knob_tag {
        if disp_x > track.left() + 30.0 {
            painter.text(
                egui::pos2(disp_x - 7.0, track.top() + 2.0),
                egui::Align2::RIGHT_TOP,
                tag,
                egui::FontId::proportional(9.0),
                knob_color,
            );
        }
    }

    // ホバー / ドラッグ。ドラッグ中のノブはシーク可能範囲だけに追従し、
    // 範囲外のポインタ位置は細線で示す（クランプ先がわかる）。
    let mut hover: Option<(f64, TimelineZone)> = None;
    if response.dragged() || response.hovered() {
        if let Some(p) = response.interact_pointer_pos() {
            let px = p.x.clamp(track.left(), track.right());
            let frac = ((px - track.left()) / track.width()).clamp(0.0, 1.0);
            let t = timeline.time_at_total_fraction(frac);
            let zone = timeline.zone_at(t);
            hover = Some((t, zone));
            if response.dragged() {
                let gx = x_of(timeline.clamp_to_seekable(t));
                let knob = if zone == TimelineZone::Seekable { CYAN } else { ORANGE };
                painter.line_segment([egui::pos2(gx, track.top() + 3.0), egui::pos2(gx, track.bottom() - 3.0)], egui::Stroke::new(2.0, knob));
                painter.circle_stroke(egui::pos2(gx, track.center().y), 7.0, egui::Stroke::new(2.0, knob));
                if zone != TimelineZone::Seekable {
                    painter.line_segment([egui::pos2(px, track.top() + 3.0), egui::pos2(px, track.bottom() - 3.0)], egui::Stroke::new(1.0, DIM));
                }
            } else {
                painter.line_segment([egui::pos2(px, track.top() + 3.0), egui::pos2(px, track.bottom() - 3.0)], egui::Stroke::new(1.0, CYAN.gamma_multiply(0.5)));
            }
        }
    }
    if response.hovered() {
        painter.rect_stroke(track, egui::CornerRadius::same(6), egui::Stroke::new(1.0, CYAN.gamma_multiply(0.5)), egui::StrokeKind::Inside);
    }

    // シークはクリック / ドラッグ解放で確定。目標時刻はシーク可能窓にクランプ。
    if response.clicked() || response.drag_stopped() {
        if let Some(p) = response.interact_pointer_pos() {
            let frac = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
            let t = timeline.time_at_total_fraction(frac);
            actions.seek_fraction = Some(timeline.seek_fraction_for_time(t));
        }
    }

    // ホバーのツールチップ: 時刻・step 概算・ゾーンの説明（なぜクランプされるか）。
    if let Some((t, zone)) = hover {
        let note = if t < timeline.start_time {
            format!(
                "この run の開始（{:.1} s）より前です（チェックポイント再開）。離すと最古の快照へシークします。",
                timeline.start_time
            )
        } else {
            match zone {
                TimelineZone::Seekable => {
                    let in_ram = timeline.ram_start_time.map(|s| t >= s).unwrap_or(true);
                    if timeline.checkpoint_dir.is_some() && !in_ram {
                        format!(
                            "過去は保存データから読み込みます（チェックポイント ≈ {:.1} s ごと・緑ティック）。クリック / ドラッグで最近傍の保存点へシーク。シークした瞬間からその時刻の流線が見えます（時刻が止まっていても流線は流れます）。▶ 再生で保存点の間を時間補間してなめらかに再生。巻き戻しても計算は裏で続きます。",
                            timeline.checkpoint_interval_steps as f64 * timeline.dt_seconds as f64
                        )
                    } else {
                        format!(
                            "クリック / ドラッグで最近傍のスナップショットへシーク（直近 RAM ≈ {:.2} s ごと）。離した時点で確定。シークした瞬間からその時刻の流線が見えます（時刻が止まっていても流線は流れます）。▶ 再生でその地点からなめらかに再生。巻き戻しても計算は裏で続きます。",
                            timeline.snapshot_interval_steps as f64 * timeline.dt_seconds as f64
                        )
                    }
                }
                TimelineZone::ComputedPending => format!(
                    "3秒遅延バッファ内（計算済み・表示待ち）。離すと表示前線（{:.1} s）へシークします。",
                    timeline.end_time
                ),
                TimelineZone::Uncomputed => format!(
                    "未計算です（計算は {:.1} / {:.0} s まで）。離すと表示前線（{:.1} s）へシークします。",
                    timeline.computed_time, timeline.max_time, timeline.end_time
                ),
            }
        };
        response.on_hover_text(format!("t ≈ {:.2} s ・ step ≈ {}\n{}", t, timeline.estimate_step(t), note));
    }
}

/// データ構造と3つの時計の説明（ライブ値付き）。
///
/// HYCOM 快照 → ソルバー → 保存データ（チェックポイント）+ 直近 RAM →
/// 遅延キュー → 表示、そして別時計の生物時間、というデータの流れを番号付きで示す。
fn data_structure_section(
    ui: &mut egui::Ui,
    view: &ViewState,
    stats: &PanelStats,
    timeline: &TimelineInfo,
) {
    let epoch_text = match timeline.start_epoch {
        Some(epoch) => format!("{} UTC", date_string_from_epoch(epoch)),
        None => "日付情報なし（生物時計は既定の夏の正午から）".to_owned(),
    };
    let bio_jst = date_string_from_epoch(stats.bio.bio_epoch + 9.0 * 3600.0);
    // ③ 履歴: 保存が有効なら「過去 = 保存データから読み込む」構造を見せる。
    let (history_name, history_value, history_note): (&str, String, String) = match &timeline.checkpoint_dir {
        Some(dir) => (
            "履歴 = 保存データ",
            format!(
                "{} step ごと（≈{:.1} s）に保存 ・ {} 点 ・ 約 {:.0} MB（ディスク） / 直近 RAM {} 点 ・ 約 {:.0} MB",
                timeline.checkpoint_interval_steps,
                timeline.checkpoint_interval_steps as f64 * timeline.dt_seconds as f64,
                timeline.checkpoint_count,
                timeline.checkpoint_bytes as f64 / (1024.0 * 1024.0),
                timeline.ram_len,
                timeline.history_bytes as f64 / (1024.0 * 1024.0),
            ),
            format!(
                "過去へのシークは保存データ（{dir}）から読み込む。RAM は直近の細バッファだけ。シーク可能 {} 点（保存 + RAM + t=0 アンカー）。",
                timeline.history_len
            ),
        ),
        None => (
            "全履歴 RAM（保存オフ）",
            format!(
                "{} step ごと（≈{:.2} s）に快照 ・ {} 点 ・ {:.1}–{:.1} s を全保持 ・ 約 {:.0} MB",
                timeline.snapshot_interval_steps,
                timeline.snapshot_interval_steps as f64 * timeline.dt_seconds as f64,
                timeline.history_len,
                timeline.start_time,
                timeline.end_time,
                timeline.history_bytes as f64 / (1024.0 * 1024.0),
            ),
            "チェックポイント保存が無効のため全期間 RAM 保持。間隔はメモリ予算に収まるよう自動調整。output.save_checkpoints=true で過去をディスク保存に切り替えられます。".to_owned(),
        ),
    };
    let rows: [(&str, egui::Color32, &str, String, &str); 5] = [
        (
            "①", CYAN, "入力 HYCOM 快照", epoch_text,
            "海洋場の t=0。生物時計（季節・昼夜）の日付基準もこれ。",
        ),
        (
            "②", ORANGE, "ソルバー", 
            format!("dt {:.3} s × {} step → 計算済み t {:.2} / {:.0} s", timeline.dt_seconds, stats.computed_step, timeline.computed_time, timeline.max_time),
            "裏のスレッドが表示より先行して計算する。タイムファインダーを巻き戻しても止まらず・戻らない。橙線が計算前線。",
        ),
        (
            "③", GREEN, history_name, history_value, &history_note,
        ),
        (
            "④", CYAN, "遅延キュー → 表示前線",
            format!("{:.0} s 遅延 ・ 前線 t {:.2} s ・ {} → 表示 t {:.2} s（step {}）", timeline.delay_seconds, timeline.end_time, view.playback.label(), timeline.displayed_time, timeline.displayed_step),
            "計算の約3秒前が表示可能な最新（前線）。ライブはこれに追従。過去を指すと時刻停止（流線はその時刻の場で流れる）、▶再生で時刻を前へ進め前線に追いつくとライブへ。キューは常に裏で流れる。",
        ),
        (
            "⑤", GREEN, "生物時計",
            format!("×{:.0} 加速 ・ {:.2} 日経過 → {} JST", view.bio_time_scale, stats.bio.bio_days, bio_jst),
            "海洋とは別の加速時計。巻き戻さない（停止・再生中は凍結・ライブ復帰で続きから再開）。",
        ),
    ];
    for (num, color, name, value, note) in rows {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(num).color(color).strong());
            ui.label(egui::RichText::new(name).small().strong().color(TEXT));
            ui.label(egui::RichText::new(value).small().monospace().color(color));
        });
        ui.label(egui::RichText::new(format!("    {note}")).small().color(DIM));
    }
    ui.label(egui::RichText::new(
        "タイムファインダーはビデオプレイヤー型です。計算は常に進み、表示できるのは3秒遅延前線まで。過去を指すと時刻が停止（Paused）しますが、流線はその時刻の流場で流れ続けるので、シークした瞬間からその時の海流が見えます。▶再生で時刻を前へ進め（隣接快照を時間補間）、前線に追いつくと自動でライブへ。⏭ライブ（End）でいつでも最新へ。過去フレームは保存データから読み込みます（💾 保存読込）。流線を完全に止めたいときは「流線を凍結（PNG撮影用）」をオンにしてください。生物場は快照に含まれないため停止・再生中は凍結され、ライブ復帰で続きから再開します。",
    ).small().color(DIM));
}
