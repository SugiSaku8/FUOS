//! 鉛直断面カーテン（断面内の流向ベクトル）。
//!
//! 経度一定（南北断面）または緯度一定（東西断面）の鉛直面で、
//! 面内流速ベクトルを矢印として描く。深海から表層へ上がる湧昇の
//! 循環を観察するための表示専用オーバーレイ。
//!
//! 既存の流線 LineList パイプラインでそのまま描ける `FlowVertex` を返す。
//! ソルバー・入力データには一切影響しない。

use crate::{
    coordinate::GeoConverter,
    flow::FlowVertex,
    flow_display::{speed_color, thermal_color, vertical_color, GeoRegion},
    flow_generator::{nearest_axis_index, Seafloor},
};

use s_field::VelocityField;

/// 断面の向き。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionAxis {
    /// 経度一定: 南北（緯度×深度）断面。面内成分は v と w。
    Longitude,
    /// 緯度一定: 東西（経度×深度）断面。面内成分は u と w。
    Latitude,
}

/// 断面矢印の色分け。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionColor {
    /// 鉛直流 w（上昇=暖色 / 下降=寒色）。
    Vertical,
    /// 絶対水温（0–30°C のサーマルランプ）。
    Temperature,
    /// 水平流速の大きさ。
    Speed,
    /// 植物プランクトン P（NPZD+Si モデル・表示専用）。
    /// 背景カーテンは `build_section_scalar_fill_vertices` で描き、
    /// 矢印は鉛直流 w（湧昇との対応を見る）。
    Plankton,
    /// 砕屑物 D（沈降する有機物・モデル値）。
    Detritus,
    /// 溶存栄養塩 N（深層蓄積と湧昇供給・モデル値）。
    Nutrient,
    /// 溶存ケイ酸 Si（珪藻の殻形成・モデル値）。
    Silicate,
}

impl SectionColor {
    /// 生物モデルのスカラー背景か（P/D/N/Si）。
    /// true のとき背景は `build_section_scalar_fill_vertices` で描く。
    pub fn is_bio_scalar(self) -> bool {
        matches!(self, Self::Plankton | Self::Detritus | Self::Nutrient | Self::Silicate)
    }
}

/// 断面表示の設定。すべて表示専用。
#[derive(Clone, Copy, Debug)]
pub struct SectionOptions {
    pub axis: SectionAxis,
    /// 断面位置（経度一定なら経度 [°E]、緯度一定なら緯度 [°N]）。
    pub position_deg: f64,
    pub color: SectionColor,
    /// 水平方向の矢印サンプル数。
    pub horizontal_samples: usize,
    /// 鉛直移動の表示強調倍率（流線の強調と共通）。
    pub vertical_boost: f32,
    /// 鉛直流カラーの基準値 [m/s]。
    pub vertical_reference_mps: f32,
    /// 流速カラー・矢印長の基準値 [m/s]。
    pub speed_reference_mps: f32,
    /// 描画する深度帯 [m]。
    pub depth_band: (f32, f32),
    /// 表示領域（経度帯・緯度帯）。断面はこの範囲に切り出される。
    pub region: GeoRegion,
}

impl Default for SectionOptions {
    fn default() -> Self {
        Self {
            axis: SectionAxis::Longitude,
            position_deg: 138.5,
            color: SectionColor::Vertical,
            horizontal_samples: 24,
            vertical_boost: 1.0,
            vertical_reference_mps: 0.002,
            speed_reference_mps: 1.0,
            depth_band: (0.0, f32::MAX),
            region: GeoRegion::full(),
        }
    }
}

const FRAME_COLOR: [f32; 3] = [0.40, 0.50, 0.60];
/// 断面の水温カラー範囲（°C）。表示用の固定スケール。
const TEMP_MIN_C: f32 = 0.0;
const TEMP_MAX_C: f32 = 30.0;

/// 断面の共通ジオメトリ（水平範囲・固定軸位置・深度サンプル）。
struct SectionFrame {
    h_min: f64,
    h_max: f64,
    fixed: f64,
    levels: Vec<f32>,
}

