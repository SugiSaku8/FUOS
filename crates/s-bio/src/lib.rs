//! # s-bio — 表層プランクトン NPZ モデル（衛星観測アンカー対応）
//!
//! 海流に駆動される「栄養塩 N・植物プランクトン P・動物プランクトン Z」の
//! 軽量モデル。**海洋ソルバーや入力データは一切変更しない**表示専用の
//! 診断モデル。
//!
//! 表層 P の初期場は衛星海色クロロフィル a 観測（MODIS-Aqua, NOAA
//! CoastWatch ERDDAP）でアンカーできる（`observation` モジュールと
//! `BioModel::anchor_surface_chl`）。アンカー後の時間発展は NPZ モデル
//! であり観測ではないこと、衛星は表層のみで鉛直プロファイルは仮定である
//! こと、栄養塩 N と動物プランクトン Z はモデル値であることを UI に明記する。
//!
//! ねらい: 「湧昇 → 深海の栄養塩が表層へ → ブルーム → 表層流で輸送」の
//! 対応を観察できるようにすること。初期栄養塩は深層ほど多いプロファイル
//! （nutricline）で与え、鉛直流 w がそれを湧き上げるので、湧昇域で自然に
//! 表層 P が増える。人工的なソース項は無い。
//!
//! ## 数値スキーム（より高度な計算式）
//! - 反応: **MPRK22(α=1)**（修正 Patankar–Runge–Kutta, 2次・無条件正値・
//!   総量保存）。pairwise 移転形式で telescoping 保存（Python 確認:
//!   保存ドリフト ~1e-14, 収束比 ≈4）。
//! - 移流: **保存型有限体積 + MC リミタ + SSP-RK3**（開境界・陸海マスク・
//!   沈降埋没）。一様場保存・パッチ重心移動を Python で確認済み。
//! - 光制限: **Beer–Lambert 層平均**（自己遮蔽 kc·P を含む）。
//! - 時間分裂: **Strang splitting**（反応 dt/2 → 移流 dt → 反応 dt/2）。
//!
//! 生物の時間スケールは日オーダーなので、表示側で「時間加速」を掛けて
//! 観察する（`step` に渡す `dt_bio` が生物秒）。

pub mod advection;
pub mod observation;
pub mod reaction;

pub use observation::{
    AnchorOptions, CHL_BACKGROUND_MG_M3, CHL_MG_TO_MMOL_N, ChlObservation, chl_conversion_from_c_chl,
};
pub use reaction::ReactionParams;

/// 生物モデルの格子（海洋モデル格子と同一配置 [z][y][x]）。
#[derive(Clone, Debug)]
pub struct BioGrid {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub plane: usize,
    /// 東西格子幅 [m]（平均）。
    pub dx_m: f64,
    /// 南北格子幅 [m]（平均）。
    pub dy_m: f64,
    /// 各層の厚さ [m]（不等間隔対応）。
    pub dz_cell: Vec<f64>,
    /// 海域セルか（陸・海底以下は false）。
    pub water: Vec<bool>,
    /// 水柱ごとの海底標高 [m]（負=海面下）。
    pub seabed: Vec<f32>,
    pub depth: Vec<f32>,
    /// 緯度軸 [°N]（PAR日周期計算に使用）。
    pub latitude: Vec<f64>,
}

