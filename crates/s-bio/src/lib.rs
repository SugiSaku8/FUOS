//! # s-bio — 表層プランクトン NPZD + Si モデル（衛星観測アンカー対応）
//!
//! 海流に駆動される「栄養塩 N・珪藻 P1・微細鞭毛藻 P2・動物 Z・砕屑物 D
//! ＋ケイ酸 Si（溶存 Si・珪藻殻 P1si・生物源シリカ BSi）」の軽量モデル。
//! **海洋ソルバーや入力データは一切変更しない**表示専用の診断モデル。
//!
//! 表層 P の初期場は衛星海色クロロフィル a 観測（MODIS-Aqua, NOAA
//! CoastWatch ERDDAP）でアンカーできる（`observation` モジュールと
//! `BioModel::anchor_surface_chl`）。アンカー後の時間発展はモデル値
//! であり観測ではないこと、栄養塩 N・Si・動物 Z はモデル値であることを
//! UI に明記する。
//!
//! ## 環境駆動（実データに忠実）
//! - **水温・塩分**: `step_with_env` でソルバーの実 T/S 場をセルごとに
//!   受け取る。Q10=2 の温度依存成長、塩分耐性（珪藻=海洋性・鞭毛藻=広塩性）、
//!   淡水プルームの濁度による光減衰に使う。
//! - **光**: 太陽幾何（緯度・年積算日・地方時）から海面 PAR を計算し、
//!   Beer–Lambert 層平均（海水 kw + 自己遮蔽 kc·P + プルーム濁度）で
//!   各層へ減衰。**有光層でのみブルームが立つ**。夜は成長ゼロ（日周期）。
//! - **季節**: `set_start_epoch` で HYCOM 快照の日付から開始。生物時間の
//!   経過とともに季節・時刻が進む。
//! - **光順応**: 経験光の指数移動平均（τ≈2日）に実効 I_opt が追従
//!   （群ごとの範囲にクランプ）。弱光に順応した群が亜表層で有利になる。
//! - **河川栄養塩**: `apply_river_nutrients` で河口セルの N・Si を河川
//!   濃度へ混合（海洋エンジンの河口交換率 f = Q·dt/V_est と同じ
//!   パラメタリゼーション）。河口の施肥 → プルーム縁でブルーム。
//!
//! ## 数値スキーム
//! - 反応: **MPRK22(α=1)**（修正 Patankar–Runge–Kutta, 2次・無条件正値）。
//!   N 循環と Si 循環が**独立に機械精度で保存**。
//! - 移流: **保存型有限体積 + MC リミタ + SSP-RK3**（開境界・陸海マスク・
//!   沈降埋没）。群ごとの沈降速度（珪藻 1 / 鞭毛藻 0.2 / 砕屑物 5 m/日）。
//! - **海底再鉱化（3次元の栄養塩循環）**: 沈降で海底に届いた有機物
//!   （P1/P2/D）と珪酸殻（P1si/BSi）を堆積物フラッフ層にため、
//!   温度依存の一次反応で底層セルの N・Si へ戻す。一部だけが
//!   恒久埋没（深部堆積物）。浅い駿河湾でも「表層生産 → 沈降 →
//!   海底再生 → 湧昇で再供給」のループが閉じる（`BioParams::benthic_return`）。
//! - 時間分裂: **Strang splitting**（反応 dt/2 → 移流 dt → 反応 dt/2）。
//!
//! ## 3次元診断
//! - `layer_profile`: 層ごとの水平平均 P/P1/P2/Z/D/N/Si（鉛直プロファイル）。
//! - `BioStats::dcm_depth_m`: 亜表層クロロフィル極大（SCM）の深さ。
//! - `BioStats::euphotic_depth_m`: 有光層深度（海面 PAR の 1%・中央水柱）。
//!
//! 生物の時間スケールは日オーダーなので、表示側で「時間加速」を掛けて
//! 観察する（`step` に渡す `dt_bio` が生物秒）。

pub mod advection;
pub mod observation;
pub mod reaction;

pub use observation::{
    AnchorOptions, CHL_BACKGROUND_MG_M3, CHL_MG_TO_MMOL_N, ChlObservation, chl_conversion_from_c_chl,
};
pub use reaction::{CellEnv, ReactionParams, haldane_light_factor, salinity_factor};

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
    /// 緯度軸 [°N]（PAR 計算に使用）。
    pub latitude: Vec<f64>,
    /// 経度軸 [°E]（地方時・河口マッピングに使用）。
    pub longitude: Vec<f64>,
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
        Self { nx, ny, nz, plane, dx_m, dy_m, dz_cell, water, seabed, depth, latitude: lat, longitude: lon }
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

    /// 水柱ごとの最深海海域セル index（陸水柱は None）。
    /// 海底再鉱化（沈降埋没の底層への還元）で使う。
    pub fn bottom_cells(&self) -> Vec<Option<usize>> {
        let mut out = vec![None; self.plane];
        for col in 0..self.plane {
            for z in (0..self.nz).rev() {
                let i = z * self.plane + col;
                if self.water[i] {
                    out[col] = Some(i);
                    break;
                }
            }
        }
        out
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
    /// 珪藻の沈降速度 [m/day]（大型細胞は沈みやすい）。
    pub sink_m_per_day: f64,
    /// 微細鞭毛藻の沈降速度 [m/day]（遊泳性・ほぼ中性）。
    pub sink_p2_m_per_day: f64,
    /// 砕屑物・生物源シリカの沈降速度 [m/day]（海洋雪・凝集で速い）。
    pub sink_d_m_per_day: f64,
    /// 海水の光減衰係数 [1/m]。
    pub kw_per_m: f64,
    /// 自己遮蔽係数 [1/m/(mmol/m³)]。
    pub kc_per_m_per_mmol: f64,
    /// 淡水プルーム濁度の減衰係数 [1/m]（淡水率 100% のとき）。
    /// 河川懸濁土砂の代理（塩分から推定・大井川など濁度の高い河川向け）。
    pub turbidity_k_per_m: f64,
    /// 濁度計算の基準塩分 [PSU]（外洋の代表値）。
    pub turbidity_ref_psu: f64,
    /// 雲量（0..1・海面 PAR の減光に使用・仮定）。
    pub cloud_fraction: f64,
    /// 光順応の時定数 [日]（経験光 EMA → 実効 I_opt）。
    pub acclimation_tau_days: f64,
    /// 海底再鉱化率 [/日]（堆積物フラッフ層の有機 N が底層へ戻る速率・温度依存）。
    /// 堆積物表層の微生物分解は水柱より速い（仮定）。
    pub benthic_remin_per_day: f64,
    /// 海底の蛋白石溶解率 [/日]（堆積物 Si が底層へ戻る速率・温度依存）。
    pub benthic_diss_per_day: f64,
    /// 堆積物の恒久埋没率 [/日]（フラッフ層から深部堆積物へ抜ける速率）。
    pub benthic_bury_per_day: f64,
    /// 海底再鉱化（沈降埋没の底層への N・Si 還元）を有効にする。
    /// false で還元なし（堆積物は埋没のみ・比較/テスト用）。
    pub benthic_return: bool,
    /// 淡水プルームの濁度減衰を有効にする。
    pub plume_turbidity: bool,
    /// PAR の日周期（地方時）を有効にする。false なら日平均 PAR。
    pub diurnal_light: bool,
    /// 光順応（実効 I_opt の追従）を有効にする。
    pub photoacclimation: bool,
    /// ブルーム判定の表層 P しきい値 [mmol/m³]。
    pub bloom_threshold: f64,
}

impl Default for BioParams {
    fn default() -> Self {
        Self {
            reaction: ReactionParams::default(),
            sink_m_per_day: 1.0,
            sink_p2_m_per_day: 0.2,
            sink_d_m_per_day: 5.0,
            kw_per_m: 0.05,
            kc_per_m_per_mmol: 0.03,
            turbidity_k_per_m: 0.35,
            turbidity_ref_psu: 34.5,
            cloud_fraction: 0.3,
            acclimation_tau_days: 2.0,
            benthic_remin_per_day: 0.3,
            benthic_diss_per_day: 0.08,
            benthic_bury_per_day: 0.02,
            benthic_return: true,
            plume_turbidity: true,
            diurnal_light: true,
            photoacclimation: true,
            bloom_threshold: 0.5,
        }
    }
}

