use crate::{
    coordinate::GeoConverter,
    flow::FlowVertex,
    flow_display::{
        origin_depth_color, plankton_color, salinity_color, speed_color, temperature_anomaly_color,
        vertical_color, FlowColorMode, FlowDisplayOptions, GeoRegion,
    },
};

use s_field::VelocityField;

/// terrain.rs と同じ深度方向の表示倍率。
const OCEAN_VERTICAL_SCALE: f32 = 5.0;

/// 1フレームあたりに粒子が進む「格子幅に対する割合」。
///
/// 物理流速そのものではなく、流域スケールで流線が目に見える長さに
/// なるよう一定の割合で前进させる。駿河湾〜黒潮の流入パターンを
/// 視認することが目的のため、局所的な流速の大小ではなく流向を
/// 保ったまま一定長の軌跡を描く。
const VISUAL_CELL_FRACTION: f64 = 0.30;

/// 表示用の海底クリアランス（メートル）。
///
/// 流線を海底よりわずかに上に保ち、双線形補間と描画三角形メッシュの
/// 補間誤差で流線が海底面を貫通して見えるのを防ぐ。
const SEAFLOOR_CLEARANCE_M: f32 = 5.0;

/// 描画地形（GEBCO）と同じ軸で参照する海底標高サンプラー。
///
/// 標高はメートルで、負が海面下（海域）。粗いHYCOM格子の陸海マスクは
/// 細かい海底地形を解像しないため、粒子表示はこのサンプラーで
/// 「描画されている水槽の水柱の中」に拘束する。これがないと流線が
/// 海底や陸地の中を突き抜け、水槽の外へ流れ出るように見えてしまう。
#[derive(Clone, Debug)]
pub struct Seafloor {
    longitude: Vec<f64>,
    latitude: Vec<f64>,
    elevation: Vec<f32>,
    width: usize,
}

impl Seafloor {
    /// 地形軸（度）と標高グリッド（行優先 [lat][lon]）から構築する。
    /// 軸は単調（昇順・降順どちらでも可）であること。
    pub fn from_axes(longitude: &[f32], latitude: &[f32], elevation: &[f32]) -> Option<Self> {
        let width = longitude.len();
        let height = latitude.len();
        if width < 2 || height < 2 || elevation.len() != width * height {
            return None;
        }
        if !longitude.iter().all(|v| v.is_finite()) || !latitude.iter().all(|v| v.is_finite()) {
            return None;
        }
        let mut lon: Vec<f64> = longitude.iter().map(|&v| v as f64).collect();
        let mut lat: Vec<f64> = latitude.iter().map(|&v| v as f64).collect();
        let lon_asc = lon.windows(2).all(|w| w[1] > w[0]);
        let lon_desc = lon.windows(2).all(|w| w[1] < w[0]);
        let lat_asc = lat.windows(2).all(|w| w[1] > w[0]);
        let lat_desc = lat.windows(2).all(|w| w[1] < w[0]);
        if !(lon_asc || lon_desc) || !(lat_asc || lat_desc) {
            return None;
        }
        let mut elev = elevation.to_vec();
        if lon_desc {
            lon.reverse();
            for row in elev.chunks_exact_mut(width) {
                row.reverse();
            }
        }
        if lat_desc {
            lat.reverse();
            let mut flipped = Vec::with_capacity(elev.len());
            for row in elev.chunks_exact(width).rev() {
                flipped.extend_from_slice(row);
            }
            elev = flipped;
        }
        Some(Self { longitude: lon, latitude: lat, elevation: elev, width })
    }

    /// 双線形補間した海底標高（メートル、負=海面下）。領域外は端でクランプ。
    pub fn elevation_at(&self, longitude: f64, latitude: f64) -> f32 {
        let (x0, x1, tx) = bracket(&self.longitude, longitude);
        let (y0, y1, ty) = bracket(&self.latitude, latitude);
        let e00 = self.elevation[y0 * self.width + x0] as f64;
        let e10 = self.elevation[y0 * self.width + x1] as f64;
        let e01 = self.elevation[y1 * self.width + x0] as f64;
        let e11 = self.elevation[y1 * self.width + x1] as f64;
        let top = e00 + (e10 - e00) * tx;
        let bottom = e01 + (e11 - e01) * tx;
        (top + (bottom - top) * ty) as f32
    }

    /// その地点が「描画地形の水柱の中」かどうか。
    /// 海域（標高<0）であり、深度が海面と海底の間（クリアランス込み）にあること。
    pub fn is_water(&self, longitude: f64, latitude: f64, depth_m: f32) -> bool {
        if !depth_m.is_finite() || depth_m < 0.0 {
            return false;
        }
        let elevation = self.elevation_at(longitude, latitude);
        elevation.is_finite()
            && elevation < 0.0
            && depth_m <= (-elevation - SEAFLOOR_CLEARANCE_M).max(0.0)
    }
}

/// 昇順軸上で値を挟む区間と区間内比率を求める。
fn bracket(axis: &[f64], value: f64) -> (usize, usize, f64) {
    let last = axis.len() - 1;
    if value <= axis[0] {
        return (0, 1.min(last), 0.0);
    }
    if value >= axis[last] {
        return (last.saturating_sub(1), last, 1.0);
    }
    let upper = axis.partition_point(|&v| v < value).clamp(1, last);
    let lower = upper - 1;
    let span = axis[upper] - axis[lower];
    let t = if span > 0.0 { (value - axis[lower]) / span } else { 0.0 };
    (lower, upper, t)
}

/// 静的な流線を生成する。
pub struct FlowGenerator;

impl FlowGenerator {
    pub fn generate(
        velocity: &VelocityField,
        converter: &GeoConverter,
        seeds: &[[f32; 3]],
        dt_seconds: f32,
        length: usize,
        time: f64,
    ) -> Vec<FlowVertex> {
        Self::generate_with_seafloor(velocity, converter, seeds, dt_seconds, length, time, None)
    }

    /// 描画地形の水柱に拘束した静的流線を生成する。
    /// `seafloor` を渡すと、海底・陸地へ向かう線分はそこで打ち切る。
    pub fn generate_with_seafloor(
        velocity: &VelocityField,
        converter: &GeoConverter,
        seeds: &[[f32; 3]],
        dt_seconds: f32,
        length: usize,
        time: f64,
        seafloor: Option<&Seafloor>,
    ) -> Vec<FlowVertex> {
        let mut vertices = Vec::new();

        let Some(coordinates) = velocity.coordinates() else {
            return vertices;
        };

        let bounds = converter.bounds();

        for seed in seeds {
            let mut longitude = seed[0] as f64;
            let mut latitude = seed[1] as f64;
            let mut depth = seed[2];

            for _ in 0..length {
                if !coordinates.contains(longitude, latitude, depth) {
                    break;
                }

                if longitude < bounds.lon_min
                    || longitude > bounds.lon_max
                    || latitude < bounds.lat_min
                    || latitude > bounds.lat_max
                {
                    break;
                }

                let Some(vel) = velocity.sample_interpolated(longitude, latitude, depth, time) else {
                    break;
                };

                let u = vel[0] as f64;
                let v = vel[1] as f64;
                let w = vel[2] as f64;
                // 弱い流れでも流線を描けるよう、停止閾値は小さく保つ。
                if !u.is_finite() || !v.is_finite() || !w.is_finite() || u.hypot(v) < 0.005 {
                    break;
                }

                let Some(next) = integrate_rk4(
                    velocity,
                    [longitude, latitude, depth as f64],
                    dt_seconds.max(0.0) as f64,
                    time,
                ) else {
                    break;
                };
                let next_longitude = next[0];
                let next_latitude = next[1];
                let next_depth = next[2] as f32;

                if !coordinates.contains(next_longitude, next_latitude, next_depth) {
                    break;
                }

                if next_longitude < bounds.lon_min
                    || next_longitude > bounds.lon_max
                    || next_latitude < bounds.lat_min
                    || next_latitude > bounds.lat_max
                {
                    break;
                }

                if !segment_stays_in_water(
                    seafloor,
                    [longitude, latitude, depth as f64],
                    next,
                ) {
                    break;
                }

                let mut world_start = converter.ocean_to_world(longitude, latitude, depth);

                let mut world_end = converter.ocean_to_world(next_longitude, next_latitude, next_depth);

                // 海面をY=0、深度を下向きにし、海底地形と同じ垂直倍率で表示する。
                world_start[1] = -depth * OCEAN_VERTICAL_SCALE;
                world_end[1] = -next_depth * OCEAN_VERTICAL_SCALE;

                vertices.push(FlowVertex {
                    position: world_start,
                    color: FlowVertex::CYAN,
                });

                vertices.push(FlowVertex {
                    position: world_end,
                    color: FlowVertex::CYAN,
                });

                longitude = next_longitude;
                latitude = next_latitude;
                depth = next_depth;
            }
        }

        vertices
    }
}