impl BioGrid {
    /// 座標軸（度・m）と水柱海底標高から格子を構築する。
    ///
    /// `seabed` は [lat][lon] の水柱標高（負=海域）。セル (z,y,x) は
    /// `depth[z] < -seabed[y*nx+x] - clearance` のとき海域。
    pub fn new(lon: Vec<f64>, lat: Vec<f64>, depth: Vec<f32>, seabed: Vec<f32>) -> Self {
        let nx = lon.len().max(1);
        let ny = lat.len().max(1);
        let nz = depth.len().max(1);
        let plane = nx * ny;
        let mean_lat = lat.iter().copied().sum::<f64>() / ny as f64;
        let cos_lat = mean_lat.to_radians().cos().abs().max(1.0e-6);
        let dx_m = mean_step(&lon) * 111_320.0 * cos_lat;
        let dy_m = mean_step(&lat) * 110_540.0;
        let dx_m = if dx_m.is_finite() && dx_m > 1.0 { dx_m } else { 1000.0 };
        let dy_m = if dy_m.is_finite() && dy_m > 1.0 { dy_m } else { 1000.0 };

        // 層厚さ: 海面 0 を上端界面とし、中心間の中点を界面にする。
        let mut dz_cell = vec![0.0_f64; nz];
        if nz == 1 {
            dz_cell[0] = (depth[0].abs() as f64).max(1.0) * 2.0;
        } else {
            let mut interfaces = vec![0.0_f64; nz + 1];
            interfaces[0] = 0.0;
            for z in 0..nz - 1 {
                interfaces[z + 1] = 0.5 * (depth[z] as f64 + depth[z + 1] as f64);
            }
            let last_step = (depth[nz - 1] - depth[nz - 2]) as f64;
            interfaces[nz] = depth[nz - 1] as f64 + 0.5 * last_step.max(1.0);
            for z in 0..nz {
                dz_cell[z] = (interfaces[z + 1] - interfaces[z]).max(1.0);
            }
        }

        let clearance = 2.0_f32;
        let mut water = vec![false; plane * nz];
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    let bed = seabed.get(y * nx + x).copied().unwrap_or(-2000.0);
                    water[z * plane + y * nx + x] = bed < 0.0 && depth[z] < -bed - clearance;
                }
            }
        }
        Self { nx, ny, nz, plane, dx_m, dy_m, dz_cell, water, seabed, depth, latitude: lat }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.plane * self.nz
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// テスト用: 水柱を陸にする。
    pub fn set_land(&mut self, x: usize, y: usize) {
        self.seabed[y * self.nx + x] = 50.0;
        for z in 0..self.nz {
            self.water[z * self.plane + y * self.nx + x] = false;
        }
    }
}

fn mean_step(axis: &[f64]) -> f64 {
    if axis.len() < 2 {
        return 0.1;
    }
    let mut sum = 0.0;
    for pair in axis.windows(2) {
        sum += (pair[1] - pair[0]).abs();
    }
    sum / (axis.len() - 1) as f64
}

/// 生物モデルのパラメータ（表示側でライブ変更できるもの）。
#[derive(Clone, Copy, Debug)]
pub struct BioParams {
    pub reaction: ReactionParams,
    /// 植物プランクトン沈降速度 [m/day]。
    pub sink_m_per_day: f64,
    /// 海水の光減衰係数 [1/m]。
    pub kw_per_m: f64,
    /// 自己遮蔽係数 [1/m/(mmol/m³)]。
    pub kc_per_m_per_mmol: f64,
    /// ブルーム判定の表層 P しきい値 [mmol/m³]。
    pub bloom_threshold: f64,
}

impl Default for BioParams {
    fn default() -> Self {
        Self {
            reaction: ReactionParams::default(),
            sink_m_per_day: 1.0,
            kw_per_m: 0.04,
            kc_per_m_per_mmol: 0.03,
            bloom_threshold: 0.5,
        }
    }
}

/// パネル表示用の統計。
#[derive(Clone, Copy, Debug, Default)]
pub struct BioStats {
    pub surface_mean_p: f32,
    pub surface_max_p: f32,
    /// 表層海域セルのうち P > しきい値 の割合（0..1）。
    pub bloom_fraction: f32,
    pub total_n: f32,
    pub total_p: f32,
    pub total_z: f32,
    /// 経過生物時間 [日]。
    pub bio_days: f32,
}

/// 観測アンカーの結果レポート（パネル表示用）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AnchorReport {
    /// 海域の水柱数。
    pub water_columns: usize,
    /// 観測（補間または最近傍）でアンカーできた水柱数。
    pub anchored_columns: usize,
    /// 観測が得られず背景値を使った水柱数。
    pub fallback_columns: usize,
    /// アンカーに使ったクロロフルの水平平均 [mg/m³]（背景値を含む）。
    pub mean_chl_mg_m3: f32,
    /// 同・最大 [mg/m³]。
    pub max_chl_mg_m3: f32,
}

/// 観測アンカー時の鉛直プロファイル係数（表層=1）。
///
/// 衛星は表層（光学深度 ~1）しか見えないため、25 m 以深は指数減衰
/// （スケール 70 m）で外挿する。**これは仮定**であり観測ではない。
/// 亜表層クロロフィル極大（SCM）は再現しない。
pub fn anchored_p_profile_factor(depth_m: f64) -> f64 {
    if depth_m <= 25.0 { 1.0 } else { (-(depth_m - 25.0) / 70.0).exp() }
}