/// 断面の水平軸範囲と深度サンプルを決める。矢印と背景ヒートマップで共有する。
fn section_frame(
    coordinates: &s_field::Coordinates,
    options: &SectionOptions,
    max_levels: usize,
) -> Option<SectionFrame> {
    let horizontal_axis: &[f64] = match options.axis {
        SectionAxis::Longitude => coordinates.latitude(),
        SectionAxis::Latitude => coordinates.longitude(),
    };
    if horizontal_axis.len() < 2 {
        return None;
    }
    // 表示領域で水平範囲・固定軸位置を切り出す。
    let (h_band, fixed_band) = match options.axis {
        SectionAxis::Longitude => (options.region.lat, options.region.lon),
        SectionAxis::Latitude => (options.region.lon, options.region.lat),
    };
    let h_min = horizontal_axis
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min)
        .max(h_band.0 as f64);
    let h_max = horizontal_axis
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max)
        .min(h_band.1 as f64);
    if h_min >= h_max {
        return None;
    }
    let fixed_axis: &[f64] = match options.axis {
        SectionAxis::Longitude => coordinates.longitude(),
        SectionAxis::Latitude => coordinates.latitude(),
    };
    let fixed_min = fixed_axis
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min)
        .max(fixed_band.0 as f64);
    let fixed_max = fixed_axis
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max)
        .min(fixed_band.1 as f64);
    if fixed_min > fixed_max {
        return None;
    }
    let fixed = options.position_deg.clamp(fixed_min, fixed_max);
    let mut levels: Vec<f32> = coordinates
        .depth()
        .iter()
        .copied()
        .filter(|d| *d >= options.depth_band.0 && *d <= options.depth_band.1)
        .collect();
    if levels.is_empty() {
        return None;
    }
    if max_levels >= 2 && levels.len() > max_levels {
        let n = levels.len();
        levels = (0..max_levels).map(|i| levels[i * (n - 1) / (max_levels - 1)]).collect();
    }
    Some(SectionFrame { h_min, h_max, fixed, levels })
}