/// 軌跡の1点。ワールド座標に加えて、表示フィルタ・色分けに必要な
/// 物理量（深度・鉛直流・流速・水温偏差）を保持する。
/// これにより深度バンドや湧昇抽出を「描画時」にライブ変更できる。
#[derive(Clone, Copy, Debug)]
struct TrailPoint {
    world: [f32; 3],
    /// 地理座標（表示領域フィルタ用）。
    longitude: f32,
    latitude: f32,
    depth_m: f32,
    w_mps: f32,
    speed_mps: f32,
    temp_anomaly: f32,
    /// 粒子の開始点の深さ [m]。起源深度カラー用。
    origin_depth_m: f32,
    /// その地点の植物プランクトン濃度 [mmol/m³]（NPZ モデル由来）。
    plankton_mmol: f32,
    /// その地点の塩分濃度 [PSU]（河川流入の淡水プルーム観察用）。
    salinity_psu: f32,
}

/// 1つの流速粒子と、その軌跡を保持する。
struct FlowParticle {
    origin_longitude: f64,
    origin_latitude: f64,
    origin_depth: f32,

    longitude: f64,
    latitude: f64,
    depth: f32,

    trail: Vec<TrailPoint>,
}

impl FlowParticle {
    /// 領域外・無効セルに出た粒子を開始点へ戻し、新しい流線を始めさせる。
    ///
    /// 以前は一度停止した粒子を永久に凍結していたため、時間が経つと
    /// 表示上の流線がすべて境界で止まって見えた。開始点へ再配置することで
    /// 流入の描画を継続的に供給する。
    fn respawn(&mut self) {
        self.longitude = self.origin_longitude;
        self.latitude = self.origin_latitude;
        self.depth = self.origin_depth;
        self.trail.clear();
    }
}

/// 流速データを使って粒子を時間発展させるシステム。
pub struct FlowParticleSystem {
    particles: Vec<FlowParticle>,
    vertical_scale: f32,
    max_trail_points: usize,
    seafloor: Option<Seafloor>,
    /// 粒子の移動を拘束する表示領域（既定は全世界）。
    region: GeoRegion,
    options: FlowDisplayOptions,
    /// 植物プランクトン場 [z][y][x]（mmol/m³）。粒子色分け用。
    /// 表示専用の NPZ モデルから毎フレーム供給される。
    plankton: Option<Vec<f32>>,
    /// 塩分場 [z][y][x]（PSU）。粒子色分け用。
    /// 表示専用の OceanField から毎フレーム供給される。
    salinity: Option<Vec<f32>>,
    /// プランクトン沈降速度 (m/s)。正の値で下向き沈降。
    /// 表示専用で、物理モデルには影響しない。
    plankton_sink_speed_mps: f64,
}

impl FlowParticleSystem {
    /// 初期位置から粒子を作成する。
    ///
    /// seedsは[経度、緯度、深度]。
    pub fn new(seeds: &[[f32; 3]], max_trail_points: usize) -> Self {
        Self::new_with_vertical_scale(seeds, max_trail_points, OCEAN_VERTICAL_SCALE)
    }

    /// 深度方向の表示倍率を指定して粒子を作成する。
    pub fn new_with_vertical_scale(seeds: &[[f32; 3]], max_trail_points: usize, vertical_scale: f32) -> Self {
        let max_trail_points = max_trail_points.max(2);
        let particles = seeds
            .iter()
            .map(|seed| FlowParticle {
                origin_longitude: seed[0] as f64,
                origin_latitude: seed[1] as f64,
                origin_depth: seed[2],

                longitude: seed[0] as f64,
                latitude: seed[1] as f64,
                depth: seed[2],

                trail: Vec::with_capacity(max_trail_points),
            })
            .collect();

        Self {
            particles,
            vertical_scale: if vertical_scale.is_finite() && vertical_scale > 0.0 { vertical_scale } else { OCEAN_VERTICAL_SCALE },
            max_trail_points,
            seafloor: None,
            region: GeoRegion::full(),
            options: FlowDisplayOptions::default(),
            plankton: None,
            salinity: None,
            plankton_sink_speed_mps: 0.0,
        }
    }

    /// 粒子を描画地形（GEBCO）の水柱に拘束する。
    ///
    /// 粗いHYCOMマスクは細かい海底地形を解像しないため、この拘束がないと
    /// 流線が海底斜面や陸地の中を突き抜け、水槽の外へ流れ出るように見える。
    /// 地形へ向かう線分は描かず、粒子は開始点へ戻して流線を供給し続ける。
    pub fn with_seafloor(mut self, seafloor: Seafloor) -> Self {
        self.seafloor = Some(seafloor);
        self
    }

    /// 粒子の移動を表示領域（経度帯・緯度帯）に拘束する。
    ///
    /// 領域外へ出た粒子は開始点へ再配置される。シードは領域内で
    /// 選び直すため（render 側）、狭い領域でも流線の密度が保たれる。
    /// あくまで表示用の拘束で、ソルバーの計算領域は変わらない。
    pub fn with_region(mut self, region: GeoRegion) -> Self {
        self.region = region;
        self
    }

    /// 全粒子を1フレーム分だけ移動させる。
    pub fn update(
        &mut self,
        velocity: &VelocityField,
        converter: &GeoConverter,
        dt_seconds: f32,
        speed_multiplier: f32,
        time: f64,
    ) {
        self.update_with_temperature_and_disappear_speed(velocity, &[], converter, dt_seconds, speed_multiplier, time, 0.005);
    }

    pub fn update_with_disappear_speed(
        &mut self,
        velocity: &VelocityField,
        converter: &GeoConverter,
        dt_seconds: f32,
        speed_multiplier: f32,
        time: f64,
        disappear_speed_mps: f32,
    ) {
        self.update_with_temperature_and_disappear_speed(
            velocity, &[], converter, dt_seconds, speed_multiplier, time, disappear_speed_mps,
        );
    }