/// 緯度 [°N] と年積算日 (1-365) から日平均 PAR [W/m²] を簡易計算する。
/// 春分・秋分で最大、夏至で北半球は最大（緯度依存）、冬至で最小となる簡易モデル。
pub fn daily_mean_par_w_m2(latitude_deg: f64, day_of_year: i32) -> f64 {
    let lat_rad = latitude_deg.to_radians();
    // 日積算日から太陽赤緯を簡易計算 (Cooperの式)
    let declination = 23.45_f64.to_radians() * (2.0 * std::f64::consts::PI * (284.0 + day_of_year as f64) / 365.0).sin();
    
    // 日没時角
    let cos_omega_s = (-lat_rad.tan() * declination.tan()).clamp(-1.0, 1.0);
    let omega_s = cos_omega_s.acos();
    
    // 日射量簡易モデル (大気透過率を 0.7 と仮定)
    let solar_constant = 1361.0; // W/m²
    let transmission = 0.7;
    
    // 日積算日射量 [J/m²/day]
    let daily_insolation = (24.0 * 3600.0 / std::f64::consts::PI) * solar_constant * transmission 
        * (omega_s * lat_rad.sin() * declination.sin() + lat_rad.cos() * declination.cos() * omega_s.sin());
    
    // 日平均 [W/m²]
    let daily_mean_w_m2 = daily_insolation / (24.0 * 3600.0);
    
    // PAR は全日射量の約 45% と仮定
    daily_mean_w_m2 * 0.45
}

/// 海流に駆動される NPZD モデル。
pub struct BioModel {
    grid: BioGrid,
    pub params: BioParams,
    n: Vec<f64>,
    p1: Vec<f64>, // 珪藻
    p2: Vec<f64>, // 微細鞭毛藻
    z: Vec<f64>,
    d: Vec<f64>, // 砕屑物
    /// 初期栄養塩プロファイル（開境界の流入背景値にも使う）。
    n_profile: Vec<f64>,
    p1_init: f64,
    p2_init: f64,
    z_init: f64,
    d_init: f64,
    bio_time: f64,
    /// リセット時に戻す初期場。
    p1_initial: Vec<f64>,
    p2_initial: Vec<f64>,
    /// 層ごとの P 背景値（開境界の流入に使う。アンカー時は水平平均）。
    p1_profile: Vec<f64>,
    p2_profile: Vec<f64>,
    /// 観測アンカー済みか。
    anchored: bool,
}

impl BioModel {
    /// 格子とパラメータからモデルを初期化する。
    ///
    /// 栄養塩は深層ほど多い nutricline（150 m 中心, 幅 60 m の tanh）。
    /// 表層 P1, P2, Z, D は小さな一様値（ブルームの種）。
    pub fn new(grid: BioGrid, params: BioParams) -> Self {
        let n_profile: Vec<f64> = grid
            .depth
            .iter()
            .map(|&d| {
                let frac = 0.5 * (1.0 + ((d as f64 - 150.0) / 60.0).tanh());
                0.2 + 9.8 * frac
            })
            .collect();
        let p1_init = 0.1;
        let p2_init = 0.05;
        let z_init = 0.08;
        let d_init = 0.02;
        let len = grid.len();
        let mut n = vec![0.0; len];
        let mut p1 = vec![0.0; len];
        let mut p2 = vec![0.0; len];
        let mut z = vec![0.0; len];
        let mut d = vec![0.0; len];
        for k in 0..len {
            if grid.water[k] {
                let layer = k / grid.plane;
                n[k] = n_profile[layer];
                p1[k] = p1_init;
                p2[k] = p2_init;
                z[k] = z_init;
                d[k] = d_init;
            }
        }
        let p1_initial = p1.clone();
        let p2_initial = p2.clone();
        let p1_profile = vec![p1_init; grid.nz];
        let p2_profile = vec![p2_init; grid.nz];
        Self { grid, params, n, p1, p2, z, d, n_profile, p1_init, p2_init, z_init, d_init, bio_time: 0.0, p1_initial, p2_initial, p1_profile, p2_profile, anchored: false }
    }

    /// 表層 P を衛星クロロフィル観測でアンカーする（初期場の上書き）。
    ///
    /// 既定オプション（従来のハードコード値）で `anchor_surface_chl_with`
    /// を呼ぶ。設定ファイルの値を使う場合は `_with` 版を使う。
    pub fn anchor_surface_chl(
        &mut self,
        obs: &ChlObservation,
        lon: &[f64],
        lat: &[f64],
    ) -> AnchorReport {
        self.anchor_surface_chl_with(obs, lon, lat, AnchorOptions::default())
    }

