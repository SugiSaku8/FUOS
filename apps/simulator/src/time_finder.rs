//! SOS コントロールパネルの窓（旧・時間ファインダー）。
//!
//! 独立したトップレベル窓に egui パネルを描く。wgpu のサーフェス管理だけを
//! ここで行い、UI と入力は `control_panel::ControlPanel` に委譲する。
//! タイムラインシーク・観測モード・深度バンド・湧昇抽出・鉛直断面などを
//! この窓からライブ操作できる。

use anyhow::{Context, Result};
use std::sync::Arc;
use winit::{dpi::PhysicalSize, event::WindowEvent, window::Window};

use crate::control_panel::ControlPanel;
use crate::view_state::{PanelStats, TimelineInfo, UiActions, ViewState};

pub struct TimeFinder {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    panel: ControlPanel,
}

impl TimeFinder {
    pub async fn new(window: Arc<Window>) -> Result<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL | wgpu::Backends::VULKAN,
            ..Default::default()
        });
        let surface = instance
            .create_surface(window.clone())
            .context("コントロールパネルの描画面を作成できません")?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .context("コントロールパネル用GPUを取得できません")?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("SOS Control Panel"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults(),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
            })
            .await?;
        let caps = surface.get_capabilities(&adapter);
        // egui の色はガンマ空間の premultiplied alpha。非sRGBフォーマットを
        // 優先すると、そのままガンマ空間で合成できて文字が鮮明になる。
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|format| !format.is_srgb())
            .unwrap_or(caps.formats[0]);
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: caps.present_modes.first().copied().unwrap_or(wgpu::PresentMode::Fifo),
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes.first().copied().unwrap_or(wgpu::CompositeAlphaMode::Auto),
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        let pixels_per_point = window.scale_factor() as f32;
        let panel = ControlPanel::new(&device, format, pixels_per_point)
            .context("コントロールパネルを初期化できません")?;

        window.set_title("SOS コントロールパネル — 時間ファインダー");

        Ok(Self { window, surface, device, queue, config, panel })
    }

    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width > 0 && size.height > 0 {
            self.config.width = size.width;
            self.config.height = size.height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    /// winit イベントをパネルへ渡す。パネルが消費したら true。
    pub fn handle_event(&mut self, event: &WindowEvent) -> bool {
        self.panel.handle_event(&self.window, event)
    }

    /// パネルを1フレーム描画し、シークなどのアクションを返す。
    pub fn draw(
        &mut self,
        view: &mut ViewState,
        stats: &PanelStats,
        timeline: &TimelineInfo,
    ) -> UiActions {
        let size = PhysicalSize::new(self.config.width, self.config.height);
        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(_) => {
                self.surface.configure(&self.device, &self.config);
                return UiActions::default();
            }
        };
        let texture_view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("sos_panel_encoder") });
        let actions = self.panel.draw(
            &self.device,
            &self.queue,
            &mut encoder,
            &texture_view,
            size,
            view,
            stats,
            timeline,
        );
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        actions
    }
}