    /// Updates particles and colors them by temperature anomaly and vertical flow.
    /// Cyan/green highlights upward motion; warm/cold anomalies use orange/blue.
    pub fn update_with_temperature(
        &mut self,
        velocity: &VelocityField,
        temperature: &[f32],
        converter: &GeoConverter,
        dt_seconds: f32,
        speed_multiplier: f32,
        time: f64,
    ) {
        self.update_with_temperature_and_disappear_speed(
            velocity, temperature, converter, dt_seconds, speed_multiplier, time, 0.005,
        );
    }

    /// 粒子を流向に沿って一定の「見た目歩幅」で前进させ、流域スケールで
    /// 視認できる長さの流線を描く。`disappear_speed_mps` 以下の流速や
    /// 領域外・無効セルでは開始点へ再配置し、流線の供給を続ける。
    ///
    /// 従来の挙動（水温スライスの有無で色分け）を保つ互換ラッパー。
    pub fn update_with_temperature_and_disappear_speed(
        &mut self,
        velocity: &VelocityField,
        temperature: &[f32],
        converter: &GeoConverter,
        dt_seconds: f32,
        speed_multiplier: f32,
        time: f64,
        disappear_speed_mps: f32,
    ) {
        self.options = FlowDisplayOptions {
            color_mode: if temperature.is_empty() {
                FlowColorMode::Neutral
            } else {
                FlowColorMode::Temperature
            },
            ..Default::default()
        };
        self.update_core(
            velocity,
            temperature,
            converter,
            dt_seconds,
            speed_multiplier,
            time,
            disappear_speed_mps,
        );
    }

    /// 表示スタイル（色分け・深度バンド・湧昇抽出・鉛直強調）を指定して更新する。
    /// スタイルはすべて表示のみで、ソルバー・入力データには影響しない。
    pub fn update_styled(
        &mut self,
        velocity: &VelocityField,
        temperature: &[f32],
        converter: &GeoConverter,
        dt_seconds: f32,
        speed_multiplier: f32,
        time: f64,
        disappear_speed_mps: f32,
        options: &FlowDisplayOptions,
    ) {
        self.options = *options;
        self.update_core(
            velocity,
            temperature,
            converter,
            dt_seconds,
            speed_multiplier,
            time,
            disappear_speed_mps,
        );
    }

    /// 表示スタイルを設定する（vertices() の色分け・フィルタに使う）。
    pub fn set_display_options(&mut self, options: FlowDisplayOptions) {
        self.options = options;
    }

    /// 植物プランクトン場 [z][y][x]（mmol/m³）を設定する。
    /// 粒子は移動時にこの場を最近傍サンプリングして軌跡点に保存し、
    /// プランクトンモードで色分けする。表示専用（物理は不変）。
    pub fn set_plankton(&mut self, field: &[f32]) {
        self.plankton = Some(field.to_vec());
    }

    /// 塩分場 [z][y][x]（PSU）を設定する。
    /// 粒子は移動時にこの場を最近傍サンプリングして軌跡点に保存し、
    /// 塩分モードで色分けする。表示専用（物理は不変）。
    pub fn set_salinity(&mut self, field: &[f32]) {
        self.salinity = Some(field.to_vec());
    }

    /// プランクトン沈降速度を設定する（m/s、正で下向き）。
    /// 表示専用で、物理モデルには影響しない。プランクトン粒子が
    /// 重力沈降する様子を可視化するために使う。
    pub fn set_plankton_sink_speed(&mut self, sink_speed_mps: f64) {
        self.plankton_sink_speed_mps = sink_speed_mps.max(0.0);
    }

    /// 軌跡の長さをライブ変更する。長い軌跡は先頭から切り詰める。
    pub fn set_max_trail_points(&mut self, max_trail_points: usize) {
        self.max_trail_points = max_trail_points.max(2);
        for particle in &mut self.particles {
            while particle.trail.len() > self.max_trail_points {
                particle.trail.remove(0);
            }
        }
    }