/// 断面カーテンの描画頂点（枠・深度目盛り・矢印）を生成する。
///
/// 返り値は LineList 用の頂点列。先頭に枠と目盛り、続いて矢印。
/// 水柱（描画地形の海域）の中のサンプルだけ矢印を描く。
pub fn build_section_vertices(
    velocity: &VelocityField,
    temperature: &[f32],
    converter: &GeoConverter,
    seafloor: Option<&Seafloor>,
    vertical_scale: f32,
    time: f64,
    options: &SectionOptions,
) -> Vec<FlowVertex> {
    let mut vertices = Vec::new();

    let Some(coordinates) = velocity.coordinates() else {
        return vertices;
    };

    // 水平範囲・固定軸位置・深度サンプル（矢印は最大24層）。
    let Some(SectionFrame { h_min, h_max, fixed, levels }) = section_frame(coordinates, options, 24) else {
        return vertices;
    };
    let max_depth = levels.iter().copied().fold(0.0_f32, f32::max);
    let depth_step = if levels.len() >= 2 {
        (levels[1] - levels[0]).abs().max(1.0)
    } else {
        max_depth.max(1.0)
    };

    let n_h = options.horizontal_samples.clamp(4, 64);
    let vscale = if vertical_scale.is_finite() && vertical_scale > 0.0 {
        vertical_scale
    } else {
        5.0
    };
    let boost = options.vertical_boost.max(0.0);

    // --------------------------------------------------
    // 枠（断面の位置を示す矩形）と 500 m 間隔の深度目盛り
    // --------------------------------------------------
    let (world_a, world_b) = match options.axis {
        SectionAxis::Longitude => {
            let mut a = converter.geo_to_world(fixed, h_min);
            let mut b = converter.geo_to_world(fixed, h_max);
            a[1] = 0.0;
            b[1] = 0.0;
            (a, b)
        }
        SectionAxis::Latitude => {
            let mut a = converter.geo_to_world(h_min, fixed);
            let mut b = converter.geo_to_world(h_max, fixed);
            a[1] = 0.0;
            b[1] = 0.0;
            (a, b)
        }
    };
    let bottom_y = -max_depth * vscale;
    let frame = [
        ([world_a[0], 0.0, world_a[2]], [world_b[0], 0.0, world_b[2]]),
        ([world_a[0], bottom_y, world_a[2]], [world_b[0], bottom_y, world_b[2]]),
        ([world_a[0], 0.0, world_a[2]], [world_a[0], bottom_y, world_a[2]]),
        ([world_b[0], 0.0, world_b[2]], [world_b[0], bottom_y, world_b[2]]),
    ];
    for (p, q) in frame {
        vertices.push(FlowVertex { position: p, color: FRAME_COLOR });
        vertices.push(FlowVertex { position: q, color: FRAME_COLOR });
    }
    // 深度目盛り（500 m 間隔、左端から断面幅の 1.5%）。
    let tick_dx = (world_b[0] - world_a[0]) * 0.015;
    let tick_dz = (world_b[2] - world_a[2]) * 0.015;
    let mut tick_depth = 0.0_f32;
    while tick_depth <= max_depth + 0.5 {
        let y = -tick_depth * vscale;
        vertices.push(FlowVertex { position: [world_a[0], y, world_a[2]], color: FRAME_COLOR });
        vertices.push(FlowVertex {
            position: [world_a[0] + tick_dx, y, world_a[2] + tick_dz],
            color: FRAME_COLOR,
        });
        tick_depth += 500.0;
    }

    // --------------------------------------------------
    // 面内流向ベクトル（矢印）
    // --------------------------------------------------
    // 矢印の基準長は「実際に描かれるカーテン幅」に比例させる
    // （表示領域で切り出された場合も矢印が過大にならない）。
    let frame_width = (world_b[0] - world_a[0]).hypot(world_b[2] - world_a[2]);
    let horizontal_cell_world = frame_width / (n_h - 1) as f32;
    let vertical_cell_world = depth_step * vscale;
    let base_len = 0.85 * horizontal_cell_world.min(vertical_cell_world);
    let speed_ref = options.speed_reference_mps.max(1.0e-6);

    let nx = coordinates.width();
    let ny = coordinates.height();

    for i in 0..n_h {
        let h = h_min + (h_max - h_min) * i as f64 / (n_h - 1) as f64;
        let (lon, lat) = match options.axis {
            SectionAxis::Longitude => (fixed, h),
            SectionAxis::Latitude => (h, fixed),
        };

        for &depth in &levels {
            if let Some(seafloor) = seafloor {
                if !seafloor.is_water(lon, lat, depth) {
                    continue;
                }
            }
            let Some(vel) = velocity.sample_interpolated(lon, lat, depth, time) else {
                continue;
            };
            let [u, v, w] = [vel[0] as f64, vel[1] as f64, vel[2] as f64];
            if !u.is_finite() || !v.is_finite() || !w.is_finite() {
                continue;
            }

            // 面内成分とワールド方向（y は上向き、z は南向き）。
            let (in_plane_h, dir) = match options.axis {
                SectionAxis::Longitude => (v, [0.0_f64, w * boost as f64 * vscale as f64, -v]),
                SectionAxis::Latitude => (u, [u, w * boost as f64 * vscale as f64, 0.0]),
            };
            let norm = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
            if norm < 1.0e-12 {
                continue;
            }
            let dir = [dir[0] / norm, dir[1] / norm, dir[2] / norm];

            // 矢印の長さは面内流速の大小を表す（基準値でクランプ）。
            let in_plane_speed = in_plane_h.hypot(w * boost as f64);
            let len = base_len * (in_plane_speed / speed_ref as f64).clamp(0.06, 1.0) as f32;

            let mut start = converter.ocean_to_world(lon, lat, depth);
            start[1] = -depth * vscale;
            let end = [
                start[0] + dir[0] as f32 * len,
                start[1] + dir[1] as f32 * len,
                start[2] + dir[2] as f32 * len,
            ];

            let color = match options.color {
                SectionColor::Vertical => vertical_color(w as f32, options.vertical_reference_mps),
                SectionColor::Temperature => {
                    let t = sample_temperature(temperature, coordinates, lon, lat, depth, nx, ny);
                    thermal_color((t - TEMP_MIN_C) / (TEMP_MAX_C - TEMP_MIN_C))
                }
                SectionColor::Speed => speed_color(u.hypot(v) as f32, options.speed_reference_mps),
                // 生物スカラー背景（P/D/N/Si）のとき矢印は鉛直流 w で色分けし、
                // 湧昇/下降と生物量の鉛直構造の対応を見る。背景カーテンは
                // build_section_scalar_fill_vertices 側で描く。
                SectionColor::Plankton | SectionColor::Detritus
                | SectionColor::Nutrient | SectionColor::Silicate => {
                    vertical_color(w as f32, options.vertical_reference_mps)
                }
            };

            // 軸。
            vertices.push(FlowVertex { position: start, color });
            vertices.push(FlowVertex { position: end, color });

            // 矢じり（面内の垂直方向に ±）。
            let perp = match options.axis {
                SectionAxis::Longitude => [0.0, -dir[2], dir[1]],
                SectionAxis::Latitude => [-dir[1], dir[0], 0.0],
            };
            let head = len * 0.3;
            for sign in [1.0_f32, -1.0] {
                let tip = [
                    end[0] - dir[0] as f32 * head + perp[0] as f32 * head * 0.5 * sign,
                    end[1] - dir[1] as f32 * head + perp[1] as f32 * head * 0.5 * sign,
                    end[2] - dir[2] as f32 * head + perp[2] as f32 * head * 0.5 * sign,
                ];
                vertices.push(FlowVertex { position: end, color });
                vertices.push(FlowVertex { position: tip, color });
            }
        }
    }

    vertices
}