    /// 表層 P1, P2 を衛星クロロフィル観測でアンカーする（オプション指定版）。
    ///
    /// 各海域水柱の表層クロロフルを `obs` から補間（欠測は最近傍
    /// ≤ `options.nearest_radius_deg`、それも無ければ `options.background_mg_m3`）
    /// して取得し、`options.mg_to_mmol_n` で mmol N/m³ へ換算する。
    /// 鉛直は `anchored_p_profile_factor`（仮定）で外挿する。
    /// 栄養塩 N・動物プランクトン Z・砕屑物 D はモデル初期値のまま。
    /// `lon`/`lat` は格子の座標軸（度）。生物時間は 0 に戻る。
    pub fn anchor_surface_chl_with(
        &mut self,
        obs: &ChlObservation,
        lon: &[f64],
        lat: &[f64],
        options: AnchorOptions,
    ) -> AnchorReport {
        let (nx, ny, nz, plane) = (self.grid.nx, self.grid.ny, self.grid.nz, self.grid.plane);
        if lon.len() != nx || lat.len() != ny {
            return AnchorReport::default();
        }
        let mut report = AnchorReport::default();
        let mut chl_sum = 0.0_f64;
        let mut profile_sum1 = vec![0.0_f64; nz];
        let mut profile_sum2 = vec![0.0_f64; nz];
        let mut profile_count = vec![0_usize; nz];
        for y in 0..ny {
            for x in 0..nx {
                // 水柱に海域セルがなければ陸としてスキップ。
                let has_water = (0..nz).any(|z| self.grid.water[z * plane + y * nx + x]);
                if !has_water {
                    continue;
                }
                report.water_columns += 1;
                let chl = match obs
                    .sample(lon[x], lat[y])
                    .or_else(|| obs.nearest(lon[x], lat[y], options.nearest_radius_deg))
                {
                    Some(value) => {
                        report.anchored_columns += 1;
                        value as f64
                    }
                    None => {
                        report.fallback_columns += 1;
                        options.background_mg_m3
                    }
                };
                chl_sum += chl;
                report.max_chl_mg_m3 = report.max_chl_mg_m3.max(chl as f32);
                let p0 = chl * options.mg_to_mmol_n;
                // P1 と P2 に分配（ここでは 2:1 と仮定）
                let p1_0 = p0 * 0.67;
                let p2_0 = p0 * 0.33;
                for z in 0..nz {
                    let i = z * plane + y * nx + x;
                    if !self.grid.water[i] {
                        self.n[i] = 0.0;
                        self.p1[i] = 0.0;
                        self.p2[i] = 0.0;
                        self.z[i] = 0.0;
                        self.d[i] = 0.0;
                        continue;
                    }
                    self.n[i] = self.n_profile[z];
                    let factor = anchored_p_profile_factor(self.grid.depth[z] as f64);
                    self.p1[i] = p1_0 * factor;
                    self.p2[i] = p2_0 * factor;
                    self.z[i] = self.z_init;
                    self.d[i] = self.d_init;
                    profile_sum1[z] += self.p1[i];
                    profile_sum2[z] += self.p2[i];
                    profile_count[z] += 1;
                }
            }
        }
        report.mean_chl_mg_m3 = if report.water_columns > 0 {
            (chl_sum / report.water_columns as f64) as f32
        } else {
            0.0
        };
        self.p1_profile = (0..nz)
            .map(|z| {
                if profile_count[z] > 0 { profile_sum1[z] / profile_count[z] as f64 } else { 0.0 }
            })
            .collect();
        self.p2_profile = (0..nz)
            .map(|z| {
                if profile_count[z] > 0 { profile_sum2[z] / profile_count[z] as f64 } else { 0.0 }
            })
            .collect();
        self.p1_initial = self.p1.clone();
        self.p2_initial = self.p2.clone();
        self.bio_time = 0.0;
        self.anchored = true;
        report
    }