    fn update_core(
        &mut self,
        velocity: &VelocityField,
        temperature: &[f32],
        converter: &GeoConverter,
        dt_seconds: f32,
        speed_multiplier: f32,
        time: f64,
        disappear_speed_mps: f32,
    ) {
        let Some(coordinates) = velocity.coordinates() else {
            return;
        };

        let bounds = converter.bounds();
        let temperature_reference = if temperature.is_empty() {
            10.0
        } else {
            let (sum, count) = temperature.iter().copied().filter(|value| value.is_finite())
                .fold((0.0_f32, 0_usize), |(sum, count), value| (sum + value, count + 1));
            if count == 0 { 10.0 } else { sum / count as f32 }
        };

        // 格子幅（メートル）。見た目歩幅の基準にする。
        let min_lon_step = coordinates.longitude().windows(2)
            .map(|pair| (pair[1] - pair[0]).abs()).fold(f64::INFINITY, f64::min);
        let min_lat_step = coordinates.latitude().windows(2)
            .map(|pair| (pair[1] - pair[0]).abs()).fold(f64::INFINITY, f64::min);
        let min_depth_step = coordinates.depth().windows(2)
            .map(|pair| (pair[1] - pair[0]).abs() as f64).fold(f64::INFINITY, f64::min);

        let speed_scale = (speed_multiplier.max(0.0) as f64 / 10.0).clamp(0.1, 10.0);
        // 鉛直移動の表示強調。軌跡の見た目だけを変える（物理は不変）。
        let w_scale = self.options.vertical_boost.max(0.0) as f64;
        let _ = dt_seconds; // 見た目歩幅は実時間ではなく格子幅基準で一定にする。

        for particle in &mut self.particles {
            let position_is_valid =
                coordinates.contains(particle.longitude, particle.latitude, particle.depth)
                    && particle.longitude >= bounds.lon_min
                    && particle.longitude <= bounds.lon_max
                    && particle.latitude >= bounds.lat_min
                    && particle.latitude <= bounds.lat_max
                    && self.region.contains(particle.longitude, particle.latitude)
                    && self.seafloor.as_ref().map_or(true, |seafloor| {
                        seafloor.is_water(particle.longitude, particle.latitude, particle.depth)
                    });

            if !position_is_valid {
                particle.respawn();
                continue;
            }

            let Some(vel) = velocity.sample_interpolated(
                particle.longitude,
                particle.latitude,
                particle.depth,
                time,
            ) else {
                particle.respawn();
                continue;
            };

            let u = vel[0] as f64;
            let v = vel[1] as f64;
            let w = vel[2] as f64;

            if !u.is_finite() || !v.is_finite() || !w.is_finite() {
                particle.respawn();
                continue;
            }

            // 最近傍セルの水温偏差。表示用の診断量であり、運動方程式の
            // 浮力項の代わりではない。軌跡点に保存して描画時に色分けする。
            let temp_anomaly = if temperature.is_empty() {
                0.0
            } else {
                let ix = nearest_axis_index(coordinates.longitude(), particle.longitude);
                let iy = nearest_axis_index(coordinates.latitude(), particle.latitude);
                let iz = coordinates.depth().iter().enumerate()
                    .min_by(|(_, a), (_, b)| (**a - particle.depth).abs().total_cmp(&(**b - particle.depth).abs()))
                    .map(|(i, _)| i).unwrap_or(0);
                let nx = coordinates.width(); let ny = coordinates.height();
                let idx = iz.saturating_mul(nx * ny).saturating_add(iy.saturating_mul(nx)).saturating_add(ix);
                let t = temperature.get(idx).copied().filter(|value| value.is_finite()).unwrap_or(temperature_reference);
                ((t - temperature_reference) / 4.0).clamp(-1.0, 1.0)
            };

            let horizontal_speed = u.hypot(v);
            let local_speed = horizontal_speed.hypot(w);
            // 植物プランクトン場の最近傍サンプル（表示専用・NPZ モデル由来）。
            let plankton_mmol = match &self.plankton {
                Some(field) if !field.is_empty() => {
                    let ix = nearest_axis_index(coordinates.longitude(), particle.longitude);
                    let iy = nearest_axis_index(coordinates.latitude(), particle.latitude);
                    let iz = coordinates.depth().iter().enumerate()
                        .min_by(|(_, a), (_, b)| (**a - particle.depth).abs().total_cmp(&(**b - particle.depth).abs()))
                        .map(|(i, _)| i).unwrap_or(0);
                    let nx = coordinates.width();
                    let ny = coordinates.height();
                    let idx = iz.saturating_mul(nx * ny).saturating_add(iy.saturating_mul(nx)).saturating_add(ix);
                    field.get(idx).copied().filter(|value| value.is_finite()).unwrap_or(0.0)
                }
                _ => 0.0,
            };
            // 塩分場の最近傍サンプル（表示専用・OceanField由来）。
            let salinity_psu = match &self.salinity {
                Some(field) if !field.is_empty() => {
                    let ix = nearest_axis_index(coordinates.longitude(), particle.longitude);
                    let iy = nearest_axis_index(coordinates.latitude(), particle.latitude);
                    let iz = coordinates.depth().iter().enumerate()
                        .min_by(|(_, a), (_, b)| (**a - particle.depth).abs().total_cmp(&(**b - particle.depth).abs()))
                        .map(|(i, _)| i).unwrap_or(0);
                    let nx = coordinates.width();
                    let ny = coordinates.height();
                    let idx = iz.saturating_mul(nx * ny).saturating_add(iy.saturating_mul(nx)).saturating_add(ix);
                    field.get(idx).copied().filter(|value| value.is_finite()).unwrap_or(34.0)
                }
                _ => 34.0,
            };
            let disappear_threshold = if disappear_speed_mps.is_finite() {
                disappear_speed_mps.max(0.0) as f64
            } else { 0.005 };
            if local_speed <= disappear_threshold || horizontal_speed <= 1.0e-9 {
                // 陸域・完全な停滞セルに出た粒子は開始点へ戻し、新しい流線を
                // 供給し続ける（境界で永久に凍結して表示が消えるのを防ぐ）。
                particle.respawn();
                continue;
            }

            let cos_lat_abs = particle.latitude.to_radians().cos().abs().max(1.0e-6);
            let horizontal_cell_m = (min_lon_step * 111_320.0 * cos_lat_abs)
                .min(min_lat_step * 110_540.0);
            let vertical_cell_m = min_depth_step;

            // 流向は RK4 で正確に保ちつつ、1フレームの移動距離を格子幅の
            // 一定割合に正規化する。これにより弱い湾内流でも黒潮本流でも
            // 同程度の長さの流線が描かれ、流入パターンが視認できる。
            let visual_step_m = if horizontal_cell_m.is_finite() && horizontal_cell_m > 0.0 {
                horizontal_cell_m * VISUAL_CELL_FRACTION * speed_scale
            } else {
                horizontal_speed * 5.0
            };
            let mut dt = visual_step_m / horizontal_speed;
            let boosted_w_abs = w.abs() * w_scale;
            if vertical_cell_m.is_finite() && vertical_cell_m > 0.0 && boosted_w_abs > 1.0e-9 {
                dt = dt.min(vertical_cell_m * 0.45 / boosted_w_abs);
            }
            if !dt.is_finite() || dt <= 0.0 {
                continue;
            }

            let start = [particle.longitude, particle.latitude, particle.depth as f64];
            // RK4 中間点がマスクセルに触れた場合はサブステップを縮めて再試行する。
            // プランクトン沈降速度は、プランクトンモード時のみ適用する（表示専用）。
            let sink_speed = if matches!(self.options.color_mode, FlowColorMode::Plankton) {
                self.plankton_sink_speed_mps
            } else {
                0.0
            };
            let mut accepted = None;
            let mut trial_dt = dt;
            for _ in 0..=8 {
                if let Some(next) = integrate_rk4_boosted_with_sink(velocity, start, trial_dt, time, w_scale, sink_speed) {
                    accepted = Some((next, trial_dt));
                    break;
                }
                trial_dt *= 0.5;
            }
            let Some((next, _accepted_dt)) = accepted else {
                continue;
            };
            let next_longitude = next[0];
            let next_latitude = next[1];
            let next_depth = next[2] as f32;
            let next_position_is_valid = next_depth.is_finite()
                && coordinates.contains(next_longitude, next_latitude, next_depth)
                && next_longitude >= bounds.lon_min
                && next_longitude <= bounds.lon_max
                && next_latitude >= bounds.lat_min
                && next_latitude <= bounds.lat_max
                && self.region.contains(next_longitude, next_latitude);

            if !next_position_is_valid {
                particle.respawn();
                continue;
            }

            // 描画地形の海底・陸地へ向かう線分は描画しない。
            // 端点だけでなく線分の内部も検査し、狭い陸地をまたぐ
            // トンネリングも防ぐ。水槽の外へ出る軌道を作らないための拘束。
            if !segment_stays_in_water(self.seafloor.as_ref(), start, next) {
                particle.respawn();
                continue;
            }

            let mut world_start =
                converter.ocean_to_world(particle.longitude, particle.latitude, particle.depth);

            let mut world_end = converter.ocean_to_world(next_longitude, next_latitude, next_depth);

            // 海面をY=0、深度を下向きにし、海底地形と同じ垂直倍率で表示する。
            world_start[1] = -particle.depth * self.vertical_scale;
            world_end[1] = -next_depth * self.vertical_scale;

            if particle.trail.is_empty() {
                particle.trail.push(TrailPoint {
                    world: world_start,
                    longitude: particle.longitude as f32,
                    latitude: particle.latitude as f32,
                    depth_m: particle.depth,
                    w_mps: w as f32,
                    speed_mps: horizontal_speed as f32,
                    temp_anomaly,
                    origin_depth_m: particle.origin_depth,
                    plankton_mmol,
                    salinity_psu,
                });
            }
            if particle.trail.len() >= self.max_trail_points {
                particle.trail.remove(0);
            }
            particle.trail.push(TrailPoint {
                world: world_end,
                longitude: next_longitude as f32,
                latitude: next_latitude as f32,
                depth_m: next_depth,
                w_mps: w as f32,
                speed_mps: horizontal_speed as f32,
                temp_anomaly,
                origin_depth_m: particle.origin_depth,
                plankton_mmol,
                salinity_psu,
            });

            particle.longitude = next_longitude;
            particle.latitude = next_latitude;
            particle.depth = next_depth;
        }
    }

    /// 各粒子の現在位置（頭の点）だけを `FlowVertex` で返す。
    ///
    /// PointList パイプラインで「点」として描画するための頂点群。
    /// 軌跡（線分）は返さず、現在位置の1点だけを返す。これにより、
    /// プランクトン濃度で色分けされた粒子の雲を、流線ではなく
    /// 「点の集合」として立体的に観察できる。軌道は update() 内で
    /// RK4 積分により正確に計算されているため、点は実際の流場で
    /// 流される（固定された格子点ではない）。
    ///
    /// 深度バンド・湧昇抽出・プランクトン抽出は `options` に従って
    /// 「描画時」に適用される。色も `point_color` で軌跡点の物理量から
    /// 計算される（プランクトンモードなら局所濃度で色分け）。
    pub fn point_vertices(&self) -> Vec<FlowVertex> {
        let mut vertices = Vec::new();
        let options = &self.options;

        for particle in &self.particles {
            let Some(last) = particle.trail.last() else {
                continue;
            };
            if !options.passes_geo(last.longitude, last.latitude, last.depth_m, last.w_mps)
                || !options.passes_plankton(last.plankton_mmol)
                || !options.passes_salinity(last.salinity_psu)
            {
                continue;
            }
            let color = self.point_color(last);
            vertices.push(FlowVertex {
                position: last.world,
                color,
            });
        }

        vertices
    }