/// 断面の背景ヒートマップ（TriangleList 頂点）を生成する。
///
/// w / 水温 / 流速の面内分布を半透明の「カーテン」として描く。
/// 矢印だけでは拾いきれない湧昇・下降の空間構造を一目で把握できる。
/// 四隅すべてが描画地形の水柱の中にあるセルだけを描く。
pub fn build_section_fill_vertices(
    velocity: &VelocityField,
    temperature: &[f32],
    converter: &GeoConverter,
    seafloor: Option<&Seafloor>,
    vertical_scale: f32,
    time: f64,
    options: &SectionOptions,
) -> Vec<FlowVertex> {
    let mut vertices = Vec::new();
    let Some(coordinates) = velocity.coordinates() else {
        return vertices;
    };
    let Some(frame) = section_frame(coordinates, options, 32) else {
        return vertices;
    };
    if frame.levels.len() < 2 {
        return vertices;
    }
    let n_h = (options.horizontal_samples * 2).clamp(8, 96);
    let vscale = if vertical_scale.is_finite() && vertical_scale > 0.0 {
        vertical_scale
    } else {
        5.0
    };
    let nx = coordinates.width();
    let ny = coordinates.height();
    let level_count = frame.levels.len();

    // 格子節点ごとの位置・色・水域判定を先に計算する。
    let mut nodes: Vec<Option<([f32; 3], [f32; 3])>> = vec![None; n_h * level_count];
    for i in 0..n_h {
        let h = frame.h_min + (frame.h_max - frame.h_min) * i as f64 / (n_h - 1) as f64;
        let (lon, lat) = match options.axis {
            SectionAxis::Longitude => (frame.fixed, h),
            SectionAxis::Latitude => (h, frame.fixed),
        };
        for (k, &depth) in frame.levels.iter().enumerate() {
            if let Some(seafloor) = seafloor {
                if !seafloor.is_water(lon, lat, depth) {
                    continue;
                }
            }
            let Some(vel) = velocity.sample_interpolated(lon, lat, depth, time) else {
                continue;
            };
            let [u, v, w] = [vel[0] as f64, vel[1] as f64, vel[2] as f64];
            if !u.is_finite() || !v.is_finite() || !w.is_finite() {
                continue;
            }
            let mut world = converter.ocean_to_world(lon, lat, depth);
            world[1] = -depth * vscale;
            let color = match options.color {
                SectionColor::Vertical => vertical_color(w as f32, options.vertical_reference_mps),
                SectionColor::Temperature => {
                    let t = sample_temperature(temperature, coordinates, lon, lat, depth, nx, ny);
                    thermal_color((t - TEMP_MIN_C) / (TEMP_MAX_C - TEMP_MIN_C))
                }
                SectionColor::Speed => speed_color(u.hypot(v) as f32, options.speed_reference_mps),
                // 生物スカラー背景のとき、この流速ベースの塗りは使わず
                // build_section_scalar_fill_vertices を使う（render 側で分岐）。
                // ここでは安全側で w カラーにフォールバックする。
                SectionColor::Plankton | SectionColor::Detritus
                | SectionColor::Nutrient | SectionColor::Silicate => {
                    vertical_color(w as f32, options.vertical_reference_mps)
                }
            };
            nodes[i * level_count + k] = Some((world, color));
        }
    }

    // 隣接節点で四辺形セルを作り、三角形2枚（6頂点）で描く。
    for i in 0..n_h - 1 {
        for k in 0..level_count - 1 {
            let (Some(a), Some(b), Some(c), Some(d)) = (
                nodes[i * level_count + k],
                nodes[(i + 1) * level_count + k],
                nodes[i * level_count + k + 1],
                nodes[(i + 1) * level_count + k + 1],
            ) else {
                continue;
            };
            for (position, color) in [a, b, c, b, d, c] {
                vertices.push(FlowVertex { position, color });
            }
        }
    }

    vertices
}