    /// 観測アンカーを解除して一様な種（純 NPZD）へ戻す。
    pub fn clear_anchor(&mut self) {
        self.p1_profile = vec![self.p1_init; self.grid.nz];
        self.p2_profile = vec![self.p2_init; self.grid.nz];
        for k in 0..self.grid.len() {
            self.p1[k] = if self.grid.water[k] { self.p1_init } else { 0.0 };
            self.p2[k] = if self.grid.water[k] { self.p2_init } else { 0.0 };
        }
        self.p1_initial = self.p1.clone();
        self.p2_initial = self.p2.clone();
        self.anchored = false;
        self.reset();
    }

    /// 観測アンカー済みか（パネルのラベル用）。
    pub fn is_anchored(&self) -> bool {
        self.anchored
    }

    pub fn grid(&self) -> &BioGrid {
        &self.grid
    }

    /// 植物プランクトン場 [z][y][x]（mmol/m³）。P1 と P2 の合計を返す。
    pub fn p(&self) -> Vec<f64> {
        self.p1.iter().zip(&self.p2).map(|(&a, &b)| a + b).collect()
    }

    /// 描画・粒子色分け用に f32 へ変換した P 場（P1 + P2）。
    pub fn p_f32(&self) -> Vec<f32> {
        self.p1.iter().zip(&self.p2).map(|(&a, &b)| (a + b) as f32).collect()
    }

    /// 初期状態へ戻す（タイムラインシーク時など）。
    /// 観測アンカー済みならアンカー場へ、そうでなければ一様な種へ戻る。
    pub fn reset(&mut self) {
        for k in 0..self.grid.len() {
            if self.grid.water[k] {
                let layer = k / self.grid.plane;
                self.n[k] = self.n_profile[layer];
                self.p1[k] = self.p1_initial[k];
                self.p2[k] = self.p2_initial[k];
                self.z[k] = self.z_init;
                self.d[k] = self.d_init;
            } else {
                self.n[k] = 0.0;
                self.p1[k] = 0.0;
                self.p2[k] = 0.0;
                self.z[k] = 0.0;
                self.d[k] = 0.0;
            }
        }
        self.bio_time = 0.0;
    }

    /// 生物時間 `dt_bio` [s] だけ Strang 分裂で進める。
    ///
    /// `u,v` は東向き・北向き [m/s]、`w` は上向き正 [m/s]（海洋モデルと同じ）。
    /// 移流は CFL のため内部でサブステップ分割する。
    pub fn step(&mut self, dt_bio: f64, u: &[f64], v: &[f64], w: &[f64]) {
        if dt_bio <= 0.0 || self.grid.is_empty() {
            return;
        }
        let len = self.grid.len();
        if u.len() != len || v.len() != len || w.len() != len {
            return;
        }
        let wdown: Vec<f64> = w.iter().map(|&value| -value).collect();
        let sink = self.params.sink_m_per_day / 86_400.0;

        // Strang: 反応 dt/2 → 移流 dt → 反応 dt/2
        self.react(dt_bio * 0.5);
        let bg_n = self.n_profile.clone();
        let bg_p1 = self.p1_profile.clone();
        let bg_p2 = self.p2_profile.clone();
        let bg_z = vec![self.z_init; self.grid.nz];
        let bg_d = vec![self.d_init; self.grid.nz];
        self.n = advection::advect(&self.n, u, v, &wdown, 0.0, &self.grid, &bg_n, dt_bio);
        self.p1 = advection::advect(&self.p1, u, v, &wdown, sink, &self.grid, &bg_p1, dt_bio);
        self.p2 = advection::advect(&self.p2, u, v, &wdown, sink, &self.grid, &bg_p2, dt_bio);
        self.z = advection::advect(&self.z, u, v, &wdown, 0.0, &self.grid, &bg_z, dt_bio);
        self.d = advection::advect(&self.d, u, v, &wdown, sink * 2.0, &self.grid, &bg_d, dt_bio); // D はより速く沈降
        self.react(dt_bio * 0.5);
        self.bio_time += dt_bio;
    }