/// 層ごとの水平平均（鉛直プロファイル診断用・表示専用）。
///
/// 3次元の NPZD+Si 場を「どの深さに何がどれだけあるか」の
/// プロファイルに畳んだもの。プランクトン極大（DCM）・砕屑物の
/// 沈降・深層栄養塩の蓄積をパネルのチャートで見るために使う。
#[derive(Clone, Copy, Debug, Default)]
pub struct BioLayerStat {
    pub depth_m: f32,
    /// 植物プランクトン P1+P2 [mmol N/m³]。
    pub mean_p: f32,
    pub mean_p1: f32,
    pub mean_p2: f32,
    pub mean_z: f32,
    /// 砕屑物 D [mmol N/m³]。
    pub mean_d: f32,
    /// 溶存栄養塩 N [mmol N/m³]。
    pub mean_n: f32,
    /// 溶存ケイ酸 Si [mmol Si/m³]。
    pub mean_si: f32,
    pub water_cells: usize,
}

/// パネル表示用の統計。
#[derive(Clone, Copy, Debug, Default)]
pub struct BioStats {
    pub surface_mean_p: f32,
    pub surface_max_p: f32,
    /// 表層海域セルのうち P > しきい値 の割合（0..1）。
    pub bloom_fraction: f32,
    /// 表層 P に占める珪藻の割合（0..1）。
    pub surface_diatom_fraction: f32,
    /// 表層の平均溶存ケイ酸 [mmol Si/m³]。
    pub surface_mean_si: f32,
    /// N 循環の総在庫 [kmol]（濃度×セル体積の和。開境界・沈降埋没・
    /// 河川施肥で増減する。反応項のみでは保存）。
    pub total_n: f32,
    /// 植物プランクトン総在庫 [kmol N]（P1+P2）。
    pub total_p: f32,
    /// 動物プランクトン総在庫 [kmol N]。
    pub total_z: f32,
    /// 砕屑物総在庫 [kmol N]。
    pub total_d: f32,
    /// Si 循環の総在庫 [kmol Si]（Si + P1si + BSi）。
    pub total_si: f32,
    /// 経過生物時間 [日]。
    pub bio_days: f32,
    /// 現在の生物エポック（開始エポック + 生物時間）[s]。
    /// パネルの日付表示用。
    pub bio_epoch: f64,
    /// 現在の海面 PAR [W/m²]（格子中央・雲量込み・表示診断用）。
    pub surface_par_w_m2: f32,
    /// 格子中央で太陽が上っているか（PAR 日周期の診断）。
    pub is_daytime: bool,
    /// 亜表層クロロフィル極大（DCM）の深さ [m]。
    /// 層平均 P が最大の層の深さ。0 = 表層が最大。
    pub dcm_depth_m: f32,
    /// 有光層深度 [m]（中央水柱で PAR が海面の 1% になる深さ・夜は 0）。
    pub euphotic_depth_m: f32,
    /// 恒久堆積物埋没 N の累計 [kmol]（海底再鉱化で戻らなかった分）。
    pub buried_n_kmol: f32,
    /// 恒久堆積物埋没 Si の累計 [kmol]。
    pub buried_si_kmol: f32,
    /// 堆積物フラッフ層の有機 N 現存量 [kmol]（再鉱化待ち）。
    pub sediment_n_kmol: f32,
    /// 堆積物フラッフ層の生物源 Si 現存量 [kmol]。
    pub sediment_si_kmol: f32,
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

/// 河川からの栄養塩ソース（河口セルへの N・Si 混合）。
///
/// 海洋エンジンと同じ河口交換率 f = Q·dt/V_est（0.25 でキャップ）で
/// 河口セルの N・Si を河川濃度へ緩和する。濃度は平年値の仮定で、
/// 設定ファイル（simulation.rivers[].nitrate/silicate_mmol_m3）由来。
#[derive(Clone, Debug)]
pub struct RiverNutrientSource {
    /// 注入先セル index（[z][y][x]・海域セルのみ）。
    pub cells: Vec<usize>,
    /// 1セルあたりの流量 [m³/s]。
    pub flow_per_cell_m3_s: f64,
    /// 河川の硝酸塩濃度 [mmol N/m³]。
    pub nitrate_mmol_m3: f64,
    /// 河川の溶存ケイ酸濃度 [mmol Si/m³]。
    pub silicate_mmol_m3: f64,
    /// サブグリッド河口湾の体積 [m³]（エンジンの estuary_volume と同義）。
    pub estuary_volume_m3: f64,
}

/// 観測アンカー時の鉛直プロファイル係数（表層=1）。
///
/// 衛星は表層（光学深度 ~1）しか見えないため、25 m 以深は指数減衰
/// （スケール 70 m）で外挿する。**これは仮定**であり観測ではない。
/// 亜表層クロロフィル極大（SCM）は再現しない。
pub fn anchored_p_profile_factor(depth_m: f64) -> f64 {
    if depth_m <= 25.0 { 1.0 } else { (-(depth_m - 25.0) / 70.0).exp() }
}

/// 緯度 [°N] と年積算日 (1-366) から日平均 PAR [W/m²] を計算する。
///
/// 太陽赤緯（Cooper 式）+ 日没時角による標準的な日積算日射の式。
/// 大気透過率 0.7、PAR は短波放射の 45%（いずれも仮定）。
pub fn daily_mean_par_w_m2(latitude_deg: f64, day_of_year: i32) -> f64 {
    let lat_rad = latitude_deg.to_radians();
    let declination = 23.45_f64.to_radians()
        * (2.0 * std::f64::consts::PI * (284.0 + day_of_year as f64) / 365.0).sin();
    let cos_omega_s = (-lat_rad.tan() * declination.tan()).clamp(-1.0, 1.0);
    let omega_s = cos_omega_s.acos();
    let solar_constant = 1361.0; // W/m²
    let transmission = 0.7;
    let daily_mean_w_m2 = solar_constant * transmission / std::f64::consts::PI
        * (omega_s * lat_rad.sin() * declination.sin()
            + lat_rad.cos() * declination.cos() * omega_s.sin());
    daily_mean_w_m2.max(0.0) * 0.45
}

/// 緯度・年積算日・地方太陽時 (0-24) から瞬間海面 PAR [W/m²] を計算する。
///
/// 太陽天頂角の余弦（太陽幾何）× 大気透過 0.7^(エアマス) × PAR 45%。
/// 夜（cosθ ≤ 0）は 0。雲量による減光は呼び出し側で掛ける。
pub fn surface_par_w_m2(latitude_deg: f64, day_of_year: i32, local_hour: f64) -> f64 {
    let lat_rad = latitude_deg.to_radians();
    let declination = 23.45_f64.to_radians()
        * (2.0 * std::f64::consts::PI * (284.0 + day_of_year as f64) / 365.0).sin();
    let hour_angle = 2.0 * std::f64::consts::PI * (local_hour - 12.0) / 24.0;
    let cos_zenith = lat_rad.sin() * declination.sin()
        + lat_rad.cos() * declination.cos() * hour_angle.cos();
    if cos_zenith <= 0.0 {
        return 0.0;
    }
    // エアマス近似 1/cosθ（低高度でキャップ）。
    let air_mass = (1.0 / cos_zenith).min(10.0);
    1361.0 * 0.45 * 0.7_f64.powf(air_mass) * cos_zenith
}

/// Unix エポック秒 → グレゴリオ暦 (年, 月, 日, UTC 時 0-24)。
/// civil-from-days（Howard Hinnant のアルゴリズム）。
pub fn civil_from_epoch(epoch_seconds: f64) -> (i64, u64, u64, f64) {
    let days = (epoch_seconds / 86_400.0).floor() as i64;
    let hour = (epoch_seconds / 3600.0).rem_euclid(24.0);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u64;
    let y = if m <= 2 { y + 1 } else { y };
    let d = doy - (153 * mp + 2) / 5 + 1;
    (y, m, d, hour)
}

/// Unix エポック秒 → (年積算日 1-366, UTC 時 0-24)。
pub fn calendar_from_epoch(epoch_seconds: f64) -> (i32, f64) {
    let (y, m, d, hour) = civil_from_epoch(epoch_seconds);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let month_days: [u64; 12] = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut day_of_year = d;
    for md in month_days.iter().take((m - 1) as usize) {
        day_of_year += md;
    }
    (day_of_year as i32, hour)
}

/// Unix エポック秒 → "YYYY-MM-DD HH:MM"（タイムゾーンは呼び出し側で付記）。
/// パネルの時計表示用。JST 表示は epoch + 9·3600 を渡す。
pub fn date_string_from_epoch(epoch_seconds: f64) -> String {
    let (y, m, d, hour) = civil_from_epoch(epoch_seconds);
    let hh = hour.floor() as u32;
    let mm = ((hour - hh as f64) * 60.0).floor() as u32;
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

/// 既定の開始エポック（2000-07-01T03:00Z ≈ 東経138°の地方時正午・夏）。
/// テストや日付情報がない場合の決定的な既定値。
const DEFAULT_START_EPOCH: f64 = 962_420_400.0;

/// 海流に駆動される NPZD + Si モデル。
pub struct BioModel {
    grid: BioGrid,
    pub params: BioParams,
    n: Vec<f64>,
    p1: Vec<f64>, // 珪藻
    p2: Vec<f64>, // 微細鞭毛藻
    z: Vec<f64>,
    d: Vec<f64>,  // 砕屑物
    si: Vec<f64>,   // 溶存ケイ酸
    p1si: Vec<f64>, // 珪藻殻（生体 Si・P1 の鏡像）
    bsi: Vec<f64>,  // 生物源シリカ（砕屑物 Si）
    /// 初期栄養塩プロファイル（開境界の流入背景値にも使う）。
    n_profile: Vec<f64>,
    si_profile: Vec<f64>,
    p1_init: f64,
    p2_init: f64,
    z_init: f64,
    d_init: f64,
    bsi_init: f64,
    bio_time: f64,
    /// 開始エポック（HYCOM 快照の日付・季節と時刻の基準）。
    start_epoch: f64,
    /// リセット時に戻す初期場。
    p1_initial: Vec<f64>,
    p2_initial: Vec<f64>,
    /// 層ごとの P 背景値（開境界の流入に使う。アンカー時は水平平均）。
    p1_profile: Vec<f64>,
    p2_profile: Vec<f64>,
    /// セルごとの経験光 EMA [W/m²]（光順応用・NaN = 未初期化）。
    light_ema: Vec<f64>,
    /// 観測アンカー済みか。
    anchored: bool,
    /// 恒久堆積物埋没 N の累計 [kmol]（海底再鉱化で戻らなかった分）。
    buried_n_kmol: f64,
    /// 恒久堆積物埋没 Si の累計 [kmol]。
    buried_si_kmol: f64,
    /// 堆積物フラッフ層の有機 N [mmol/m²]（水柱ごと・沈降堆積 → 再鉱化）。
    sed_n: Vec<f64>,
    /// 堆積物フラッフ層の生物源 Si [mmol/m²]。
    sed_si: Vec<f64>,
    /// 有光層深度 [m]（直近の反応半ステップで中央水柱から計算）。
    euphotic_depth_m: f64,
}

impl BioModel {
    /// 格子とパラメータからモデルを初期化する。
    ///
    /// N は深層ほど多い nutricline（150 m 中心・幅 60 m の tanh、
    /// 表層 0.2 → 深層 30 mmol/m³。北太平洋深層の硝酸塩 ~35–40 µM に対応）。
    /// Si はより深い nutricline（400 m 中心・幅 200 m、表層 3 → 深層 90。
    /// ケイ酸の再生は N より深い典型プロファイル）。
    /// 表層 P1, P2, Z, D は小さな一様値（ブルームの種）。
    pub fn new(grid: BioGrid, params: BioParams) -> Self {
        let n_profile: Vec<f64> = grid
            .depth
            .iter()
            .map(|&d| {
                let frac = 0.5 * (1.0 + ((d as f64 - 150.0) / 60.0).tanh());
                0.2 + 29.8 * frac
            })
            .collect();
        let si_profile: Vec<f64> = grid
            .depth
            .iter()
            .map(|&d| {
                let frac = 0.5 * (1.0 + ((d as f64 - 400.0) / 200.0).tanh());
                3.0 + 87.0 * frac
            })
            .collect();
        let p1_init = 0.1;
        let p2_init = 0.05;
        let z_init = 0.08;
        let d_init = 0.02;
        let bsi_init = 0.03;
        let ratio = params.reaction.si_n_ratio;
        let len = grid.len();
        let plane = grid.plane;
        let mut n = vec![0.0; len];
        let mut p1 = vec![0.0; len];
        let mut p2 = vec![0.0; len];
        let mut z = vec![0.0; len];
        let mut d = vec![0.0; len];
        let mut si = vec![0.0; len];
        let mut p1si = vec![0.0; len];
        let mut bsi = vec![0.0; len];
        for k in 0..len {
            if grid.water[k] {
                let layer = k / grid.plane;
                n[k] = n_profile[layer];
                p1[k] = p1_init;
                p2[k] = p2_init;
                z[k] = z_init;
                d[k] = d_init;
                si[k] = si_profile[layer];
                p1si[k] = ratio * p1_init;
                bsi[k] = bsi_init;
            }
        }
        let p1_initial = p1.clone();
        let p2_initial = p2.clone();
        let p1_profile = vec![p1_init; grid.nz];
        let p2_profile = vec![p2_init; grid.nz];
        let light_ema = vec![f64::NAN; len];
        Self {
            grid, params, n, p1, p2, z, d, si, p1si, bsi,
            n_profile, si_profile, p1_init, p2_init, z_init, d_init, bsi_init,
            bio_time: 0.0, start_epoch: DEFAULT_START_EPOCH,
            p1_initial, p2_initial, p1_profile, p2_profile, light_ema, anchored: false,
            buried_n_kmol: 0.0, buried_si_kmol: 0.0, euphotic_depth_m: 0.0,
            sed_n: vec![0.0; plane], sed_si: vec![0.0; plane],
        }
    }

    /// 生物時間の基準エポック（HYCOM 快照の日付）を設定する。
    /// 季節（年積算日）と PAR 日周期（UTC 時 → 地方時）が実日付から進む。
    pub fn set_start_epoch(&mut self, epoch_seconds: f64) {
        if epoch_seconds.is_finite() {
            self.start_epoch = epoch_seconds;
        }
    }

    /// 現在の生物エポック（開始エポック + 経過生物時間）[s]。
    /// パネルの時計表示（日付・昼夜）に使う。
    pub fn current_epoch(&self) -> f64 {
        self.start_epoch + self.bio_time
    }

    /// 表層 P を衛星クロロフィル観測でアンカーする（初期場の上書き）。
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
    /// N・Si・Z・D はモデル初期値のまま。生物時間は 0 に戻る。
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
        let ratio = self.params.reaction.si_n_ratio;
        let mut report = AnchorReport::default();
        let mut chl_sum = 0.0_f64;
        let mut profile_sum1 = vec![0.0_f64; nz];
        let mut profile_sum2 = vec![0.0_f64; nz];
        let mut profile_count = vec![0_usize; nz];
        for y in 0..ny {
            for x in 0..nx {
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
                // P1 と P2 に分配（珪藻:鞭毛藻 = 2:1 の仮定。沿岸の優占群）。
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
                        self.si[i] = 0.0;
                        self.p1si[i] = 0.0;
                        self.bsi[i] = 0.0;
                        continue;
                    }
                    self.n[i] = self.n_profile[z];
                    self.si[i] = self.si_profile[z];
                    let factor = anchored_p_profile_factor(self.grid.depth[z] as f64);
                    self.p1[i] = p1_0 * factor;
                    self.p2[i] = p2_0 * factor;
                    self.p1si[i] = ratio * self.p1[i];
                    self.z[i] = self.z_init;
                    self.d[i] = self.d_init;
                    self.bsi[i] = self.bsi_init;
                    self.light_ema[i] = f64::NAN;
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

    /// 観測アンカーを解除して一様な種（純モデル）へ戻す。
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

    /// 砕屑物 D 場 [mmol N/m³]（f32・断面カーテンなどの表示用）。
    pub fn d_f32(&self) -> Vec<f32> {
        self.d.iter().map(|&v| v as f32).collect()
    }

    /// 溶存栄養塩 N 場 [mmol N/m³]（f32・表示用）。
    pub fn n_f32(&self) -> Vec<f32> {
        self.n.iter().map(|&v| v as f32).collect()
    }

    /// 溶存ケイ酸 Si 場 [mmol Si/m³]（f32・表示用）。
    pub fn si_f32(&self) -> Vec<f32> {
        self.si.iter().map(|&v| v as f32).collect()
    }

    /// 珪藻場 [mmol N/m³]。
    pub fn p1(&self) -> &[f64] {
        &self.p1
    }

    /// 微細鞭毛藻場 [mmol N/m³]。
    pub fn p2(&self) -> &[f64] {
        &self.p2
    }

    /// 溶存ケイ酸場 [mmol Si/m³]。
    pub fn si(&self) -> &[f64] {
        &self.si
    }

    /// 経験光 EMA [W/m²]（光順応の状態・テスト/診断用）。
    pub fn light_ema(&self) -> &[f64] {
        &self.light_ema
    }

    /// 初期状態へ戻す（タイムラインシーク時など）。
    /// 観測アンカー済みならアンカー場へ、そうでなければ一様な種へ戻る。
    pub fn reset(&mut self) {
        let ratio = self.params.reaction.si_n_ratio;
        for k in 0..self.grid.len() {
            if self.grid.water[k] {
                let layer = k / self.grid.plane;
                self.n[k] = self.n_profile[layer];
                self.si[k] = self.si_profile[layer];
                self.p1[k] = self.p1_initial[k];
                self.p2[k] = self.p2_initial[k];
                self.p1si[k] = ratio * self.p1_initial[k];
                self.z[k] = self.z_init;
                self.d[k] = self.d_init;
                self.bsi[k] = self.bsi_init;
            } else {
                self.n[k] = 0.0;
                self.p1[k] = 0.0;
                self.p2[k] = 0.0;
                self.z[k] = 0.0;
                self.d[k] = 0.0;
                self.si[k] = 0.0;
                self.p1si[k] = 0.0;
                self.bsi[k] = 0.0;
            }
            self.light_ema[k] = f64::NAN;
        }
        self.bio_time = 0.0;
        self.buried_n_kmol = 0.0;
        self.buried_si_kmol = 0.0;
        self.euphotic_depth_m = 0.0;
        for v in &mut self.sed_n { *v = 0.0; }
        for v in &mut self.sed_si { *v = 0.0; }
    }

    /// 河口マッピング: 指定座標に最も近い海域水柱を探し、水平 spread と
    /// 表層 layers 層の海域セル index を返す（海洋エンジンと同じ方式）。
    pub fn river_cells(&self, lon: f64, lat: f64, spread: usize, layers: usize) -> Vec<usize> {
        let g = &self.grid;
        if g.nx == 0 || g.ny == 0 || g.longitude.is_empty() || g.latitude.is_empty() {
            return Vec::new();
        }
        let nearest = |axis: &[f64], value: f64| -> usize {
            axis.iter().enumerate()
                .min_by(|(_, a), (_, b)| (**a - value).abs().total_cmp(&(**b - value).abs()))
                .map(|(i, _)| i).unwrap_or(0)
        };
        let x0 = nearest(&g.longitude, lon);
        let y0 = nearest(&g.latitude, lat);
        let wet_column = |x: usize, y: usize| -> bool {
            (0..g.nz).any(|z| g.water[z * g.plane + y * g.nx + x])
        };
        // 最近傍が陸なら半径8セル以内で最も近い海域水柱を探す。
        let cos_lat = lat.to_radians().cos().abs().max(1.0e-6);
        let mut mouth = None;
        let mut best = f64::INFINITY;
        let r = 8_i64;
        for dy in -r..=r {
            for dx in -r..=r {
                let x = x0 as i64 + dx;
                let y = y0 as i64 + dy;
                if x < 0 || y < 0 || x >= g.nx as i64 || y >= g.ny as i64 {
                    continue;
                }
                let (x, y) = (x as usize, y as usize);
                if !wet_column(x, y) {
                    continue;
                }
                let dlon = (g.longitude[x] - lon) * cos_lat;
                let dlat = g.latitude[y] - lat;
                let dist = dlon * dlon + dlat * dlat;
                if dist < best {
                    best = dist;
                    mouth = Some((x, y));
                }
            }
        }
        let Some((mx, my)) = mouth else { return Vec::new() };
        let mut cells = Vec::new();
        let spread = spread as i64;
        let layers = layers.max(1);
        for dy in -spread..=spread {
            for dx in -spread..=spread {
                let x = mx as i64 + dx;
                let y = my as i64 + dy;
                if x < 0 || y < 0 || x >= g.nx as i64 || y >= g.ny as i64 {
                    continue;
                }
                let (x, y) = (x as usize, y as usize);
                let mut taken = 0;
                for z in 0..g.nz {
                    let i = z * g.plane + y * g.nx + x;
                    if g.water[i] {
                        cells.push(i);
                        taken += 1;
                        if taken >= layers {
                            break;
                        }
                    }
                }
            }
        }
        cells
    }

    /// 河川からの栄養塩を河口セルへ混合する（生物秒 dt_bio で）。
    ///
    /// エンジンのトレーサー混合と同じ交換率 f = Q·dt/V_est（≤0.25）で
    /// N・Si を河川濃度へ緩和する。表示専用の診断ソースであり、
    /// 海洋ソルバーの T/S・流速には一切触れない。
    pub fn apply_river_nutrients(&mut self, dt_bio: f64, sources: &[RiverNutrientSource]) {
        if dt_bio <= 0.0 {
            return;
        }
        let len = self.grid.len();
        for src in sources {
            if src.cells.is_empty() || src.flow_per_cell_m3_s <= 0.0 {
                continue;
            }
            let f = (src.flow_per_cell_m3_s * dt_bio / src.estuary_volume_m3.max(1.0))
                .clamp(0.0, 0.25);
            if f <= 0.0 {
                continue;
            }
            for &i in &src.cells {
                if i >= len || !self.grid.water[i] {
                    continue;
                }
                self.n[i] += f * (src.nitrate_mmol_m3 - self.n[i]);
                self.si[i] += f * (src.silicate_mmol_m3 - self.si[i]);
            }
        }
    }

    /// 生物時間 `dt_bio` [s] だけ Strang 分裂で進める（環境は既定値）。
    ///
    /// 実データ駆動には `step_with_env` を使う。こちらはテスト・互換用
    /// （水温 15°C・塩分 34.5 PSU の一定環境）。
    pub fn step(&mut self, dt_bio: f64, u: &[f64], v: &[f64], w: &[f64]) {
        let len = self.grid.len();
        let temp = vec![15.0_f32; len];
        let sal = vec![34.5_f32; len];
        self.step_with_env(dt_bio, u, v, w, &temp, &sal);
    }

    /// 実水温・実塩分に駆動されて生物時間 `dt_bio` [s] だけ進める。
    ///
    /// `u,v` は東向き・北向き [m/s]、`w` は上向き正 [m/s]（海洋モデルと同じ）。
    /// `temp_c` / `salinity_psu` はソルバーのセル場 [z][y][x]（f32）。
    /// 移流は CFL のため内部でサブステップ分割する。
    pub fn step_with_env(
        &mut self,
        dt_bio: f64,
        u: &[f64],
        v: &[f64],
        w: &[f64],
        temp_c: &[f32],
        salinity_psu: &[f32],
    ) {
        if dt_bio <= 0.0 || self.grid.is_empty() {
            return;
        }
        let len = self.grid.len();
        if u.len() != len || v.len() != len || w.len() != len {
            return;
        }
        let wdown: Vec<f64> = w.iter().map(|&value| -value).collect();
        let sink_p1 = self.params.sink_m_per_day / 86_400.0;
        let sink_p2 = self.params.sink_p2_m_per_day / 86_400.0;
        let sink_d = self.params.sink_d_m_per_day / 86_400.0;
        let ratio = self.params.reaction.si_n_ratio;

        // Strang: 反応 dt/2 → 移流 dt → 反応 dt/2
        self.react(dt_bio * 0.5, temp_c, salinity_psu);
        let bg_n = self.n_profile.clone();
        let bg_si = self.si_profile.clone();
        let bg_p1 = self.p1_profile.clone();
        let bg_p2 = self.p2_profile.clone();
        let bg_p1si: Vec<f64> = self.p1_profile.iter().map(|&p| ratio * p).collect();
        let bg_z = vec![self.z_init; self.grid.nz];
        let bg_d = vec![self.d_init; self.grid.nz];
        let bg_bsi = vec![self.bsi_init; self.grid.nz];
        self.n = advection::advect(&self.n, u, v, &wdown, 0.0, &self.grid, &bg_n, dt_bio);
        // 沈降する成分は海底から抜けた流束（埋没）を追跡する。
        let (p1_new, bury_p1) = advection::advect_with_burial(&self.p1, u, v, &wdown, sink_p1, &self.grid, &bg_p1, dt_bio);
        let (p2_new, bury_p2) = advection::advect_with_burial(&self.p2, u, v, &wdown, sink_p2, &self.grid, &bg_p2, dt_bio);
        self.p1 = p1_new;
        self.p2 = p2_new;
        self.z = advection::advect(&self.z, u, v, &wdown, 0.0, &self.grid, &bg_z, dt_bio);
        let (d_new, bury_d) = advection::advect_with_burial(&self.d, u, v, &wdown, sink_d, &self.grid, &bg_d, dt_bio);
        self.d = d_new;
        self.si = advection::advect(&self.si, u, v, &wdown, 0.0, &self.grid, &bg_si, dt_bio);
        let (p1si_new, bury_p1si) = advection::advect_with_burial(&self.p1si, u, v, &wdown, sink_p1, &self.grid, &bg_p1si, dt_bio);
        let (bsi_new, bury_bsi) = advection::advect_with_burial(&self.bsi, u, v, &wdown, sink_d, &self.grid, &bg_bsi, dt_bio);
        self.p1si = p1si_new;
        self.bsi = bsi_new;
        // 海底再鉱化: 沈降で海底に届いた有機物（P1/P2/D）と珪酸殻
        // （P1si/BSi）の埋没流束のうち、温度依存の割合を底層セルの
        // N・Si へ戻す。残りだけが恒久埋没（堆積物）。これにより
        // 浅い湾でも「表層生産 → 沈降 → 海底再生 → 湧昇で再供給」の
        // 3次元ループが閉じる。benthic_return=false で従来どおり全量損失。
        self.benthic_return(dt_bio, temp_c, &bury_p1, &bury_p2, &bury_d, &bury_p1si, &bury_bsi);
        self.react(dt_bio * 0.5, temp_c, salinity_psu);
        self.bio_time += dt_bio;
    }

    /// 沈降埋没流束の海底再鉱化（堆積物フラッフ層経由の底層への N・Si 還元）。
    ///
    /// 沈降で海底に届いた有機物（P1/P2/D）と珪酸殻（P1si/BSi）は
    /// まず水柱ごとの堆積物フラッフ層 [mmol/m²] に堆積する。そこから
    /// 温度依存の一次反応で底層セルの N・Si へ戻り（再鉱化/溶解）、
    /// 一部は恒久埋没として深部堆積物へ抜ける。これにより浅い湾でも
    /// 「表層生産 → 沈降 → 海底再生 → 湧昇で再供給」の3次元ループが閉じる。
    fn benthic_return(
        &mut self,
        dt_bio: f64,
        temp_c: &[f32],
        bury_p1: &[f64],
        bury_p2: &[f64],
        bury_d: &[f64],
        bury_p1si: &[f64],
        bury_bsi: &[f64],
    ) {
        let bottoms = self.grid.bottom_cells();
        let area = self.grid.dx_m * self.grid.dy_m;
        let rp = &self.params.reaction;
        let days = dt_bio / 86_400.0;
        let f_bury = 1.0 - (-self.params.benthic_bury_per_day.max(0.0) * days).exp();
        for (col, bottom) in bottoms.iter().enumerate() {
            let Some(&b) = bottom.as_ref() else { continue };
            // 堆積物フラッフ層への堆積。
            self.sed_n[col] += bury_p1[col] + bury_p2[col] + bury_d[col];
            self.sed_si[col] += bury_p1si[col] + bury_bsi[col];
            let dz = self.grid.dz_cell[b / self.grid.plane].max(1.0e-6);
            // 再鉱化/溶解（底層の水温で Q10）。
            if self.params.benthic_return {
                let temp = temp_c.get(b).copied()
                    .filter(|v| v.is_finite()).unwrap_or(15.0) as f64;
                let tf = rp.temp_factor(temp);
                let f_n = 1.0 - (-self.params.benthic_remin_per_day.max(0.0) * tf * days).exp();
                let f_si = 1.0 - (-self.params.benthic_diss_per_day.max(0.0) * tf * days).exp();
                let remin = self.sed_n[col] * f_n;
                let diss = self.sed_si[col] * f_si;
                self.sed_n[col] -= remin;
                self.sed_si[col] -= diss;
                self.n[b] += remin / dz;
                self.si[b] += diss / dz;
            }
            // 恒久埋没（フラッフ層 → 深部堆積物・戻らない）。
            let bn = self.sed_n[col] * f_bury;
            let bs = self.sed_si[col] * f_bury;
            self.sed_n[col] -= bn;
            self.sed_si[col] -= bs;
            self.buried_n_kmol += bn * area / 1.0e6;
            self.buried_si_kmol += bs * area / 1.0e6;
        }
    }

    /// 反応半ステップ。太陽幾何（季節・地方時）→ 海面 PAR →
    /// Beer–Lambert 層平均減衰（海水+自己遮蔽+プルーム濁度）→ セル環境。
    /// 光順応（経験光 EMA → 実効 I_opt）を更新してから MPRK22 で積分。
    fn react(&mut self, dt: f64, temp_c: &[f32], salinity_psu: &[f32]) {
        if dt <= 0.0 {
            return;
        }
        let (nx, ny, nz, plane) = (self.grid.nx, self.grid.ny, self.grid.nz, self.grid.plane);
        let kw = self.params.kw_per_m;
        let kc = self.params.kc_per_m_per_mmol;
        let kt = self.params.turbidity_k_per_m;
        let s_ref = self.params.turbidity_ref_psu.max(1.0);
        let cloud = self.params.cloud_fraction.clamp(0.0, 1.0);
        let sky = 1.0 - 0.6 * cloud; // 雲による減光（仮定）
        let tau_accl = (self.params.acclimation_tau_days.max(0.05) * 86_400.0).max(1.0);
        let blend = 1.0 - (-dt / tau_accl).exp();
        let (day_of_year, utc_hour) = calendar_from_epoch(self.start_epoch + self.bio_time);
        let rp = &self.params.reaction;
        // 有光層深度の診断（中央水柱・PAR が海面の 1% になる深さ）。
        let (cx, cy) = (nx / 2, ny / 2);
        let mut euphotic = 0.0_f64;
        for y in 0..ny {
            let lat = self.grid.latitude.get(y).copied().unwrap_or(34.0);
            for x in 0..nx {
                let lon = self.grid.longitude.get(x).copied().unwrap_or(138.0);
                let local_hour = (utc_hour + lon / 15.0).rem_euclid(24.0);
                let par0 = if self.params.diurnal_light {
                    surface_par_w_m2(lat, day_of_year, local_hour) * sky
                } else {
                    daily_mean_par_w_m2(lat, day_of_year) * sky
                };
                let mut tau_top = 0.0_f64;
                for z in 0..nz {
                    let i = z * plane + y * nx + x;
                    if !self.grid.water[i] {
                        break;
                    }
                    let sal = salinity_psu.get(i).copied()
                        .map(|v| if v.is_finite() { v as f64 } else { 34.5 })
                        .unwrap_or(34.5);
                    let temp = temp_c.get(i).copied()
                        .map(|v| if v.is_finite() { v as f64 } else { 15.0 })
                        .unwrap_or(15.0);
                    let dz = self.grid.dz_cell[z];
                    let fresh = if self.params.plume_turbidity {
                        (1.0 - sal / s_ref).clamp(0.0, 1.0)
                    } else { 0.0 };
                    let k = kw + kc * (self.p1[i] + self.p2[i]).max(0.0) + kt * fresh;
                    let tau_bot = tau_top + k * dz;
                    let span = tau_bot - tau_top;
                    let atten = if span > 1.0e-9 {
                        ((-tau_top).exp() - (-tau_bot).exp()) / span
                    } else {
                        (-tau_top).exp()
                    };
                    let par = par0 * atten;
                    if x == cx && y == cy && par0 > 1.0e-9 && par >= 0.01 * par0 {
                        euphotic = self.grid.depth[z] as f64 + 0.5 * dz;
                    }
                    // 光順応: 経験光の EMA に実効 I_opt を追従させる。
                    let ema = &mut self.light_ema[i];
                    if !ema.is_finite() {
                        *ema = par;
                    } else {
                        *ema += blend * (par - *ema);
                    }
                    let (i_opt1, i_opt2) = if self.params.photoacclimation {
                        (
                            ema.clamp(rp.p1_i_min, rp.p1_i_max),
                            ema.clamp(rp.p2_i_min, rp.p2_i_max),
                        )
                    } else {
                        (rp.p1_i_opt, rp.p2_i_opt)
                    };
                    let env = CellEnv { temp_c: temp, salinity_psu: sal, par_w_m2: par };
                    let state = [
                        self.n[i], self.p1[i], self.p2[i], self.z[i], self.d[i],
                        self.si[i], self.p1si[i], self.bsi[i],
                    ];
                    let out = reaction::mprk22_cell(&state, dt, env, i_opt1, i_opt2, rp);
                    self.n[i] = out[0];
                    self.p1[i] = out[1];
                    self.p2[i] = out[2];
                    self.z[i] = out[3];
                    self.d[i] = out[4];
                    self.si[i] = out[5];
                    self.p1si[i] = out[6];
                    self.bsi[i] = out[7];
                    tau_top = tau_bot;
                }
            }
        }
        self.euphotic_depth_m = euphotic;
    }

    /// 層ごとの水平平均プロファイル（P/P1/P2/Z/D/N/Si）。
    ///
    /// 3次元のモデル場を鉛直プロファイルに畳んだ表示専用診断。
    /// 亜表層クロロフィル極大（DCM）・砕屑物の沈降・深層栄養塩の
    /// 蓄積をパネルのチャートで観察するために使う。
    pub fn layer_profile(&self) -> Vec<BioLayerStat> {
        let (nz, plane) = (self.grid.nz, self.grid.plane);
        let mut out = Vec::with_capacity(nz);
        for z in 0..nz {
            let base = z * plane;
            let mut sums = [0.0_f64; 7];
            let mut count = 0_usize;
            for i in base..base + plane {
                if !self.grid.water[i] {
                    continue;
                }
                sums[0] += self.p1[i] + self.p2[i];
                sums[1] += self.p1[i];
                sums[2] += self.p2[i];
                sums[3] += self.z[i];
                sums[4] += self.d[i];
                sums[5] += self.n[i];
                sums[6] += self.si[i];
                count += 1;
            }
            let mean = |s: f64| if count > 0 { (s / count as f64) as f32 } else { 0.0 };
            out.push(BioLayerStat {
                depth_m: self.grid.depth.get(z).copied().unwrap_or(0.0),
                mean_p: mean(sums[0]),
                mean_p1: mean(sums[1]),
                mean_p2: mean(sums[2]),
                mean_z: mean(sums[3]),
                mean_d: mean(sums[4]),
                mean_n: mean(sums[5]),
                mean_si: mean(sums[6]),
                water_cells: count,
            });
        }
        out
    }

    /// 表層（各水柱の最浅海域層）の統計と総在庫。
    ///
    /// 総在庫は濃度×セル体積の和 [kmol]（単純な濃度和では層厚・格子幅が
    /// 反映されず物理量として誤り）。開境界流入出・沈降埋没・河川施肥で
    /// 増減する。反応項のみは N・Si とも厳密保存（テスト済み）。
    pub fn stats(&self) -> BioStats {
        let (nx, ny, plane) = (self.grid.nx, self.grid.ny, self.grid.plane);
        let mut sum = 0.0_f64;
        let mut sum_p1 = 0.0_f64;
        let mut sum_si = 0.0_f64;
        let mut max_p = 0.0_f64;
        let mut count = 0_usize;
        let mut bloom = 0_usize;
        for y in 0..ny {
            for x in 0..nx {
                let mut layer = 0;
                while layer < self.grid.nz && !self.grid.water[layer * plane + y * nx + x] {
                    layer += 1;
                }
                if layer >= self.grid.nz {
                    continue;
                }
                let i = layer * plane + y * nx + x;
                let value = self.p1[i] + self.p2[i];
                sum += value;
                sum_p1 += self.p1[i];
                sum_si += self.si[i];
                max_p = max_p.max(value);
                count += 1;
                if value > self.params.bloom_threshold {
                    bloom += 1;
                }
            }
        }
        // 体積重み付き在庫 [kmol] = Σ c[mmol/m³]·V[m³] / 1e6。
        let area = self.grid.dx_m * self.grid.dy_m;
        let inventory = |fields: &[&[f64]]| -> f32 {
            let mut sum = 0.0_f64;
            for k in 0..self.grid.len() {
                let vol = area * self.grid.dz_cell[k / plane];
                for field in fields {
                    sum += field[k] * vol;
                }
            }
            (sum / 1.0e6) as f32
        };
        let total_p: Vec<f64> = self.p1.iter().zip(&self.p2).map(|(&a, &b)| a + b).collect();
        let total_si: Vec<f64> = self.si.iter().zip(&self.p1si).zip(&self.bsi)
            .map(|((&a, &b), &c)| a + b + c).collect();
        // 現在の海面 PAR（格子中央・雲量込み）と昼夜（太陽幾何）。
        let bio_epoch = self.start_epoch + self.bio_time;
        let (day_of_year, utc_hour) = calendar_from_epoch(bio_epoch);
        let lat_c = if self.grid.latitude.is_empty() { 34.5 }
            else { self.grid.latitude.iter().sum::<f64>() / self.grid.latitude.len() as f64 };
        let lon_c = if self.grid.longitude.is_empty() { 138.0 }
            else { self.grid.longitude.iter().sum::<f64>() / self.grid.longitude.len() as f64 };
        let local_hour = (utc_hour + lon_c / 15.0).rem_euclid(24.0);
        let sky = 1.0 - 0.6 * self.params.cloud_fraction.clamp(0.0, 1.0);
        let sun_up = surface_par_w_m2(lat_c, day_of_year, local_hour);
        let par_now = if self.params.diurnal_light {
            sun_up * sky
        } else {
            daily_mean_par_w_m2(lat_c, day_of_year) * sky
        };
        // 亜表層クロロフィル極大（DCM）: 層平均 P が最大の層の深さ。
        let profile = self.layer_profile();
        let dcm_depth_m = profile.iter()
            .filter(|layer| layer.water_cells > 0)
            .max_by(|a, b| a.mean_p.total_cmp(&b.mean_p))
            .map(|layer| layer.depth_m)
            .unwrap_or(0.0);
        BioStats {
            surface_mean_p: if count > 0 { (sum / count as f64) as f32 } else { 0.0 },
            surface_max_p: max_p as f32,
            bloom_fraction: if count > 0 { bloom as f32 / count as f32 } else { 0.0 },
            surface_diatom_fraction: if sum > 1.0e-12 { (sum_p1 / sum) as f32 } else { 0.0 },
            surface_mean_si: if count > 0 { (sum_si / count as f64) as f32 } else { 0.0 },
            total_n: inventory(&[&self.n, &self.p1, &self.p2, &self.z, &self.d]),
            total_p: inventory(&[&total_p]),
            total_z: inventory(&[&self.z]),
            total_d: inventory(&[&self.d]),
            total_si: inventory(&[&total_si]),
            bio_days: (self.bio_time / 86_400.0) as f32,
            bio_epoch,
            surface_par_w_m2: par_now as f32,
            is_daytime: sun_up > 1.0,
            dcm_depth_m,
            euphotic_depth_m: self.euphotic_depth_m as f32,
            buried_n_kmol: self.buried_n_kmol as f32,
            buried_si_kmol: self.buried_si_kmol as f32,
            sediment_n_kmol: (self.sed_n.iter().sum::<f64>() * area / 1.0e6) as f32,
            sediment_si_kmol: (self.sed_si.iter().sum::<f64>() * area / 1.0e6) as f32,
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
        // Si の nutricline は N より深い（ケイ酸の再生は深層）。
        let si_mid = model.si[2 * plane + plane / 2]; // 200 m
        let n_mid = model.n[2 * plane + plane / 2];
        assert!(n_mid > 0.5 * 30.0, "N nutricline is shallow (~150 m)");
        assert!(si_mid < 0.5 * 90.0, "Si nutricline is deeper (~400 m)");
    }

    #[test]
    fn upwelling_supplies_surface_nutrient_and_triggers_bloom() {
        let g = grid(4, 4, 6);
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        let u = vec![0.0; len];
        let v = vec![0.0; len];
        let w = vec![0.002; len]; // 一様な上昇 2 mm/s
        let n_surface_before = model.n[model.grid.plane / 2];
        for _ in 0..120 {
            model.step(3600.0, &u, &v, &w);
        }
        let n_surface_after = model.n[model.grid.plane / 2];
        assert!(n_surface_after > n_surface_before, "upwelling must raise surface nutrient");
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
        let stats = model.stats();
        assert!(stats.surface_mean_p < 1.0, "without supply the surface stays oligotrophic");
    }

    #[test]
    fn reaction_conserves_n_and_si_without_flow() {
        let g = grid(3, 3, 4);
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        let n0: f64 = [&model.n, &model.p1, &model.p2, &model.z, &model.d]
            .iter().map(|f| f.iter().sum::<f64>()).sum();
        let si0: f64 = [&model.si, &model.p1si, &model.bsi]
            .iter().map(|f| f.iter().sum::<f64>()).sum();
        let zero = vec![0.0; len];
        model.params.sink_m_per_day = 0.0;
        model.params.sink_p2_m_per_day = 0.0;
        model.params.sink_d_m_per_day = 0.0;
        for _ in 0..200 {
            model.step(1800.0, &zero, &zero, &zero);
        }
        let n: f64 = [&model.n, &model.p1, &model.p2, &model.z, &model.d]
            .iter().map(|f| f.iter().sum::<f64>()).sum();
        let si: f64 = [&model.si, &model.p1si, &model.bsi]
            .iter().map(|f| f.iter().sum::<f64>()).sum();
        assert!((n - n0).abs() / n0 < 1.0e-6, "closed N cycle must conserve");
        assert!((si - si0).abs() / si0 < 1.0e-6, "closed Si cycle must conserve");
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
        for field in [&model.n, &model.p1, &model.p2, &model.z, &model.d,
            &model.si, &model.p1si, &model.bsi] {
            for &value in field {
                assert!(value >= 0.0 && value.is_finite(), "state must be positive & finite");
            }
        }
    }

    // ---- 環境駆動（光・水温・塩分）の正確性 ----

    #[test]
    fn deep_water_is_dark_and_phytoplankton_cannot_grow_there() {
        // 旧実装のバグ（光減衰が計算されるだけで反応に渡されない）の回帰テスト。
        let g = grid(2, 2, 6); // 0,100,200,300,400,500 m
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        model.params.sink_m_per_day = 0.0;
        model.params.sink_p2_m_per_day = 0.0;
        model.params.sink_d_m_per_day = 0.0;
        let zero = vec![0.0; len];
        let p1_deep_before = model.p1[5 * model.grid.plane];
        let p1_surface_before = model.p1[0];
        for _ in 0..48 {
            model.step(3600.0, &zero, &zero, &zero);
        }
        let p1_surface_after = model.p1[0];
        let p1_deep_after = model.p1[5 * model.grid.plane];
        assert!(p1_surface_after > p1_surface_before, "surface (euphotic) must grow");
        assert!(p1_deep_after < p1_deep_before, "500 m is aphotic: no growth, only loss");
    }

    #[test]
    fn real_temperature_drives_q10_growth() {
        let g = grid(2, 2, 3);
        let len = g.len();
        let zero = vec![0.0; len];
        let mut warm = BioModel::new(g.clone(), BioParams::default());
        let mut cold = BioModel::new(g, BioParams::default());
        let t_warm = vec![25.0_f32; len];
        let t_cold = vec![15.0_f32; len];
        let sal = vec![34.5_f32; len];
        // 短い 1 ステップ（栄養塩枯渇の影響が小さい領域で成長比を見る）。
        warm.step_with_env(1800.0, &zero, &zero, &zero, &t_warm, &sal);
        cold.step_with_env(1800.0, &zero, &zero, &zero, &t_cold, &sal);
        let grow_warm = warm.p1[0] - 0.1;
        let grow_cold = cold.p1[0] - 0.1;
        assert!(grow_warm > 0.0 && grow_cold > 0.0);
        let ratio = grow_warm / grow_cold;
        assert!(ratio > 1.6 && ratio < 2.4, "Q10=2 growth ratio expected, got {ratio}");
    }

    #[test]
    fn freshwater_core_suppresses_bloom_but_plume_edge_blooms() {
        let g = grid(2, 2, 3);
        let len = g.len();
        let zero = vec![0.0; len];
        let temp = vec![20.0_f32; len];
        let mut fresh = BioModel::new(g.clone(), BioParams::default());
        let mut marine = BioModel::new(g, BioParams::default());
        // 施肥済みの河口を想定して N・Si を豊富に与え（河川施肥の効果）、
        // 同栄養塩・同水温で塩分だけ変える（塩分選択を分離）。
        // 貧栄養だと低 Ks の鞭毛藻がどこでも有利になり、塩分の選択効果が
        // 隠れてしまう。濁度もオフにして塩分耐性だけを見る。
        for model in [&mut fresh, &mut marine] {
            model.params.plume_turbidity = false;
            for k in 0..len {
                if model.grid.water[k] {
                    model.n[k] = 5.0;
                    model.si[k] = 20.0;
                }
            }
        }
        let s_fresh = vec![2.0_f32; len];
        let s_marine = vec![30.0_f32; len];
        for _ in 0..24 {
            fresh.step_with_env(3600.0, &zero, &zero, &zero, &temp, &s_fresh);
            marine.step_with_env(3600.0, &zero, &zero, &zero, &temp, &s_marine);
        }
        assert!(fresh.p1[0] < marine.p1[0], "diatoms suppressed in near-freshwater");
        let fresh_total = fresh.p1[0] + fresh.p2[0];
        let marine_total = marine.p1[0] + marine.p2[0];
        assert!(fresh_total < marine_total, "plume edge (30 PSU) blooms more than core");
        // 施肥済みでも淡水コアでは珪藻が相対的に不利（広塩性の鞭毛藻が有利）。
        let fresh_frac = fresh.p1[0] / fresh_total.max(1e-12);
        let marine_frac = marine.p1[0] / marine_total.max(1e-12);
        assert!(fresh_frac < marine_frac, "flagellates relatively favored in low salinity");
    }

    #[test]
    fn plume_turbidity_limits_light_even_without_salinity_stress() {
        let g = grid(2, 2, 3);
        let len = g.len();
        let zero = vec![0.0; len];
        let temp = vec![20.0_f32; len];
        let mut turbid = BioModel::new(g.clone(), BioParams::default());
        let mut clear = BioModel::new(g, BioParams::default());
        turbid.params.reaction.salinity_stress = false;
        clear.params.reaction.salinity_stress = false;
        let s_low = vec![5.0_f32; len];
        let s_high = vec![34.5_f32; len];
        for _ in 0..24 {
            turbid.step_with_env(3600.0, &zero, &zero, &zero, &temp, &s_low);
            clear.step_with_env(3600.0, &zero, &zero, &zero, &temp, &s_high);
        }
        assert!(turbid.p1[0] + turbid.p2[0] < clear.p1[0] + clear.p2[0],
            "turbid freshwater must be light-limited");
    }

    #[test]
    fn river_nutrients_fertilize_the_estuary() {
        let g = grid(4, 4, 3);
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        let cells = model.river_cells(138.15, 34.15, 0, 2);
        assert!(!cells.is_empty(), "mouth must map to wet cells");
        assert!(cells.iter().all(|&i| model.grid.water[i]));
        let n_before = model.n[cells[0]];
        let si_before = model.si[cells[0]];
        let sources = vec![RiverNutrientSource {
            cells: cells.clone(),
            flow_per_cell_m3_s: 70.0,
            nitrate_mmol_m3: 80.0,
            silicate_mmol_m3: 200.0,
            estuary_volume_m3: 1.0e6,
        }];
        for _ in 0..10 {
            model.apply_river_nutrients(1000.0, &sources);
        }
        assert!(model.n[cells[0]] > n_before + 10.0, "river must fertilize N");
        assert!(model.si[cells[0]] > si_before + 30.0, "river must fertilize Si");
        // 施肥後は河口の珪藻が育つ（Si も十分）。
        let zero = vec![0.0; len];
        let p1_before = model.p1[cells[0]];
        for _ in 0..24 {
            model.apply_river_nutrients(3600.0, &sources);
            model.step(3600.0, &zero, &zero, &zero);
        }
        assert!(model.p1[cells[0]] > p1_before, "fertilized estuary grows diatoms");
    }

    #[test]
    fn diurnal_par_is_zero_at_night_and_positive_at_noon() {
        let night = surface_par_w_m2(34.0, 180, 0.0);
        let noon = surface_par_w_m2(34.0, 180, 12.0);
        assert_eq!(night, 0.0);
        assert!(noon > 200.0, "summer noon PAR must be strong, got {noon}");
        // 日平均関数と瞬間値の整合（夏は正午 > 日平均 > 0）。
        let mean = daily_mean_par_w_m2(34.0, 180);
        assert!(noon > mean && mean > 50.0);
        // 冬は夏より弱い。
        assert!(daily_mean_par_w_m2(34.0, 355) < mean);
    }

    #[test]
    fn photoacclimation_tracks_experienced_light() {
        let g = grid(2, 2, 3);
        let len = g.len();
        let zero = vec![0.0; len];
        let mut dim = BioModel::new(g.clone(), BioParams::default());
        let mut bright = BioModel::new(g, BioParams::default());
        dim.params.cloud_fraction = 0.95; // 強い減光
        bright.params.cloud_fraction = 0.0;
        for _ in 0..96 {
            dim.step(3600.0, &zero, &zero, &zero);
            bright.step(3600.0, &zero, &zero, &zero);
        }
        let ema_dim = dim.light_ema()[0];
        let ema_bright = bright.light_ema()[0];
        assert!(ema_dim.is_finite() && ema_bright.is_finite());
        assert!(ema_dim < ema_bright, "acclimation state must track light history");
        assert!(ema_dim >= 0.0);
    }

    #[test]
    fn calendar_matches_known_dates() {
        // 2000-07-01T03:00Z は年積算日 183（閏年）・3 時。
        let (doy, hour) = calendar_from_epoch(DEFAULT_START_EPOCH);
        assert_eq!(doy, 183);
        assert!((hour - 3.0).abs() < 1.0e-9);
        // 2019-09-01T00:00Z（HYCOM 快照の例）は年積算日 244。
        let epoch = 1_567_296_000.0;
        let (doy, hour) = calendar_from_epoch(epoch);
        assert_eq!(doy, 244);
        assert!(hour.abs() < 1.0e-9);
    }

    #[test]
    fn date_string_matches_known_dates() {
        assert_eq!(date_string_from_epoch(DEFAULT_START_EPOCH), "2000-07-01 03:00");
        assert_eq!(date_string_from_epoch(1_567_296_000.0), "2019-09-01 00:00");
        // HYCOM 快照の例（2019-09-04T21:00Z）。
        assert_eq!(date_string_from_epoch(1_567_630_800.0), "2019-09-04 21:00");
        // JST 表示は +9h を渡す。
        assert_eq!(date_string_from_epoch(1_567_630_800.0 + 9.0 * 3600.0), "2019-09-05 06:00");
        // 閏日。
        assert_eq!(date_string_from_epoch(951_782_400.0), "2000-02-29 00:00");
    }

    #[test]
    fn inventories_are_volume_weighted() {
        let mut model = BioModel::new(grid(3, 3, 4), BioParams::default());
        let g = &model.grid;
        let area = g.dx_m * g.dy_m;
        let water_volume: f64 = (0..g.len())
            .filter(|&k| g.water[k])
            .map(|k| area * g.dz_cell[k / g.plane])
            .sum();
        // 全海域セルの N を一様 1 mmol/m³ にすると在庫 = 体積 / 1e6 kmol。
        for k in 0..model.grid.len() {
            model.n[k] = if model.grid.water[k] { 1.0 } else { 0.0 };
            model.p1[k] = 0.0;
            model.p2[k] = 0.0;
            model.z[k] = 0.0;
            model.d[k] = 0.0;
        }
        let stats = model.stats();
        let expected = (water_volume / 1.0e6) as f32;
        assert!(
            (stats.total_n - expected).abs() / expected < 1.0e-5,
            "N inventory must be volume-weighted: {} vs {expected}",
            stats.total_n
        );
    }

    // ---- 3次元の栄養塩循環（海底再鉱化）と鉛直診断 ----

    #[test]
    fn benthic_return_closes_the_shallow_bay_nutrient_loop() {
        // 浅い水柱（海底 -80 m・層0 のみ海域）。沈降した有機物が海底で
        // 再鉱化され、底層 N へ戻ることを確認する（3次元ループの閉合）。
        let lon: Vec<f64> = (0..3).map(|i| 138.0 + i as f64 * 0.1).collect();
        let lat: Vec<f64> = (0..3).map(|i| 34.0 + i as f64 * 0.1).collect();
        let g = BioGrid::new(lon, lat, vec![0.0, 100.0], vec![-80.0; 9]);
        let len = g.len();
        let zero = vec![0.0; len];
        let mut with_return = BioModel::new(g.clone(), BioParams::default());
        let mut without = BioModel::new(g, BioParams::default());
        without.params.benthic_return = false;
        // 砕屑物 D のみを表層に置き、沈降 → 海底再鉱化 → N 蓄積を見る。
        // （植物を置くと戻った N が即座に摂取されるため、N 濃度ではなく
        // 総保有量でしか差が出ない。ここでは D の沈降ループを分離する。）
        for model in [&mut with_return, &mut without] {
            for k in 0..len {
                if model.grid.water[k] {
                    model.p1[k] = 0.0;
                    model.p2[k] = 0.0;
                    model.z[k] = 0.0;
                    model.d[k] = 1.0;
                }
            }
        }
        for _ in 0..720 {
            with_return.step(3600.0, &zero, &zero, &zero);
            without.step(3600.0, &zero, &zero, &zero);
        }
        let bottom = with_return.grid.bottom_cells()[0].unwrap();
        let n_with = with_return.n[bottom];
        let n_without = without.n[bottom];
        assert!(
            n_with > n_without + 0.3,
            "benthic remineralization must raise bottom N: {n_with} vs {n_without}"
        );
        let total = |m: &BioModel| -> f64 {
            [&m.n, &m.p1, &m.p2, &m.z, &m.d].iter().map(|f| f.iter().sum::<f64>()).sum()
        };
        assert!(
            total(&with_return) > total(&without),
            "returning buried N must retain more nutrient in the system"
        );
        let stats_with = with_return.stats();
        let stats_without = without.stats();
        assert!(stats_with.buried_n_kmol > 0.0, "a fraction is still permanently buried");
        assert!(
            stats_with.buried_n_kmol < stats_without.buried_n_kmol,
            "return must reduce permanent burial"
        );
    }

    #[test]
    fn layer_profile_reports_vertical_structure() {
        let mut model = BioModel::new(grid(2, 2, 4), BioParams::default());
        let plane = model.grid.plane;
        // 表層に P を集中させ、深層は少なくする。
        for k in 0..model.grid.len() {
            if model.grid.water[k] {
                let layer = k / plane;
                model.p1[k] = if layer == 0 { 2.0 } else { 0.05 };
                model.p2[k] = if layer == 0 { 1.0 } else { 0.02 };
            }
        }
        let profile = model.layer_profile();
        assert_eq!(profile.len(), 4);
        assert!(profile[0].mean_p > profile[3].mean_p, "surface P must exceed deep P");
        assert!((profile[0].mean_p - 3.0).abs() < 1.0e-6);
        assert!(profile[3].mean_n > profile[0].mean_n, "nutricline: deep N richer");
        assert!(profile[0].water_cells > 0);
        // DCM は表層が最大のとき 0 m。
        let stats = model.stats();
        assert_eq!(stats.dcm_depth_m, 0.0);
    }

    #[test]
    fn euphotic_depth_is_diagnosed_from_light_attenuation() {
        let mut model = BioModel::new(grid(2, 2, 4), BioParams::default());
        model.set_start_epoch(DEFAULT_START_EPOCH); // 夏の正午
        let zero = vec![0.0; model.grid.len()];
        model.step(1800.0, &zero, &zero, &zero);
        let stats = model.stats();
        assert!(
            stats.euphotic_depth_m > 0.0 && stats.euphotic_depth_m < 400.0,
            "daytime euphotic depth must be finite and shallow: {}",
            stats.euphotic_depth_m
        );
        // 夜（12時間後）は有光層なし。細かく刻んで生物時計を進める
        // （反応はステップ開始時刻の太陽幾何を使うため）。
        for _ in 0..24 {
            model.step(1800.0, &zero, &zero, &zero);
        }
        let night = model.stats();
        assert_eq!(night.euphotic_depth_m, 0.0, "night has no euphotic zone");
    }

    #[test]
    fn bio_clock_reports_epoch_and_daylight() {
        let g = grid(2, 2, 3);
        let len = g.len();
        let mut model = BioModel::new(g, BioParams::default());
        model.set_start_epoch(DEFAULT_START_EPOCH); // 7月1日 03:00Z = 138°E で正午頃
        let noon = model.stats();
        assert!(noon.is_daytime, "default epoch is local noon");
        assert!(noon.surface_par_w_m2 > 100.0, "summer noon PAR must be strong");
        assert!((noon.bio_epoch - DEFAULT_START_EPOCH).abs() < 1.0e-9);
        // 生物時間を 12 時間進めると夜になる。
        let zero = vec![0.0; len];
        model.step(43_200.0, &zero, &zero, &zero);
        let night = model.stats();
        assert!(!night.is_daytime, "12h later must be night");
        assert!((night.bio_epoch - DEFAULT_START_EPOCH - 43_200.0).abs() < 1.0e-6);
        assert!(night.surface_par_w_m2 < 1.0);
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
        assert!((west - 0.20_f32 as f64 * CHL_MG_TO_MMOL_N).abs() < 1.0e-9, "west surface must match obs");
        assert!((east - 2.00_f32 as f64 * CHL_MG_TO_MMOL_N).abs() < 1.0e-9, "east surface must match obs");
        assert!((east / west - 10.0).abs() < 1.0e-6, "observed 10x contrast must be preserved");
        let p_deep = model.p();
        let deep_ratio = p_deep[model.grid.plane] / west;
        assert!((deep_ratio - (-75.0_f64 / 70.0).exp()).abs() < 1.0e-9);
        assert!(model.n[5 * model.grid.plane] > 8.0);
        // 珪藻殻 Si は P1 の鏡像（Si:N 比）。
        let ratio = model.params.reaction.si_n_ratio;
        assert!((model.p1si[0] - ratio * model.p1[0]).abs() < 1.0e-12);
    }

    #[test]
    fn reset_restores_anchored_field_and_clear_anchor_returns_uniform() {
        let mut model = BioModel::new(grid(3, 3, 6), BioParams::default());
        let lon = vec![138.0, 138.1, 138.2];
        let lat = vec![34.0, 34.1, 34.2];
        model.anchor_surface_chl(&test_observation(), &lon, &lat);
        let anchored = model.p();
        let zero = vec![0.0; model.grid.len()];
        model.step(7200.0, &zero, &zero, &zero);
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
        let options = AnchorOptions {
            mg_to_mmol_n: 2.0 * CHL_MG_TO_MMOL_N,
            ..AnchorOptions::default()
        };
        model.anchor_surface_chl_with(&test_observation(), &lon, &lat, options);
        let p = model.p();
        assert!((p[0] - 0.20_f32 as f64 * 2.0 * CHL_MG_TO_MMOL_N).abs() < 1.0e-9);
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