    /// プランクトン粒子専用の頂点生成。
    ///
    /// 各粒子の軌跡の最後の複数点を、**プランクトン濃度で色分け**して返す。
    /// 現在の `color_mode` に関わらず、常に `plankton_color` を使う。
    /// これにより、プランクトン表示がオンのときは粒子が常に
    /// プランクトン濃度で色分けされる（流速や水温モードでも）。
    ///
    /// 軌道は `update()` 内の RK4 積分で正確に計算されるため、
    /// 粒子は実際の流場で流される。深度バンド・ブルーム抽出しきい値は
    /// `options` に従って適用される。
    ///
    /// 軌跡の最後の 8 点を返すことで、流線のような軌跡効果を持たせ、
    /// プランクトンが海流に乗って流れている様子を視覚的に強調する。
    /// 古い点ほど薄くなる（アルファ値は変更できないが、色を暗くする）。
    pub fn plankton_point_vertices(&self, reference_mmol: f32) -> Vec<FlowVertex> {
        let mut vertices = Vec::new();
        let options = &self.options;
        let reference = reference_mmol.max(0.01);
        // 軌跡の最後の 8 点を描画（trail 効果）
        const TRAIL_LENGTH: usize = 8;

        for particle in &self.particles {
            if particle.trail.is_empty() {
                continue;
            }
            let last = particle.trail.last().unwrap();
            // 深度バンド・湧昇抽出・ブルーム抽出を適用（最新の点で判定）
            if !options.passes_geo(last.longitude, last.latitude, last.depth_m, last.w_mps)
                || !options.passes_plankton(last.plankton_mmol)
            {
                continue;
            }
            // 軌跡の最後の TRAIL_LENGTH 点を描画
            let start = particle.trail.len().saturating_sub(TRAIL_LENGTH);
            for (i, point) in particle.trail.iter().skip(start).enumerate() {
                let is_last = i == particle.trail.len() - start - 1;
                // 常にプランクトン濃度で色分け（現在の color_mode に関わらず）
                let mut color = crate::flow_display::plankton_color(point.plankton_mmol, reference);
                // 古い点は暗くする（trail 効果）
                if !is_last {
                    let fade = 0.4 + 0.6 * (i as f32 / (TRAIL_LENGTH - 1) as f32);
                    color = [color[0] * fade, color[1] * fade, color[2] * fade];
                }
                vertices.push(FlowVertex {
                    position: point.world,
                    color,
                });
            }
        }

        vertices
    }

    /// 軌跡と現在位置のマーカーを描画用頂点に変換する。
    ///
    /// 深度バンド・湧昇抽出はここで「描画時」に適用されるため、
    /// シミュレーション表示中でもライブに変更できる。
    /// 色分けも軌跡点ごとの物理量から計算するので、モード切替は即時に反映される。
    ///
    /// 既存のLineListパイプラインで描画できるよう、
    /// 粒子は小さな十字形の線分として表現する。
    pub fn vertices(&self) -> Vec<FlowVertex> {
        let mut vertices = Vec::new();

        // ワールド座標単位でのマーカーの半径。流域スケールで視認できる大きさ。
        let marker_size = 700.0_f32;
        let options = &self.options;

        for particle in &self.particles {
            // ------------------------------------------
            // 流線（深度バンド・湧昇抽出を線分単位で適用）
            // ------------------------------------------

            for segment in particle.trail.windows(2) {
                let a = &segment[0];
                let b = &segment[1];
                if !options.passes_geo(a.longitude, a.latitude, a.depth_m, a.w_mps)
                    || !options.passes_geo(b.longitude, b.latitude, b.depth_m, b.w_mps)
                    || !options.passes_plankton(a.plankton_mmol)
                    || !options.passes_plankton(b.plankton_mmol)
                    || !options.passes_salinity(a.salinity_psu)
                    || !options.passes_salinity(b.salinity_psu)
                {
                    continue;
                }

                vertices.push(FlowVertex {
                    position: a.world,
                    color: self.point_color(a),
                });

                vertices.push(FlowVertex {
                    position: b.world,
                    color: self.point_color(b),
                });
            }

            // ------------------------------------------
            // 粒子マーカー
            // ------------------------------------------

            let Some(last) = particle.trail.last() else {
                continue;
            };
            if !options.passes_geo(last.longitude, last.latitude, last.depth_m, last.w_mps)
                || !options.passes_plankton(last.plankton_mmol)
                || !options.passes_salinity(last.salinity_psu)
            {
                continue;
            }
            let color = self.point_color(last);

            let [x, y, z] = last.world;

            // X方向の線分。
            vertices.push(FlowVertex {
                position: [x - marker_size, y, z],
                color,
            });

            vertices.push(FlowVertex {
                position: [x + marker_size, y, z],
                color,
            });

            // Y方向の線分。
            vertices.push(FlowVertex {
                position: [x, y - marker_size, z],
                color,
            });

            vertices.push(FlowVertex {
                position: [x, y + marker_size, z],
                color,
            });

            // Z方向の線分。
            vertices.push(FlowVertex {
                position: [x, y, z - marker_size],
                color,
            });

            vertices.push(FlowVertex {
                position: [x, y, z + marker_size],
                color,
            });
        }

        vertices
    }

    /// 軌跡点の物理量と現在の表示モードから色を決める。
    fn point_color(&self, point: &TrailPoint) -> [f32; 3] {
        match self.options.color_mode {
            FlowColorMode::Neutral => FlowVertex::CYAN,
            FlowColorMode::Temperature => {
                temperature_anomaly_color(point.temp_anomaly, point.w_mps)
            }
            FlowColorMode::Vertical => {
                vertical_color(point.w_mps, self.options.vertical_reference_mps)
            }
            FlowColorMode::Speed => {
                speed_color(point.speed_mps, self.options.speed_reference_mps)
            }
            FlowColorMode::OriginDepth => {
                origin_depth_color(point.origin_depth_m, self.options.origin_reference_depth_m)
            }
            FlowColorMode::Plankton => {
                plankton_color(point.plankton_mmol, self.options.plankton_reference_mmol)
            }
            FlowColorMode::Salinity => {
                salinity_color(
                    point.salinity_psu,
                    self.options.salinity_min_psu,
                    self.options.salinity_max_psu,
                )
            }
        }
    }

    pub fn particle_count(&self) -> usize {
        self.particles.len()
    }
}