/// 生物モデルなどのスカラー場 [z][y][x] を断面背景カーテンとして描く。
///
/// 流速ではなくスカラー（プランクトン P・砕屑物 D・栄養塩 N・ケイ酸 Si）
/// の面内分布を半透明の面で表示する。3次元の生物場の鉛直構造
/// （亜表層極大・沈降・深層蓄積）を一目で把握するための表示専用オーバーレイ。
/// `color_of` でスカラー値を色へ変換する（ランプと基準値は呼び出し側）。
/// 四隅すべてが描画地形の水柱の中にあるセルだけを描く。
pub fn build_section_scalar_fill_vertices(
    scalar: &[f32],
    coordinates: &s_field::Coordinates,
    converter: &GeoConverter,
    seafloor: Option<&Seafloor>,
    vertical_scale: f32,
    options: &SectionOptions,
    color_of: impl Fn(f32) -> [f32; 3],
) -> Vec<FlowVertex> {
    let mut vertices = Vec::new();
    let Some(frame) = section_frame(coordinates, options, 32) else {
        return vertices;
    };
    if frame.levels.len() < 2 || scalar.is_empty() {
        return vertices;
    }
    let n_h = (options.horizontal_samples * 2).clamp(8, 96);
    let vscale = if vertical_scale.is_finite() && vertical_scale > 0.0 {
        vertical_scale
    } else {
        5.0
    };
    let nx = coordinates.width();
    let ny = coordinates.height();
    let level_count = frame.levels.len();

    let mut nodes: Vec<Option<([f32; 3], [f32; 3])>> = vec![None; n_h * level_count];
    for i in 0..n_h {
        let h = frame.h_min + (frame.h_max - frame.h_min) * i as f64 / (n_h - 1) as f64;
        let (lon, lat) = match options.axis {
            SectionAxis::Longitude => (frame.fixed, h),
            SectionAxis::Latitude => (h, frame.fixed),
        };
        for (k, &depth) in frame.levels.iter().enumerate() {
            if let Some(seafloor) = seafloor {
                if !seafloor.is_water(lon, lat, depth) {
                    continue;
                }
            }
            let Some(value) = sample_scalar(scalar, coordinates, lon, lat, depth, nx, ny) else {
                continue;
            };
            let mut world = converter.ocean_to_world(lon, lat, depth);
            world[1] = -depth * vscale;
            nodes[i * level_count + k] = Some((world, color_of(value)));
        }
    }

    for i in 0..n_h - 1 {
        for k in 0..level_count - 1 {
            let (Some(a), Some(b), Some(c), Some(d)) = (
                nodes[i * level_count + k],
                nodes[(i + 1) * level_count + k],
                nodes[i * level_count + k + 1],
                nodes[(i + 1) * level_count + k + 1],
            ) else {
                continue;
            };
            for (position, color) in [a, b, c, b, d, c] {
                vertices.push(FlowVertex { position, color });
            }
        }
    }

    vertices
}