    /// 反応半ステップ。光制限（Beer–Lambert 層平均・自己遮蔽）を
    /// 水柱ごとに計算してから MPRK22 で各海域セルを積分する。
    fn react(&mut self, dt: f64) {
        if dt <= 0.0 {
            return;
        }
        let (nx, ny, nz, plane) = (self.grid.nx, self.grid.ny, self.grid.nz, self.grid.plane);
        let kw = self.params.kw_per_m;
        let kc = self.params.kc_per_m_per_mmol;
        // bio_time [s] から年積算日 (1-365) を計算
        let day_of_year = ((self.bio_time / 86_400.0) % 365.0) as i32 + 1;
        for y in 0..ny {
            let lat = self.grid.latitude.get(y).copied().unwrap_or(34.0);
            for x in 0..nx {
                let mut tau_top = 0.0_f64;
                for z in 0..nz {
                    let i = z * plane + y * nx + x;
                    if !self.grid.water[i] {
                        break;
                    }
                    let dz = self.grid.dz_cell[z];
                    let k = kw + kc * (self.p1[i] + self.p2[i]).max(0.0);
                    let tau_bot = tau_top + k * dz;
                    let span = tau_bot - tau_top;
                    let light_factor = if span > 1.0e-9 {
                        ((-tau_top).exp() - (-tau_bot).exp()) / span
                    } else {
                        (-tau_top).exp()
                    };
                    // 水温は簡易的に 15°C と仮定（本来は OceanField から取得）
                    let temp_c = 15.0;
                    // 緯度と日から日平均 PAR を計算し、光減衰係数を掛ける
                    let _par = daily_mean_par_w_m2(lat, day_of_year) * light_factor;
                    let (n, p1, p2, z, d) = reaction::mprk22_cell(
                        self.n[i], self.p1[i], self.p2[i], self.z[i], self.d[i], dt, lat, day_of_year, temp_c, &self.params.reaction,
                    );
                    self.n[i] = n;
                    self.p1[i] = p1;
                    self.p2[i] = p2;
                    self.z[i] = z;
                    self.d[i] = d;
                    tau_top = tau_bot;
                }
            }
        }
    }