/// Returns geographic particle derivatives in [degrees longitude/s,
/// degrees latitude/s, positive-down depth m/s]. HYCOM/SOS u and v are
/// eastward/northward m/s; w is positive upward.
/// `w_scale` は鉛直移動の表示強調倍率（1.0 で物理どおり）。
/// `sink_speed_mps` はプランクトン沈降速度（m/s、正で下向き）。表示専用。
fn particle_derivative_with_sink(
    velocity: &VelocityField,
    position: [f64; 3],
    time: f64,
    w_scale: f64,
    sink_speed_mps: f64,
) -> Option<[f64; 3]> {
    let [longitude, latitude, depth] = position;
    let cos_lat = latitude.to_radians().cos();
    if !cos_lat.is_finite() || cos_lat.abs() < 1.0e-6 {
        return None;
    }
    let value = velocity.sample_interpolated(longitude, latitude, depth as f32, time)?;
    let [u, v, w] = [value[0] as f64, value[1] as f64, value[2] as f64];
    if !u.is_finite() || !v.is_finite() || !w.is_finite() {
        return None;
    }
    // 鉛直方向: -w (w は正で上向き) + sink_speed (正で下向き沈降)
    // depth は正で下向きなので、下向き速度は depth を増加させる。
    let vertical_speed = -w * w_scale + sink_speed_mps;
    Some([
        u / (111_320.0 * cos_lat),
        v / 110_540.0,
        vertical_speed,
    ])
}

/// 沈降速度なしのラッパー（互換性のため）。
fn particle_derivative(
    velocity: &VelocityField,
    position: [f64; 3],
    time: f64,
    w_scale: f64,
) -> Option<[f64; 3]> {
    particle_derivative_with_sink(velocity, position, time, w_scale, 0.0)
}

/// Fourth-order Runge-Kutta integration in geographic coordinates.
fn integrate_rk4(
    velocity: &VelocityField,
    position: [f64; 3],
    dt: f64,
    time: f64,
) -> Option<[f64; 3]> {
    integrate_rk4_boosted(velocity, position, dt, time, 1.0)
}

/// 鉛直移動を表示倍率 `w_scale` で強調した RK4 積分。
/// w_scale = 1.0 なら物理どおりの軌跡。
/// `sink_speed_mps` はプランクトン沈降速度（m/s、正で下向き）。表示専用。
fn integrate_rk4_boosted_with_sink(
    velocity: &VelocityField,
    position: [f64; 3],
    dt: f64,
    time: f64,
    w_scale: f64,
    sink_speed_mps: f64,
) -> Option<[f64; 3]> {
    let k1 = particle_derivative_with_sink(velocity, position, time, w_scale, sink_speed_mps)?;
    let p2 = add_scaled(position, k1, dt * 0.5);
    let k2 = particle_derivative_with_sink(velocity, p2, time, w_scale, sink_speed_mps)?;
    let p3 = add_scaled(position, k2, dt * 0.5);
    let k3 = particle_derivative_with_sink(velocity, p3, time, w_scale, sink_speed_mps)?;
    let p4 = add_scaled(position, k3, dt);
    let k4 = particle_derivative_with_sink(velocity, p4, time, w_scale, sink_speed_mps)?;

    let mut next = position;
    for axis in 0..3 {
        next[axis] += dt * (k1[axis] + 2.0 * k2[axis] + 2.0 * k3[axis] + k4[axis]) / 6.0;
    }
    next.iter().all(|value| value.is_finite()).then_some(next)
}

/// 沈降速度なしのラッパー（互換性のため）。
fn integrate_rk4_boosted(
    velocity: &VelocityField,
    position: [f64; 3],
    dt: f64,
    time: f64,
    w_scale: f64,
) -> Option<[f64; 3]> {
    integrate_rk4_boosted_with_sink(velocity, position, dt, time, w_scale, 0.0)
}

#[inline]
fn add_scaled(position: [f64; 3], derivative: [f64; 3], scale: f64) -> [f64; 3] {
    [
        position[0] + derivative[0] * scale,
        position[1] + derivative[1] * scale,
        position[2] + derivative[2] * scale,
    ]
}

/// 線分全体が描画地形の水柱の中に収まるか検査する。
/// 端点に加えて内部3点（25/50/75%）をサンプリングし、
/// 海底斜面や狭い陸地を突き抜ける線分を拒否する。
fn segment_stays_in_water(seafloor: Option<&Seafloor>, start: [f64; 3], end: [f64; 3]) -> bool {
    let Some(seafloor) = seafloor else {
        return true;
    };
    if !seafloor.is_water(start[0], start[1], start[2] as f32)
        || !seafloor.is_water(end[0], end[1], end[2] as f32)
    {
        return false;
    }
    for &t in &[0.25_f64, 0.5, 0.75] {
        let longitude = start[0] + (end[0] - start[0]) * t;
        let latitude = start[1] + (end[1] - start[1]) * t;
        let depth = (start[2] + (end[2] - start[2]) * t) as f32;
        if !seafloor.is_water(longitude, latitude, depth) {
            return false;
        }
    }
    true
}

