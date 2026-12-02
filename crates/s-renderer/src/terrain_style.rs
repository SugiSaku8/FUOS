//! 海底地形の表示スタイル（深度別カラー・陰影起伏・等深線バンド）。
//!
//! スライド作成用の「地形のみ」ビューで使う。すべて表示専用で、
//! 地形データ（GEBCO 標高）そのものは変更しない。`TerrainStyle` は
//! `terrain.wgsl` の `@group(1) @binding(0)` ユニフォームと 1:1 対応する
//! 48 バイトの Pod 構造体（std140: すべて 4 バイトスカラー）。
//!
//! パレットの_stop_は sRGB（0..1）で定義する。シェーダーは sRGB→linear
//! に変換してから sRGB フレームバッファへ出力するため、最終画像の色は
//! ここの stop と一致する。パネルの凡例も同じ stop をそのまま使う。

use wgpu::util::DeviceExt;

/// 海底の深度カラーパレット。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BathymetryPalette {
    /// 浅い=淡い水色 → 深い=濃紺（標準的な海洋水深図）。
    DeepBlue,
    /// 浅い=淡い砂緑 → 深い=深青緑（ターコイズ）。
    Turquoise,
    /// 浅い=黄 → 深い=紫（知覚均等・サーマル）。
    Thermal,
    /// 浅い=明灰 → 深い=暗灰（モノクロ・印刷向き）。
    Grayscale,
}

impl BathymetryPalette {
    pub const ALL: [BathymetryPalette; 4] = [
        Self::DeepBlue,
        Self::Turquoise,
        Self::Thermal,
        Self::Grayscale,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::DeepBlue => "深海ブルー",
            Self::Turquoise => "ターコイズ",
            Self::Thermal => "サーマル",
            Self::Grayscale => "グレースケール",
        }
    }

    /// シェーダーの `style.palette` に対応するインデックス。
    pub fn index(self) -> u32 {
        match self {
            Self::DeepBlue => 0,
            Self::Turquoise => 1,
            Self::Thermal => 2,
            Self::Grayscale => 3,
        }
    }

    /// 正規化深度 t (0=浅い, 1=深い) の色（sRGB 0..1）。凡例・テスト用。
    pub fn color(self, t: f32) -> [f32; 3] {
        ramp5(t, stops(self))
    }
}

/// 陸地（標高 ≧ 0）の描画方法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LandStyle {
    /// ニュートラルな灰褐色（海岸線が見える・スライド向き）。
    Neutral,
    /// 陸地を描かない（海底だけを見せる）。
    Hide,
    /// 従来の緑。
    Green,
}

impl LandStyle {
    pub const ALL: [LandStyle; 3] = [Self::Neutral, Self::Hide, Self::Green];

    pub fn label(self) -> &'static str {
        match self {
            Self::Neutral => "ニュートラル",
            Self::Hide => "非表示",
            Self::Green => "緑（従来）",
        }
    }

    pub fn index(self) -> u32 {
        match self {
            Self::Neutral => 0,
            Self::Hide => 1,
            Self::Green => 2,
        }
    }
}

/// `terrain.wgsl` の TerrainStyle ユニフォームと一致する Pod（48 バイト）。
///
/// フィールド順・型は WGSL 側と厳密に一致させること（std140）。
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TerrainStyle {
    /// 0 = 従来のフラット配色, 1 = 深度別カラー。
    pub mode: u32,
    /// `BathymetryPalette::index()`。
    pub palette: u32,
    /// `LandStyle::index()`。
    pub land: u32,
    /// bit0 = 等深線バンド（深度ごとの subtle な暗線）。
    pub flags: u32,
    /// カラーランプの浅い端 [m]（正・下向き）。
    pub depth_min: f32,
    /// カラーランプの深い端 [m]（正・下向き）。
    pub depth_max: f32,
    /// 陰影起伏の強さ 0..1。
    pub hillshade: f32,
    /// 等深線バンドの間隔 [m]。0 以下で無効。
    pub contour_interval: f32,
    /// 環境光 0..1（陰影の暗部の下限）。
    pub ambient: f32,
    /// 光源方位 [rad]（+x=東, +z=南 平面内の角度）。
    pub light_azimuth: f32,
    /// 光源仰角 [rad]。
    pub light_elevation: f32,
    pub _pad: f32,
}

impl TerrainStyle {
    /// 従来のフラット配色（後方互換）。地形のみモード無効時に使う。
    pub fn legacy() -> Self {
        Self {
            mode: 0,
            palette: 0,
            land: 2,
            flags: 0,
            depth_min: 0.0,
            depth_max: 4000.0,
            hillshade: 0.0,
            contour_interval: 0.0,
            ambient: 0.35,
            light_azimuth: 225.0_f32.to_radians(),
            light_elevation: 45.0_f32.to_radians(),
            _pad: 0.0,
        }
    }

    /// 深度別カラーのスタイルを作る（角度はラジアン）。
    #[allow(clippy::too_many_arguments)]
    pub fn bathymetric(
        palette: BathymetryPalette,
        land: LandStyle,
        depth_min: f32,
        depth_max: f32,
        hillshade: f32,
        contour_bands: bool,
        contour_interval: f32,
        ambient: f32,
        light_azimuth_rad: f32,
        light_elevation_rad: f32,
    ) -> Self {
        let depth_max = depth_max.max(depth_min + 1.0);
        Self {
            mode: 1,
            palette: palette.index(),
            land: land.index(),
            flags: if contour_bands { 1 } else { 0 },
            depth_min: depth_min.max(0.0),
            depth_max,
            hillshade: hillshade.clamp(0.0, 1.0),
            contour_interval: contour_interval.max(0.0),
            ambient: ambient.clamp(0.0, 1.0),
            light_azimuth: light_azimuth_rad,
            light_elevation: light_elevation_rad,
            _pad: 0.0,
        }
    }
}