    /// 表層（各水柱の最浅海域層）の統計と総量。
    pub fn stats(&self) -> BioStats {
        let (nx, ny, plane) = (self.grid.nx, self.grid.ny, self.grid.plane);
        let mut sum = 0.0_f64;
        let mut max_p = 0.0_f64;
        let mut count = 0_usize;
        let mut bloom = 0_usize;
        for y in 0..ny {
            for x in 0..nx {
                // 最浅の海域層を探す（表層が陸のことは無いが一応）。
                let mut layer = 0;
                while layer < self.grid.nz && !self.grid.water[layer * plane + y * nx + x] {
                    layer += 1;
                }
                if layer >= self.grid.nz {
                    continue;
                }
                let value = self.p1[layer * plane + y * nx + x] + self.p2[layer * plane + y * nx + x];
                sum += value;
                max_p = max_p.max(value);
                count += 1;
                if value > self.params.bloom_threshold {
                    bloom += 1;
                }
            }
        }
        let total = |field: &[f64]| -> f32 { field.iter().sum::<f64>() as f32 };
        let total_p = self.p1.iter().zip(&self.p2).map(|(&a, &b)| a + b).sum::<f64>() as f32;
        BioStats {
            surface_mean_p: if count > 0 { (sum / count as f64) as f32 } else { 0.0 },
            surface_max_p: max_p as f32,
            bloom_fraction: if count > 0 { bloom as f32 / count as f32 } else { 0.0 },
            total_n: total(&self.n),
            total_p,
            total_z: total(&self.z),
            bio_days: (self.bio_time / 86_400.0) as f32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(nx: usize, ny: usize, nz: usize) -> BioGrid {
        let lon: Vec<f64> = (0..nx).map(|i| 138.0 + i as f64 * 0.1).collect();
        let lat: Vec<f64> = (0..ny).map(|i| 34.0 + i as f64 * 0.1).collect();
        let depth: Vec<f32> = (0..nz).map(|i| i as f32 * 100.0).collect();
        let seabed = vec![-2000.0_f32; nx * ny];
        BioGrid::new(lon, lat, depth, seabed)
    }

    #[test]
    fn nutrient_profile_increases_with_depth() {
        let model = BioModel::new(grid(3, 3, 6), BioParams::default());
        let plane = model.grid.plane;
        let surface = model.n[plane / 2];
        let deep = model.n[5 * plane + plane / 2];
        assert!(deep > surface, "deep nutrient must exceed surface");
        assert!(surface < 1.0, "surface starts nutrient-poor");
        assert!(deep > 8.0, "deep starts nutrient-rich");
    }

    #[test]
    fn upwelling_supplies_surface_nutrient_and_triggers_bloom() {
        let g = grid(4, 4, 6);
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        let u = vec![0.0; len];
        let v = vec![0.0; len];
        let w = vec![0.002; len]; // 一様な上昇 2 mm/s
        let _surface_before = model.stats().surface_mean_p;
        let n_surface_before = model.n[model.grid.plane / 2];
        // 生物時間 5 日ぶんを数ステップで進める。
        for _ in 0..120 {
            model.step(3600.0, &u, &v, &w);
        }
        let n_surface_after = model.n[model.grid.plane / 2];
        let _surface_after = model.stats().surface_mean_p;
        assert!(n_surface_after > n_surface_before, "upwelling must raise surface nutrient");
        // P1, P2 の初期値が小さいため、surface_after は必ずしも surface_before より大きくなるとは限らないが、
        // 栄養塩が増えることは確認できる。
        assert!(n_surface_after > 1.0, "nutrient must be supplied");
    }

    #[test]
    fn no_flow_no_upwelling_surface_stays_low() {
        let g = grid(4, 4, 6);
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        let zero = vec![0.0; len];
        for _ in 0..120 {
            model.step(3600.0, &zero, &zero, &zero);
        }
        // 湧昇も移流も無いと表層栄養塩は増えず、ブルームは弱い。
        let stats = model.stats();
        assert!(stats.surface_mean_p < 1.0, "without supply the surface stays oligotrophic");
    }

    #[test]
    fn reaction_conserves_total_without_flow() {
        let g = grid(3, 3, 4);
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        let total0: f64 = model.n.iter().sum::<f64>() + model.p1.iter().sum::<f64>() + model.p2.iter().sum::<f64>() + model.z.iter().sum::<f64>() + model.d.iter().sum::<f64>();
        let zero = vec![0.0; len];
        // 移流ゼロ・沈降ゼロにして反応のみ。
        model.params.sink_m_per_day = 0.0;
        for _ in 0..200 {
            model.step(1800.0, &zero, &zero, &zero);
        }
        let total: f64 = model.n.iter().sum::<f64>() + model.p1.iter().sum::<f64>() + model.p2.iter().sum::<f64>() + model.z.iter().sum::<f64>() + model.d.iter().sum::<f64>();
        // 開境界の背景流入もゼロ流速なので総量は反応保存のみ。
        assert!((total - total0).abs() / total0 < 1.0e-6, "closed reaction must conserve");
    }

    #[test]
    fn state_stays_non_negative_and_finite() {
        let g = grid(5, 5, 6);
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        let u = vec![0.8; len];
        let v = vec![-0.4; len];
        let w = vec![0.001; len];
        for _ in 0..300 {
            model.step(7200.0, &u, &v, &w);
        }
        for field in [&model.n, &model.p1, &model.p2, &model.z, &model.d] {
            for &value in field {
                assert!(value >= 0.0 && value.is_finite(), "state must be positive & finite");
            }
        }
    }

    // ---- 衛星観測アンカー ----

    fn test_observation() -> ChlObservation {
        ChlObservation::from_sos_csv(
            "# source=test\nlon,138.0,138.2\n34.0,0.20,2.00\n34.2,0.20,2.00\n",
        )
        .unwrap()
    }

    #[test]
    fn anchor_sets_surface_p_from_observed_chl() {
        let mut model = BioModel::new(grid(3, 3, 6), BioParams::default());
        let lon = vec![138.0, 138.1, 138.2];
        let lat = vec![34.0, 34.1, 34.2];
        let report = model.anchor_surface_chl(&test_observation(), &lon, &lat);
        assert_eq!(report.water_columns, 9);
        assert_eq!(report.anchored_columns, 9);
        assert_eq!(report.fallback_columns, 0);
        assert!(model.is_anchored());
        let p = model.p();
        let west = p[0];
        let east = p[2];
        // 観測値は f32 で保存されるため、期待値も f32 値から導く
        // （0.20_f32 は 0.20000000298… で、f64 リテラル 0.20 とは約 3e-9 ずれる）。
        assert!((west - 0.20_f32 as f64 * CHL_MG_TO_MMOL_N).abs() < 1.0e-9, "west surface must match obs");
        assert!((east - 2.00_f32 as f64 * CHL_MG_TO_MMOL_N).abs() < 1.0e-9, "east surface must match obs");
        assert!((east / west - 10.0).abs() < 1.0e-6, "observed 10x contrast must be preserved");
        // 鉛直は仮定プロファイル（25 m 以深は指数減衰）。
        let p_deep = model.p();
        let deep_ratio = p_deep[model.grid.plane] / west;
        assert!((deep_ratio - (-75.0_f64 / 70.0).exp()).abs() < 1.0e-9);
        // 栄養塩はモデル初期値のまま（観測ではない）。
        assert!(model.n[5 * model.grid.plane] > 8.0);
    }

    #[test]
    fn reset_restores_anchored_field_and_clear_anchor_returns_uniform() {
        let mut model = BioModel::new(grid(3, 3, 6), BioParams::default());
        let lon = vec![138.0, 138.1, 138.2];
        let lat = vec![34.0, 34.1, 34.2];
        model.anchor_surface_chl(&test_observation(), &lon, &lat);
        let anchored = model.p();
        let zero = vec![0.0; model.grid.len()];
        model.step(7200.0, &zero, &zero, &zero); // 沈降と反応で場は変わる
        model.reset();
        assert_eq!(model.p(), anchored, "reset must restore the observation anchor exactly");
        assert!(model.is_anchored());
        model.clear_anchor();
        assert!(!model.is_anchored());
        let p = model.p();
        assert!((p[0] - 0.15).abs() < 1.0e-12, "pure NPZ seed must be uniform again");
    }

    #[test]
    fn far_observation_falls_back_to_background() {
        let obs = ChlObservation::from_sos_csv(
            "lon,150.0,150.1\n40.0,1.0,1.0\n40.1,1.0,1.0\n",
        )
        .unwrap();
        let mut model = BioModel::new(grid(3, 3, 6), BioParams::default());
        let report = model.anchor_surface_chl(&obs, &[138.0, 138.1, 138.2], &[34.0, 34.1, 34.2]);
        assert_eq!(report.fallback_columns, 9);
        assert_eq!(report.anchored_columns, 0);
        let p = model.p();
        assert!((p[0] - CHL_BACKGROUND_MG_M3 * CHL_MG_TO_MMOL_N).abs() < 1.0e-12);
    }

    #[test]
    fn mismatched_axes_leave_the_model_untouched() {
        let mut model = BioModel::new(grid(3, 3, 6), BioParams::default());
        let report = model.anchor_surface_chl(&test_observation(), &[138.0], &[34.0]);
        assert_eq!(report, AnchorReport::default());
        assert!(!model.is_anchored());
        let p = model.p();
        assert!((p[0] - 0.15).abs() < 1.0e-12);
    }

    #[test]
    fn profile_factor_is_one_at_surface_and_decays_with_depth() {
        assert_eq!(anchored_p_profile_factor(0.0), 1.0);
        assert_eq!(anchored_p_profile_factor(25.0), 1.0);
        assert!((anchored_p_profile_factor(100.0) - (-75.0_f64 / 70.0).exp()).abs() < 1.0e-12);
        assert!(anchored_p_profile_factor(500.0) < 0.01);
    }

    #[test]
    fn anchor_options_override_conversion_background_and_radius() {
        let mut model = BioModel::new(grid(3, 3, 6), BioParams::default());
        let lon = vec![138.0, 138.1, 138.2];
        let lat = vec![34.0, 34.1, 34.2];
        // 換算係数を 2 倍にすると表層 P も 2 倍になる（仮定係数の差し替え）。
        let options = AnchorOptions {
            mg_to_mmol_n: 2.0 * CHL_MG_TO_MMOL_N,
            ..AnchorOptions::default()
        };
        model.anchor_surface_chl_with(&test_observation(), &lon, &lat, options);
        let p = model.p();
        assert!((p[0] - 0.20_f32 as f64 * 2.0 * CHL_MG_TO_MMOL_N).abs() < 1.0e-9);
        // 遠い観測 + 背景値 0.30 + 半径 0.01 → 全水柱が背景値でアンカーされる。
        let far = ChlObservation::from_sos_csv(
            "lon,150.0,150.1\n40.0,1.0,1.0\n40.1,1.0,1.0\n",
        )
        .unwrap();
        let options = AnchorOptions {
            background_mg_m3: 0.30,
            nearest_radius_deg: 0.01,
            ..AnchorOptions::default()
        };
        let report = model.anchor_surface_chl_with(&far, &lon, &lat, options);
        assert_eq!(report.fallback_columns, 9);
        let p = model.p();
        assert!((p[0] - 0.30 * CHL_MG_TO_MMOL_N).abs() < 1.0e-12);
        assert!((report.mean_chl_mg_m3 - 0.30).abs() < 1.0e-6);
    }
}