pub(crate) fn nearest_axis_index(axis: &[f64], value: f64) -> usize {
    axis.iter().enumerate().min_by(|(_, a), (_, b)| (**a - value).abs().total_cmp(&(**b - value).abs())).map(|(i, _)| i).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{integrate_rk4, FlowParticleSystem, Seafloor};
    use crate::coordinate::{GeoBounds, GeoConverter};
    use s_field::{Coordinates, Grid4D, VelocityField};

    #[test]
    fn rk4_follows_uniform_east_north_and_upward_velocity() {
        let grid = Grid4D::new([1, 2, 2, 2], [1.0, 100.0, 1.0, 1.0]);
        let coordinates = Coordinates::new(
            grid.clone(),
            vec![34.0, 35.0],
            vec![138.0, 139.0],
            vec![0.0, 100.0],
            vec![0.0],
        );
        let mut velocity = VelocityField::with_coordinates(grid, coordinates);
        velocity.u_mut().fill(1.0);
        velocity.v_mut().fill(0.5);
        velocity.w_mut().fill(0.1);

        let start = [138.5, 34.5, 50.0];
        let next = integrate_rk4(&velocity, start, 10.0, 0.0).unwrap();

        assert!(next[0] > start[0], "eastward u must increase longitude");
        assert!(next[1] > start[1], "northward v must increase latitude");
        assert!(next[2] < start[2], "upward-positive w must decrease depth");

        let expected_lon = start[0] + 10.0 / (111_320.0 * start[1].to_radians().cos());
        let expected_lat = start[1] + 5.0 / 110_540.0;
        // w は f32 で格納されるため、期待値も同じ f32 値から導く。
        // 0.1_f32 は 0.10000000149… であり、リテラル 1.0 とは約 1.5e-8 ずれる。
        let expected_depth = start[2] - (0.1_f32 as f64) * 10.0;
        assert!((next[0] - expected_lon).abs() < 1.0e-9);
        assert!((next[1] - expected_lat).abs() < 1.0e-9);
        assert!((next[2] - expected_depth).abs() < 1.0e-10);
    }

    // ----------------------------------------------------------
    // 水槽（描画地形の水柱）への拘束テスト
    // ----------------------------------------------------------

    fn uniform_eastward_field() -> VelocityField {
        let grid = Grid4D::new([1, 2, 2, 3], [1.0, 1000.0, 1.0, 1.0]);
        let coordinates = Coordinates::new(
            grid.clone(),
            vec![34.0, 35.0],
            vec![138.0, 138.5, 139.0],
            vec![0.0, 1000.0],
            vec![0.0],
        );
        let mut velocity = VelocityField::with_coordinates(grid, coordinates);
        velocity.u_mut().fill(0.5);
        velocity.v_mut().fill(0.0);
        velocity.w_mut().fill(0.0);
        velocity
    }

    fn test_converter() -> GeoConverter {
        GeoConverter::new(GeoBounds::new(138.0, 139.0, 34.0, 35.0), 100_000.0)
    }

    /// 西側は水深2000m、138.5°E以東は陸地（+50m）の地形。
    fn west_deep_east_land() -> Seafloor {
        let elevation = vec![-2000.0, 50.0, 50.0, -2000.0, 50.0, 50.0];
        Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 35.0], &elevation).unwrap()
    }

    #[test]
    fn seafloor_bilinear_interpolation_and_water_check() {
        let seafloor = west_deep_east_land();
        assert_eq!(seafloor.elevation_at(138.0, 34.5), -2000.0);
        assert_eq!(seafloor.elevation_at(138.5, 34.5), 50.0);
        let mid = seafloor.elevation_at(138.25, 34.5);
        assert!((mid - (-975.0)).abs() < 1.0e-3, "bilinear midpoint: {mid}");
        assert!(seafloor.is_water(138.25, 34.5, 100.0));
        assert!(!seafloor.is_water(138.6, 34.5, 100.0), "land must not be water");
        assert!(!seafloor.is_water(138.25, 34.5, 1500.0), "below seafloor must not be water");
        assert!(!seafloor.is_water(138.25, 34.5, -1.0), "above sea surface must not be water");
    }

    #[test]
    fn seafloor_accepts_descending_axes() {
        let seafloor = Seafloor::from_axes(
            &[139.0, 138.5, 138.0],
            &[35.0, 34.0],
            &[50.0, 50.0, -2000.0, 50.0, 50.0, -2000.0],
        )
        .unwrap();
        assert_eq!(seafloor.elevation_at(138.0, 34.5), -2000.0);
        assert_eq!(seafloor.elevation_at(138.5, 34.5), 50.0);
    }

    #[test]
    fn particle_respawns_before_entering_land() {
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        // 138.125 は f32 で厳密に表現できるため、期待値とビット一致で比較できる。
        let seeds = [[138.125_f32, 34.5, 100.0]];
        let mut system = FlowParticleSystem::new(&seeds, 48).with_seafloor(west_deep_east_land());

        // 見た目歩幅は0.3×格子幅=0.15°。138.125→138.275→138.425→(138.575は陸)。
        for frame in 0..6 {
            system.update(&velocity, &converter, 0.016, 10.0, 0.0);
            for vertex in system.vertices() {
                assert!(
                    vertex.position[0] < 46_300.0,
                    "frame {frame}: streamline entered land at x={}",
                    vertex.position[0]
                );
            }
        }

        // 3フレーム目で陸に当たり、開始点へ戻って軌跡がリセットされる。
        let mut system = FlowParticleSystem::new(&seeds, 48).with_seafloor(west_deep_east_land());
        for _ in 0..3 {
            system.update(&velocity, &converter, 0.016, 10.0, 0.0);
        }
        let particle = &system.particles[0];
        assert!((particle.longitude - 138.125).abs() < 1.0e-9, "must respawn at origin");
        assert!(particle.trail.is_empty(), "respawn must clear the trail (no jump line)");
    }

    #[test]
    fn fresh_particles_grow_streamlines_at_frozen_time() {
        // タイムファインダーで過去を指した直後（時刻停止）でも流線が見えること。
        // 構築直後は軌跡が空で何も描けないが、時刻を進めずに見た目ステップだけ
        // 進めるウォームアップで軌跡が育ち、vertices() が空でなくなる。
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 100.0]];
        let mut system = FlowParticleSystem::new(&seeds, 24);
        assert!(system.vertices().is_empty(), "構築直後は軌跡が空");
        // 見た目歩幅は速度倍率 1 で 0.03×格子幅 = 0.015°。24 ステップで
        // 138.125 → 138.485°E（計算領域 138–139°E の内側）。時刻は 0.0 のまま。
        for _ in 0..24 {
            system.update(&velocity, &converter, 0.016, 1.0, 0.0);
        }
        assert!(!system.vertices().is_empty(), "ウォームアップで時刻停止でも流線が育つ");
        assert!(system.particles[0].trail.len() >= 2, "軌跡が2点以上あれば線分が描ける");
        // 時刻停止のままでも流線は流れ続ける（さらに進めても描画は維持）。
        for _ in 0..6 {
            system.update(&velocity, &converter, 0.016, 1.0, 0.0);
        }
        assert!(!system.vertices().is_empty(), "時刻停止でも流線は流れ続ける");
    }

    #[test]
    fn without_seafloor_particle_leaks_into_land() {
        // 拘束なしの旧挙動: 粗い格子マスクだけでは陸域へ侵入する。
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 100.0]];
        let mut system = FlowParticleSystem::new(&seeds, 48);
        for _ in 0..3 {
            system.update(&velocity, &converter, 0.016, 10.0, 0.0);
        }
        assert!(system.particles[0].longitude > 138.5);
    }

    #[test]
    fn particle_keeps_trail_in_deep_water() {
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 100.0]];
        let deep = Seafloor::from_axes(
            &[138.0, 138.5, 139.0],
            &[34.0, 35.0],
            &[-2000.0; 6],
        )
        .unwrap();
        let mut system = FlowParticleSystem::new(&seeds, 48).with_seafloor(deep);
        for _ in 0..3 {
            system.update(&velocity, &converter, 0.016, 10.0, 0.0);
        }
        let particle = &system.particles[0];
        assert_eq!(particle.trail.len(), 4);
        assert!((particle.longitude - 138.575).abs() < 1.0e-9);
    }

    // ----------------------------------------------------------
    // 表示スタイル（深度バンド・湧昇抽出・鉛直強調）のテスト
    // ----------------------------------------------------------

    use crate::flow_display::{FlowColorMode, FlowDisplayOptions};

    /// u=0.5 m/s、指定の w を持つ一様場。深度 0..1000 m。
    fn uniform_field_with_w(w: f32) -> VelocityField {
        let mut velocity = uniform_eastward_field();
        velocity.w_mut().fill(w);
        velocity
    }

    #[test]
    fn depth_band_hides_out_of_band_streamlines() {
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        // 浅い粒子（100 m）と深い粒子（900 m）。
        let seeds = [[138.125_f32, 34.5, 100.0], [138.125_f32, 34.5, 900.0]];
        let mut system = FlowParticleSystem::new(&seeds, 48);
        let options = FlowDisplayOptions {
            depth_band: (0.0, 200.0),
            ..Default::default()
        };
        for _ in 0..3 {
            system.update_styled(&velocity, &[], &converter, 0.016, 10.0, 0.0, 0.005, &options);
        }
        // 深い粒子は移動しているが描画されない。
        assert!(system.particles[1].longitude > 138.125);
        let vertices = system.vertices();
        assert!(!vertices.is_empty(), "shallow particle must still draw");
        for vertex in &vertices {
            // 深い粒子の軌跡 y = -900*5 = -4500。バンド内は y >= -1000。
            assert!(vertex.position[1] >= -1000.0 - 700.0, "deep streamline leaked: {vertex:?}");
        }
        // マーカー込みで浅い粒子の分だけ存在する（1粒子あたり 3線分*2 + 6 = 12）。
        assert_eq!(vertices.len(), 12);
    }

    #[test]
    fn upward_gate_extracts_only_rising_water() {
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 500.0]];
        let options = FlowDisplayOptions {
            color_mode: FlowColorMode::Vertical,
            vertical_gate_mps: 0.0005,
            upward_only: true,
            ..Default::default()
        };

        let rising = uniform_field_with_w(0.001);
        let mut system = FlowParticleSystem::new(&seeds, 48);
        for _ in 0..3 {
            system.update_styled(&rising, &[], &converter, 0.016, 10.0, 0.0, 0.005, &options);
        }
        assert!(!system.vertices().is_empty(), "rising water must be drawn");

        let sinking = uniform_field_with_w(-0.001);
        let mut system = FlowParticleSystem::new(&seeds, 48);
        for _ in 0..3 {
            system.update_styled(&sinking, &[], &converter, 0.016, 10.0, 0.0, 0.005, &options);
        }
        assert!(system.vertices().is_empty(), "sinking water must be hidden in upward-only mode");
    }

    #[test]
    fn vertical_boost_makes_upwelling_visible_without_touching_physics() {
        let velocity = uniform_field_with_w(0.001);
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 500.0]];

        let plain = FlowDisplayOptions::default();
        let mut a = FlowParticleSystem::new(&seeds, 48);
        a.update_styled(&velocity, &[], &converter, 0.016, 10.0, 0.0, 0.005, &plain);

        let boosted = FlowDisplayOptions { vertical_boost: 50.0, ..Default::default() };
        let mut b = FlowParticleSystem::new(&seeds, 48);
        b.update_styled(&velocity, &[], &converter, 0.016, 10.0, 0.0, 0.005, &boosted);

        let drop_plain = 500.0 - a.particles[0].depth;
        let drop_boosted = 500.0 - b.particles[0].depth;
        assert!(drop_plain > 0.0, "upward w must decrease depth");
        assert!(
            drop_boosted > drop_plain * 5.0,
            "boost must amplify visible rise: plain={drop_plain}, boosted={drop_boosted}"
        );
    }

    #[test]
    fn trail_length_can_be_changed_live() {
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 100.0]];
        let mut system = FlowParticleSystem::new(&seeds, 48);
        for _ in 0..6 {
            system.update(&velocity, &converter, 0.016, 10.0, 0.0);
        }
        assert_eq!(system.particles[0].trail.len(), 7);
        system.set_max_trail_points(4);
        assert_eq!(system.particles[0].trail.len(), 4);
        system.update(&velocity, &converter, 0.016, 10.0, 0.0);
        assert_eq!(system.particles[0].trail.len(), 4, "new points respect the live limit");
    }

    #[test]
    fn origin_color_tracks_seed_depth_not_current_depth() {
        let velocity = uniform_field_with_w(0.001);
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 900.0]];
        let options = FlowDisplayOptions {
            color_mode: FlowColorMode::OriginDepth,
            vertical_boost: 10.0,
            origin_reference_depth_m: 1000.0,
            ..Default::default()
        };
        let mut system = FlowParticleSystem::new(&seeds, 48);
        for _ in 0..3 {
            system.update_styled(&velocity, &[], &converter, 0.016, 10.0, 0.0, 0.005, &options);
        }
        let particle = &system.particles[0];
        assert!(particle.depth < 900.0, "particle must rise");
        // 軌跡の色は「開始点 900 m」で固定され、現在深度では変わらない。
        let expected = crate::flow_display::origin_depth_color(900.0, 1000.0);
        let vertices = system.vertices();
        assert!(!vertices.is_empty());
        for vertex in &vertices {
            assert_eq!(vertex.color, expected);
        }
        let current = crate::flow_display::origin_depth_color(particle.depth, 1000.0);
        assert_ne!(expected, current, "origin color must differ from current-depth color");
    }

    // ----------------------------------------------------------
    // 表示領域（経度帯・緯度帯）のテスト
    // ----------------------------------------------------------

    use crate::flow_display::GeoRegion;

    #[test]
    fn region_respawns_particle_at_origin_when_leaving() {
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 100.0]];
        let region = GeoRegion { lon: (138.0, 138.4), lat: (34.0, 35.0) };
        let mut system = FlowParticleSystem::new(&seeds, 48).with_region(region);

        // 1フレーム目: 138.125 → 138.275（領域内）。
        system.update(&velocity, &converter, 0.016, 10.0, 0.0);
        assert!((system.particles[0].longitude - 138.275).abs() < 1.0e-9);
        assert_eq!(system.particles[0].trail.len(), 2);

        // 2フレーム目: 138.425 は領域外 → 開始点へ再配置・軌跡クリア。
        system.update(&velocity, &converter, 0.016, 10.0, 0.0);
        assert!((system.particles[0].longitude - 138.125).abs() < 1.0e-9, "must respawn at origin");
        assert!(system.particles[0].trail.is_empty(), "no jump line across the region edge");
    }

    #[test]
    fn region_filter_hides_out_of_region_streamlines() {
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        // 領域内の粒子と領域外の粒子。移動は拘束せず、描画だけ絞り込む。
        let seeds = [[138.125_f32, 34.5, 100.0], [138.625_f32, 34.5, 100.0]];
        let options = FlowDisplayOptions {
            region: GeoRegion { lon: (138.0, 138.4), lat: (34.0, 35.0) },
            ..Default::default()
        };
        let mut system = FlowParticleSystem::new(&seeds, 48);
        for _ in 0..3 {
            system.update_styled(&velocity, &[], &converter, 0.016, 10.0, 0.0, 0.005, &options);
        }
        // 粒子0の軌跡: 138.125→138.275→138.425→138.575。
        // 領域内の線分は最初の1本のみ。マーカー（138.575）は領域外で非表示。
        // 粒子1は全程領域外 → 描画なし。
        let vertices = system.vertices();
        assert_eq!(vertices.len(), 2, "only the in-region segment must draw");
        let x_limit = converter.ocean_to_world(138.4, 34.5, 100.0)[0];
        for vertex in &vertices {
            assert!(vertex.position[0] <= x_limit + 1.0e-3, "streamline leaked east of region");
        }
    }

    // ----------------------------------------------------------
    // 表層プランクトン（NPZ モデル由来）の色分け・抽出テスト
    // ----------------------------------------------------------

    #[test]
    fn plankton_mode_colors_streamlines_by_local_concentration() {
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 100.0]];
        let mut system = FlowParticleSystem::new(&seeds, 48);
        // 格子全体に一様な P=0.8 を供給（3×2×2=12 セル）。
        system.set_plankton(&vec![0.8; 12]);
        let options = FlowDisplayOptions {
            color_mode: FlowColorMode::Plankton,
            plankton_reference_mmol: 1.0,
            ..Default::default()
        };
        for _ in 0..3 {
            system.update_styled(&velocity, &[], &converter, 0.016, 10.0, 0.0, 0.005, &options);
        }
        let expected = crate::flow_display::plankton_color(0.8, 1.0);
        let vertices = system.vertices();
        assert!(!vertices.is_empty());
        for vertex in &vertices {
            assert_eq!(vertex.color, expected, "color must follow local P");
        }
    }

    #[test]
    fn plankton_gate_hides_low_concentration_streamlines() {
        let velocity = uniform_eastward_field();
        let converter = test_converter();
        let seeds = [[138.125_f32, 34.5, 100.0]];
        let mut system = FlowParticleSystem::new(&seeds, 48);
        system.set_plankton(&vec![0.2; 12]);
        let options = FlowDisplayOptions {
            color_mode: FlowColorMode::Plankton,
            plankton_gate_mmol: 0.5,
            ..Default::default()
        };
        for _ in 0..3 {
            system.update_styled(&velocity, &[], &converter, 0.016, 10.0, 0.0, 0.005, &options);
        }
        assert!(system.vertices().is_empty(), "below-threshold P must be hidden");
        // 粒子は移動を続けている（表示だけの絞り込み）。
        assert!(system.particles[0].longitude > 138.125);
    }
}