impl Default for TerrainStyle {
    fn default() -> Self {
        Self::legacy()
    }
}

/// 地形スタイルのユニフォームバッファとバインドグループ（group 1）。
pub struct TerrainStyleBuffer {
    pub buffer: wgpu::Buffer,
    pub bind_group: wgpu::BindGroup,
    pub layout: wgpu::BindGroupLayout,
    style: TerrainStyle,
}

impl TerrainStyleBuffer {
    pub fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("terrain_style_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<TerrainStyle>() as u64),
                },
                count: None,
            }],
        });

        let style = TerrainStyle::legacy();
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("terrain_style_uniform"),
            contents: bytemuck::bytes_of(&style),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terrain_style_bg"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });

        Self { buffer, bind_group, layout, style }
    }

    /// スタイルを更新する（変更時のみ GPU へ書き込む）。
    pub fn set(&mut self, queue: &wgpu::Queue, style: TerrainStyle) {
        if bytemuck::bytes_of(&self.style) == bytemuck::bytes_of(&style) {
            return;
        }
        self.style = style;
        queue.write_buffer(&self.buffer, 0, bytemuck::bytes_of(&style));
    }
}

// ---------------------------------------------------------------------------
// パレットの stop（sRGB 0..1）。terrain.wgsl の bathy_srgb と一致させる。
// ---------------------------------------------------------------------------

fn stops(palette: BathymetryPalette) -> [[f32; 3]; 5] {
    match palette {
        BathymetryPalette::DeepBlue => [
            [0.80, 0.94, 0.97],
            [0.46, 0.79, 0.89],
            [0.17, 0.53, 0.75],
            [0.07, 0.29, 0.56],
            [0.02, 0.10, 0.30],
        ],
        BathymetryPalette::Turquoise => [
            [0.91, 0.97, 0.87],
            [0.56, 0.88, 0.75],
            [0.21, 0.69, 0.67],
            [0.09, 0.43, 0.53],
            [0.03, 0.19, 0.31],
        ],
        BathymetryPalette::Thermal => [
            [0.99, 0.91, 0.15],
            [0.43, 0.79, 0.37],
            [0.13, 0.58, 0.56],
            [0.21, 0.31, 0.56],
            [0.27, 0.01, 0.33],
        ],
        BathymetryPalette::Grayscale => [
            [0.93, 0.95, 0.97],
            [0.72, 0.75, 0.79],
            [0.50, 0.53, 0.58],
            [0.29, 0.32, 0.37],
            [0.10, 0.12, 0.16],
        ],
    }
}

/// 5 stop の区分線形ランプ。
fn ramp5(t: f32, stops: [[f32; 3]; 5]) -> [f32; 3] {
    let x = t.clamp(0.0, 1.0) * 4.0;
    let i = (x.floor() as usize).min(3);
    let f = x - i as f32;
    let a = stops[i];
    let b = stops[i + 1];
    [
        a[0] + (b[0] - a[0]) * f,
        a[1] + (b[1] - a[1]) * f,
        a[2] + (b[2] - a[2]) * f,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_is_48_bytes_and_pod() {
        assert_eq!(std::mem::size_of::<TerrainStyle>(), 48);
        // bytemuck::Pod が成立していることは derive で保証される。
        let legacy = TerrainStyle::legacy();
        let bytes = bytemuck::bytes_of(&legacy);
        assert_eq!(bytes.len(), 48);
    }

    #[test]
    fn palette_endpoints_match_stops() {
        for palette in BathymetryPalette::ALL {
            let shallow = palette.color(0.0);
            let deep = palette.color(1.0);
            let s = stops(palette);
            for k in 0..3 {
                assert!((shallow[k] - s[0][k]).abs() < 1.0e-6);
                // t=1 は mix(...,1.0) の f32 丸めを含むため許容誤差で比較。
                assert!((deep[k] - s[4][k]).abs() < 1.0e-6);
            }
        }
    }

    #[test]
    fn deep_blue_gets_darker_with_depth() {
        // 深いほど輝度が下がる（単調減少）。
        let lum = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let mut prev = f32::INFINITY;
        for i in 0..=10 {
            let t = i as f32 / 10.0;
            let l = lum(BathymetryPalette::DeepBlue.color(t));
            assert!(l <= prev + 1.0e-6, "t={t} l={l} prev={prev}");
            prev = l;
        }
    }

    #[test]
    fn bathymetric_clamps_and_orders_depth() {
        let style = TerrainStyle::bathymetric(
            BathymetryPalette::DeepBlue,
            LandStyle::Neutral,
            -10.0,
            5.0, // depth_max < depth_min+1 → 拡張される
            2.0, // hillshade > 1 → clamp
            true,
            250.0,
            0.35,
            0.0,
            0.0,
        );
        assert_eq!(style.mode, 1);
        assert_eq!(style.depth_min, 0.0);
        assert!(style.depth_max >= style.depth_min + 1.0);
        assert_eq!(style.hillshade, 1.0);
        assert_eq!(style.flags, 1);
    }

    #[test]
    fn legacy_mode_is_zero() {
        assert_eq!(TerrainStyle::legacy().mode, 0);
        assert_eq!(TerrainStyle::default().mode, 0);
    }

    #[test]
    fn terrain_wgsl_parses_and_validates() {
        // 実行時に wgpu がシェーダーをコンパイルできることを事前に保証する。
        let src = include_str!("terrain.wgsl");
        let module = naga::front::wgsl::parse_str(src).expect("terrain.wgsl の解析に失敗");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        );
        validator.validate(&module).expect("terrain.wgsl の検証に失敗");
    }
}