/// 最近傍セルのスカラー値。場が不正・範囲外なら None。
fn sample_scalar(
    scalar: &[f32],
    coordinates: &s_field::Coordinates,
    lon: f64,
    lat: f64,
    depth: f32,
    nx: usize,
    ny: usize,
) -> Option<f32> {
    let ix = nearest_axis_index(coordinates.longitude(), lon);
    let iy = nearest_axis_index(coordinates.latitude(), lat);
    let iz = coordinates
        .depth()
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (**a - depth).abs().total_cmp(&(**b - depth).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0);
    let idx = iz.saturating_mul(nx * ny).saturating_add(iy.saturating_mul(nx)).saturating_add(ix);
    scalar.get(idx).copied().filter(|value| value.is_finite())
}

/// 最近傍セルの水温（°C）。スライスが無い/不正なら 10°C を返す。
fn sample_temperature(
    temperature: &[f32],
    coordinates: &s_field::Coordinates,
    lon: f64,
    lat: f64,
    depth: f32,
    nx: usize,
    ny: usize,
) -> f32 {
    if temperature.is_empty() {
        return 10.0;
    }
    let ix = nearest_axis_index(coordinates.longitude(), lon);
    let iy = nearest_axis_index(coordinates.latitude(), lat);
    let iz = coordinates
        .depth()
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (**a - depth).abs().total_cmp(&(**b - depth).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0);
    let idx = iz.saturating_mul(nx * ny).saturating_add(iy.saturating_mul(nx)).saturating_add(ix);
    temperature
        .get(idx)
        .copied()
        .filter(|value| value.is_finite())
        .unwrap_or(10.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinate::GeoBounds;
    use s_field::{Coordinates, Grid4D};

    /// u=0.3, v=0.2, w=+0.001（上昇）の一様場。lon 138–139, lat 34–35, depth 0–1000。
    fn rising_field() -> VelocityField {
        let grid = Grid4D::new([1, 2, 2, 3], [1.0, 1000.0, 1.0, 1.0]);
        let coordinates = Coordinates::new(
            grid.clone(),
            vec![34.0, 35.0],
            vec![138.0, 138.5, 139.0],
            vec![0.0, 1000.0],
            vec![0.0],
        );
        let mut velocity = VelocityField::with_coordinates(grid, coordinates);
        velocity.u_mut().fill(0.3);
        velocity.v_mut().fill(0.2);
        velocity.w_mut().fill(0.001);
        velocity
    }

    fn converter() -> GeoConverter {
        GeoConverter::new(GeoBounds::new(138.0, 139.0, 34.0, 35.0), 100_000.0)
    }

    fn deep_seafloor() -> Seafloor {
        Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 35.0], &[-2000.0; 6]).unwrap()
    }

    fn land_seafloor() -> Seafloor {
        Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 35.0], &[50.0; 6]).unwrap()
    }

    /// 枠8頂点 + 目盛り（0,500,1000 m の3本×2）。
    const FRAME_VERTICES: usize = 8 + 6;

    #[test]
    fn latitude_section_arrows_point_up_for_upwelling() {
        let velocity = rising_field();
        let options = SectionOptions {
            axis: SectionAxis::Latitude,
            position_deg: 34.5,
            horizontal_samples: 8,
            ..Default::default()
        };
        let vertices = build_section_vertices(
            &velocity, &[], &converter(), Some(&deep_seafloor()), 5.0, 0.0, &options,
        );
        assert!(vertices.len() > FRAME_VERTICES, "arrows must be generated");
        // 枠・目盛り以降は 6 頂点で1矢印（軸2 +矢じり4）。軸の两端が先頭2頂点。
        let arrows = &vertices[FRAME_VERTICES..];
        assert_eq!(arrows.len() % 6, 0);
        for arrow in arrows.chunks_exact(6) {
            let start = arrow[0].position;
            let end = arrow[1].position;
            assert!(end[1] > start[1], "upwelling arrow must point up");
            assert!(end[0] > start[0], "eastward u must point +x");
            // 緯度一定断面なので z は一定。
            assert!((start[2] - end[2]).abs() < 1.0e-3);
        }
    }

    #[test]
    fn longitude_section_is_constant_x_and_points_north() {
        let velocity = rising_field();
        let options = SectionOptions {
            axis: SectionAxis::Longitude,
            position_deg: 138.5,
            horizontal_samples: 8,
            ..Default::default()
        };
        let vertices = build_section_vertices(
            &velocity, &[], &converter(), Some(&deep_seafloor()), 5.0, 0.0, &options,
        );
        let arrows = &vertices[FRAME_VERTICES..];
        assert!(!arrows.is_empty());
        for arrow in arrows.chunks_exact(6) {
            let start = arrow[0].position;
            let end = arrow[1].position;
            assert!((start[0] - end[0]).abs() < 1.0e-3, "constant longitude");
            assert!(end[1] > start[1], "upwelling points up");
            assert!(end[2] < start[2], "northward v points -z");
        }
    }

    #[test]
    fn land_columns_produce_no_arrows() {
        let velocity = rising_field();
        let options = SectionOptions { horizontal_samples: 8, ..Default::default() };
        let vertices = build_section_vertices(
            &velocity, &[], &converter(), Some(&land_seafloor()), 5.0, 0.0, &options,
        );
        assert_eq!(vertices.len(), FRAME_VERTICES, "only frame and ticks over land");
    }

    #[test]
    fn depth_band_limits_section_samples() {
        let velocity = rising_field();
        let options = SectionOptions {
            axis: SectionAxis::Latitude,
            position_deg: 34.5,
            horizontal_samples: 8,
            depth_band: (0.0, 500.0),
            ..Default::default()
        };
        let vertices = build_section_vertices(
            &velocity, &[], &converter(), Some(&deep_seafloor()), 5.0, 0.0, &options,
        );
        // バンド内のモデル層は 0 m のみ。枠8頂点 + 目盛り1本×2 = 10。
        let frame_vertices = 8 + 2;
        let arrows = &vertices[frame_vertices..];
        assert!(!arrows.is_empty());
        for arrow in arrows.chunks_exact(6) {
            assert!(arrow[0].position[1] >= -500.0 * 5.0 - 1.0e-3);
        }
    }

    #[test]
    fn fill_curtain_covers_water_cells_only() {
        let velocity = rising_field();
        let options = SectionOptions {
            axis: SectionAxis::Latitude,
            position_deg: 34.5,
            horizontal_samples: 8,
            ..Default::default()
        };
        let vertices = build_section_fill_vertices(
            &velocity, &[], &converter(), Some(&deep_seafloor()), 5.0, 0.0, &options,
        );
        // n_h = 8×2 = 16、深度2層 → 15セル × 6頂点 = 90。
        assert_eq!(vertices.len(), 90);
        assert_eq!(vertices.len() % 6, 0);
        for vertex in &vertices {
            assert!(vertex.color[0] > vertex.color[2], "upward w must be warm");
            assert!(vertex.position[1] <= 1.0e-3);
            assert!(vertex.position[1] >= -5000.0 - 1.0e-3);
        }
        let land = build_section_fill_vertices(
            &velocity, &[], &converter(), Some(&land_seafloor()), 5.0, 0.0, &options,
        );
        assert!(land.is_empty(), "no curtain over land");
    }

    #[test]
    fn fill_requires_two_levels_in_band() {
        let velocity = rising_field();
        let options = SectionOptions {
            axis: SectionAxis::Latitude,
            position_deg: 34.5,
            depth_band: (0.0, 500.0),
            ..Default::default()
        };
        let vertices = build_section_fill_vertices(
            &velocity, &[], &converter(), Some(&deep_seafloor()), 5.0, 0.0, &options,
        );
        assert!(vertices.is_empty(), "single level cannot form a cell");
    }

    #[test]
    fn scalar_fill_colors_by_bio_field_and_masks_land() {
        let velocity = rising_field();
        let coordinates = velocity.coordinates().unwrap().clone();
        // nz=2, ny=2, nx=3 → 12 セル。表層を高濃度、深層を低に。
        let plane = 6;
        let mut scalar = vec![0.1_f32; 12];
        for i in 0..plane {
            scalar[i] = 0.9;
        }
        let options = SectionOptions {
            axis: SectionAxis::Latitude,
            position_deg: 34.5,
            horizontal_samples: 8,
            ..Default::default()
        };
        let ramp = |v: f32| crate::flow_display::plankton_color(v, 1.0);
        let fill = build_section_scalar_fill_vertices(
            &scalar, &coordinates, &converter(), Some(&deep_seafloor()), 5.0, &options, ramp,
        );
        // n_h=16 × 2層 → 15セル × 6頂点 = 90。
        assert_eq!(fill.len(), 90);
        // 表層節点は明るい緑、深層節点は暗い青緑（ランプの差）。
        let surface_color = ramp(0.9);
        let deep_color = ramp(0.1);
        assert!(surface_color[1] > deep_color[1]);
        let mut saw_surface = false;
        let mut saw_deep = false;
        for v in &fill {
            if (v.position[1] - 0.0).abs() < 1.0e-3 {
                assert_eq!(v.color, surface_color);
                saw_surface = true;
            }
            if (v.position[1] - (-1000.0 * 5.0)).abs() < 1.0e-3 {
                assert_eq!(v.color, deep_color);
                saw_deep = true;
            }
        }
        assert!(saw_surface && saw_deep, "curtain must span surface and deep");
        // 陸ではカーテンなし。
        let land = build_section_scalar_fill_vertices(
            &scalar, &coordinates, &converter(), Some(&land_seafloor()), 5.0, &options, ramp,
        );
        assert!(land.is_empty());
        // 空場はなし。
        let empty = build_section_scalar_fill_vertices(
            &[], &coordinates, &converter(), Some(&deep_seafloor()), 5.0, &options, ramp,
        );
        assert!(empty.is_empty());
    }

    #[test]
    fn region_crops_the_curtain_and_clamps_position() {
        let velocity = rising_field();
        let converter = converter();
        let options = SectionOptions {
            axis: SectionAxis::Latitude,
            position_deg: 34.5,
            horizontal_samples: 8,
            region: GeoRegion { lon: (138.25, 138.75), lat: (34.0, 35.0) },
            ..Default::default()
        };
        // 枠の上辺は領域の西端→東端に切り出される。
        let vertices = build_section_vertices(
            &velocity, &[], &converter, Some(&deep_seafloor()), 5.0, 0.0, &options,
        );
        let x_west = converter.geo_to_world(138.25, 34.5)[0];
        let x_east = converter.geo_to_world(138.75, 34.5)[0];
        assert!((vertices[0].position[0] - x_west).abs() < 1.0e-3);
        assert!((vertices[1].position[0] - x_east).abs() < 1.0e-3);
        // 背景カーテンの節点はすべて領域内。
        let fill = build_section_fill_vertices(
            &velocity, &[], &converter, Some(&deep_seafloor()), 5.0, 0.0, &options,
        );
        assert_eq!(fill.len(), 90, "n_h=16 × 2層 → 15セル × 6頂点");
        for vertex in &fill {
            assert!(vertex.position[0] >= x_west - 1.0e-3 && vertex.position[0] <= x_east + 1.0e-3);
        }
        // 固定軸（緯度）も領域でクランプされる: 34.9 → 34.4。
        let clamped = SectionOptions {
            position_deg: 34.9,
            region: GeoRegion { lon: (138.0, 139.0), lat: (34.0, 34.4) },
            ..options
        };
        let fill = build_section_fill_vertices(
            &velocity, &[], &converter, Some(&deep_seafloor()), 5.0, 0.0, &clamped,
        );
        // 期待値は f32 の領域端から導く（34.4_f32 は 34.4000015… であり、
        // f64 リテラル 34.4 とは約 1.5e-6 度ずれる。実装は f32 端にクランプする）。
        let z_clamped = converter.geo_to_world(138.5, clamped.region.lat.1 as f64)[2];
        assert!(!fill.is_empty());
        for vertex in &fill {
            assert!((vertex.position[2] - z_clamped).abs() < 1.0e-3, "fixed axis must clamp to region");
        }
        // 領域が軸と交差しなければカーテンは無し。
        let outside = SectionOptions {
            region: GeoRegion { lon: (130.0, 131.0), lat: (34.0, 35.0) },
            ..options
        };
        assert!(build_section_vertices(
            &velocity, &[], &converter, Some(&deep_seafloor()), 5.0, 0.0, &outside,
        ).is_empty());
        assert!(build_section_fill_vertices(
            &velocity, &[], &converter, Some(&deep_seafloor()), 5.0, 0.0, &outside,
        ).is_empty());
    }
}
