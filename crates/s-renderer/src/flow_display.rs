//! 流線・断面の表示スタイル（色分け・深度バンド・湧昇抽出）。
//!
//! ここにある設定はすべて「表示のみ」で、ソルバーや入力データには
//! 一切影響しない。湧昇（鉛直流 w）の観察を目的に、
//! - 色分けモード（中性 / 水温偏差 / 鉛直流 / 流速）
//! - 深度バンド（この深さ帯の流線だけ描く）
//! - 鉛直流しきい値による抽出（上昇のみ、も可能）
//! - 鉛直移動の表示強調（軌跡の見た目だけを変え、物理は変えない）
//! を提供する。

/// 表示領域（経度帯・緯度帯）[度]。
///
/// 「この範囲だけ表示する」という水平方向の切り出し。表示専用で、
/// 計算領域・入力データは変更しない。既定は全世界（フィルタなし）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeoRegion {
    /// 経度帯 (西端, 東端) [°E]。
    pub lon: (f32, f32),
    /// 緯度帯 (南端, 北端) [°N]。
    pub lat: (f32, f32),
}

impl GeoRegion {
    /// フィルタなし（全世界）。
    pub fn full() -> Self {
        Self { lon: (-180.0, 180.0), lat: (-90.0, 90.0) }
    }

    /// 領域が実質的に全世界か（フィルタの短絡用）。
    pub fn is_full(&self) -> bool {
        self.lon.0 <= -180.0 && self.lon.1 >= 180.0 && self.lat.0 <= -90.0 && self.lat.1 >= 90.0
    }

    /// その地点が領域内か（端を含む）。
    pub fn contains(&self, longitude: f64, latitude: f64) -> bool {
        if !longitude.is_finite() || !latitude.is_finite() {
            return false;
        }
        longitude >= self.lon.0 as f64
            && longitude <= self.lon.1 as f64
            && latitude >= self.lat.0 as f64
            && latitude <= self.lat.1 as f64
    }
}

impl Default for GeoRegion {
    fn default() -> Self {
        Self::full()
    }
}

/// 流線・粒子の色分けモード。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowColorMode {
    /// 流向トレーサー（従来のシアン一色）。
    Neutral,
    /// 水温偏差＋上昇/下降のハイライト（従来の温度可視化）。
    Temperature,
    /// 鉛直流 w の発散カラー（上昇=暖色 / 下降=寒色）。湧昇観察用。
    Vertical,
    /// 水平流速の大きさ（遅い=青 → 速い=赤）。
    Speed,
    /// 水塊の起源深度（浅い起源=黄 / 深い起源=紫）。
    /// 深い起源の水が浅い層に現れていれば、それが湧昇の直接の証拠。
    OriginDepth,
    /// 表層プランクトン（植物プランクトン P）の濃度。
    /// 低い=暗青緑 → 高い=黄緑。湧昇域のブルームと表層流の対応を見る。
    Plankton,
    /// 塩分濃度 (PSU)。
    /// 低い=青 → 中間=白 → 高い=赤。色範囲（min/max）を実海水の塩分に
    /// 合わせて狭めることで、河川流入による淡水プルームの拡散を観察する。
    Salinity,
}

/// 流線表示のスタイル設定。すべて表示専用。
#[derive(Clone, Copy, Debug)]
pub struct FlowDisplayOptions {
    pub color_mode: FlowColorMode,
    /// 描画する深度帯 (浅い側, 深い側) [m, 正が下向き]。
    pub depth_band: (f32, f32),
    /// |w| がこの値 [m/s] 以上の線分だけ描く。0 で抽出オフ。
    pub vertical_gate_mps: f32,
    /// しきい値を「上昇流のみ」に限定する（w >= gate）。
    pub upward_only: bool,
    /// 鉛直移動の表示倍率。軌跡の見た目だけを強調する（物理は不変）。
    pub vertical_boost: f32,
    /// 流速カラーの基準値 [m/s]（この流速で最大色）。
    pub speed_reference_mps: f32,
    /// 鉛直流カラーの基準値 [m/s]（この |w| で最大色）。
    pub vertical_reference_mps: f32,
    /// 起源深度カラーの基準深度 [m]（この深さで最深色）。
    pub origin_reference_depth_m: f32,
    /// プランクトンカラーの基準濃度 [mmol/m³]（この濃度で最大色）。
    pub plankton_reference_mmol: f32,
    /// プランクトン抽出しきい値 [mmol/m³]。この濃度以上の線分だけ描く。0 でオフ。
    pub plankton_gate_mmol: f32,
    /// 塩分カラー範囲の下限 [PSU]（淡水側=青）。
    /// 実海水（約34 PSU）との差が小さい淡水プルームでも、範囲を狭めて
    /// コントラストを集中させれば色変化としてはっきり見える。表示専用。
    pub salinity_min_psu: f32,
    /// 塩分カラー範囲の上限 [PSU]（海水側=赤）。
    pub salinity_max_psu: f32,
    /// 塩分抽出しきい値 [PSU]。この濃度以下の線分だけ描く（淡水プルーム観察用）。0 でオフ。
    pub salinity_gate_psu: f32,
    /// 表示領域（この経度帯・緯度帯の流線だけ描く）。既定は全世界。
    pub region: GeoRegion,
}

impl Default for FlowDisplayOptions {
    fn default() -> Self {
        Self {
            color_mode: FlowColorMode::Neutral,
            depth_band: (0.0, f32::MAX),
            vertical_gate_mps: 0.0,
            upward_only: false,
            vertical_boost: 1.0,
            speed_reference_mps: 1.0,
            vertical_reference_mps: 0.002,
            origin_reference_depth_m: 4000.0,
            plankton_reference_mmol: 1.0,
            plankton_gate_mmol: 0.0,
            salinity_min_psu: 30.0,
            salinity_max_psu: 34.5,
            salinity_gate_psu: 0.0,
            region: GeoRegion::full(),
        }
    }
}

impl FlowDisplayOptions {
    /// その深度・鉛直流の点が現在のフィルタを通過するか。
    pub fn passes(&self, depth_m: f32, w_mps: f32) -> bool {
        if !depth_m.is_finite() || !w_mps.is_finite() {
            return false;
        }
        if depth_m < self.depth_band.0 || depth_m > self.depth_band.1 {
            return false;
        }
        let gate = self.vertical_gate_mps.max(0.0);
        if gate > 0.0 {
            if self.upward_only {
                return w_mps >= gate;
            }
            return w_mps.abs() >= gate;
        }
        true
    }

    /// 位置（経度・緯度）も含めてフィルタを通過するか。
    /// 表示領域・深度バンド・湧昇抽出をまとめて判定する。
    pub fn passes_geo(&self, longitude: f32, latitude: f32, depth_m: f32, w_mps: f32) -> bool {
        self.region.contains(longitude as f64, latitude as f64)
            && self.passes(depth_m, w_mps)
    }

    /// プランクトン抽出（ブルームのみ表示）を通過するか。
    /// しきい値 0 で常に true（抽出オフ）。
    pub fn passes_plankton(&self, p_mmol: f32) -> bool {
        let gate = self.plankton_gate_mmol.max(0.0);
        gate <= 0.0 || (p_mmol.is_finite() && p_mmol >= gate)
    }

    /// 塩分抽出（淡水プルームのみ表示）を通過するか。
    /// しきい値 0 で常に true（抽出オフ）。
    pub fn passes_salinity(&self, s_psu: f32) -> bool {
        let gate = self.salinity_gate_psu.max(0.0);
        gate <= 0.0 || (s_psu.is_finite() && s_psu <= gate)
    }
}

const NEUTRAL_GRAY: [f32; 3] = [0.62, 0.68, 0.72];
const UPWELLING_HOT: [f32; 3] = [1.0, 0.30, 0.05];
const DOWNWELLING_COLD: [f32; 3] = [0.10, 0.45, 1.0];

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// 鉛直流の発散カラー。上昇(w>0)=暖色、下降(w<0)=寒色、ほぼゼロ=灰。
/// `reference_mps` で ±1 に正規化される。
pub fn vertical_color(w_mps: f32, reference_mps: f32) -> [f32; 3] {
    let reference = reference_mps.max(1.0e-9);
    let t = (w_mps / reference).clamp(-1.0, 1.0);
    if t >= 0.0 {
        lerp3(NEUTRAL_GRAY, UPWELLING_HOT, t)
    } else {
        lerp3(NEUTRAL_GRAY, DOWNWELLING_COLD, -t)
    }
}

/// 流速カラー（遅い=深青 → シアン → 黄 → 赤=速い）。
pub fn speed_color(speed_mps: f32, reference_mps: f32) -> [f32; 3] {
    let t = (speed_mps / reference_mps.max(1.0e-9)).clamp(0.0, 1.0);
    thermal_ramp(t)
}

/// 水塊の起源深度カラー（浅い=暖黄 → 深い=紫）。
///
/// 粒子の「開始点の深さ」で色を固定する。深い起源（紫）の軌跡が
/// 浅い層まで上がって見えれば、深海から水が湧き上がっていることが
/// 一目でわかる。`reference_depth_m` で最深色に正規化される。
pub fn origin_depth_color(depth_m: f32, reference_depth_m: f32) -> [f32; 3] {
    let t = (depth_m / reference_depth_m.max(1.0)).clamp(0.0, 1.0);
    lerp3([1.0, 0.88, 0.40], [0.45, 0.20, 0.95], t)
}

/// 絶対水温などの 0..1 スカラー用サーマルランプ。
pub fn thermal_color(t01: f32) -> [f32; 3] {
    thermal_ramp(t01.clamp(0.0, 1.0))
}

/// 植物プランクトン濃度カラー（低い=ティール → 中=明るい緑 → 高い=鮮黄色）。
///
/// 湧昇で栄養塩が供給された域のブルームを目立たせるための専用ランプ。
/// 青い海を背景にしたときも見やすいよう、低い濃度でも視認性を確保し、
/// 高濃度では明るく暖色寄りに変化する。`reference_mmol` で最大色に正規化される。
pub fn plankton_color(p_mmol: f32, reference_mmol: f32) -> [f32; 3] {
    let t = (p_mmol / reference_mmol.max(1.0e-6)).clamp(0.0, 1.0);
    const STOPS: [(f32, [f32; 3]); 4] = [
        (0.00, [0.08, 0.32, 0.48]),  // 暗めのティール（青い海でも見える）
        (0.30, [0.10, 0.60, 0.55]),  // 青緑
        (0.65, [0.30, 0.85, 0.25]),  // 明るい緑
        (1.00, [0.95, 0.95, 0.15]),  // 鮮やかな黄
    ];
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let span = (t1 - t0).max(1.0e-9);
            return lerp3(c0, c1, (t - t0) / span);
        }
    }
    STOPS[STOPS.len() - 1].1
}

/// 砕屑物（デトリタス D）濃度カラー（低い=暗褐 → 高い=琥珀）。
///
/// 沈降する有機物の鉛直構造を断面カーテンで見るための専用ランプ。
/// プランクトン（緑）と区別できる暖色系。`reference_mmol` で正規化。
pub fn detritus_color(d_mmol: f32, reference_mmol: f32) -> [f32; 3] {
    let t = (d_mmol / reference_mmol.max(1.0e-6)).clamp(0.0, 1.0);
    const STOPS: [(f32, [f32; 3]); 3] = [
        (0.00, [0.10, 0.07, 0.05]),
        (0.50, [0.45, 0.28, 0.10]),
        (1.00, [0.95, 0.70, 0.25]),
    ];
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let span = (t1 - t0).max(1.0e-9);
            return lerp3(c0, c1, (t - t0) / span);
        }
    }
    STOPS[STOPS.len() - 1].1
}

/// 溶存栄養塩 N 濃度カラー（低い=暗紺 → 高い=シアン→白）。
///
/// 深層に蓄積した栄養塩と、湧昇で表層へ上がる供給を断面で見るため。
/// `reference_mmol` で正規化（深層 ~30 mmol/m³ が目安）。
pub fn nutrient_color(n_mmol: f32, reference_mmol: f32) -> [f32; 3] {
    let t = (n_mmol / reference_mmol.max(1.0e-6)).clamp(0.0, 1.0);
    const STOPS: [(f32, [f32; 3]); 3] = [
        (0.00, [0.03, 0.06, 0.16]),
        (0.55, [0.05, 0.45, 0.75]),
        (1.00, [0.75, 0.95, 1.00]),
    ];
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let span = (t1 - t0).max(1.0e-9);
            return lerp3(c0, c1, (t - t0) / span);
        }
    }
    STOPS[STOPS.len() - 1].1
}

/// 溶存ケイ酸 Si 濃度カラー（低い=暗紫 → 高い=ティール→白）。
///
/// 珪藻の殻形成に使うケイ酸の鉛直分布（N より深い nutricline）を見るため。
/// `reference_mmol` で正規化（深層 ~90 mmol/m³ が目安）。
pub fn silicate_color(si_mmol: f32, reference_mmol: f32) -> [f32; 3] {
    let t = (si_mmol / reference_mmol.max(1.0e-6)).clamp(0.0, 1.0);
    const STOPS: [(f32, [f32; 3]); 3] = [
        (0.00, [0.08, 0.04, 0.14]),
        (0.55, [0.10, 0.50, 0.55]),
        (1.00, [0.80, 0.98, 0.95]),
    ];
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let span = (t1 - t0).max(1.0e-9);
            return lerp3(c0, c1, (t - t0) / span);
        }
    }
    STOPS[STOPS.len() - 1].1
}

/// 塩分カラー（淡水=青 → 混合=白 → 海水=赤）。
///
/// `min_psu`..`max_psu` の範囲で色を割り当てる。外洋の塩分（約34 PSU）と
/// 河川淡水（約0 PSU）の差は、プルームが希釈されると 30–34 PSU 程度の
/// 小さな差になるため、範囲を狭めてコントラストを集中させることが重要。
/// 範囲が逆転・退化している場合も安全に正規化する（表示専用）。
pub fn salinity_color(s_psu: f32, min_psu: f32, max_psu: f32) -> [f32; 3] {
    let lo = min_psu.min(max_psu);
    let hi = min_psu.max(max_psu);
    let span = (hi - lo).max(0.05);
    let t = ((s_psu - lo) / span).clamp(0.0, 1.0);
    const FRESH: [f32; 3] = [0.10, 0.45, 1.00];
    const MIXED: [f32; 3] = [0.96, 0.97, 0.98];
    const SALTY: [f32; 3] = [0.92, 0.22, 0.12];
    if t <= 0.5 {
        lerp3(FRESH, MIXED, t * 2.0)
    } else {
        lerp3(MIXED, SALTY, (t - 0.5) * 2.0)
    }
}

fn thermal_ramp(t: f32) -> [f32; 3] {
    const STOPS: [(f32, [f32; 3]); 4] = [
        (0.00, [0.08, 0.18, 0.50]),
        (0.35, [0.00, 0.75, 0.95]),
        (0.70, [0.95, 0.85, 0.20]),
        (1.00, [0.95, 0.25, 0.10]),
    ];
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let span = (t1 - t0).max(1.0e-9);
            return lerp3(c0, c1, (t - t0) / span);
        }
    }
    STOPS[STOPS.len() - 1].1
}

/// 従来の温度可視化カラー（水温偏差＋上昇/下降ハイライト）。
/// anomaly は (水温 - 領域平均) / 4 を [-1,1] にクランプした値。
pub fn temperature_anomaly_color(anomaly: f32, w_mps: f32) -> [f32; 3] {
    if w_mps > 0.015 {
        [0.15, 1.0, 0.45] // 局所的な上昇
    } else if w_mps < -0.015 {
        [0.95, 0.35, 0.12] // 局所的な下降
    } else if anomaly >= 0.0 {
        [1.0, 0.35 + 0.45 * (1.0 - anomaly), 0.08] // 暖水偏差
    } else {
        [0.10, 0.45 + 0.35 * (1.0 + anomaly), 1.0] // 冷水偏差
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_band_and_gate_filter_points() {
        let options = FlowDisplayOptions {
            depth_band: (100.0, 500.0),
            vertical_gate_mps: 0.001,
            upward_only: true,
            ..Default::default()
        };
        assert!(options.passes(250.0, 0.002));
        assert!(!options.passes(50.0, 0.002), "shallower than band");
        assert!(!options.passes(600.0, 0.002), "deeper than band");
        assert!(!options.passes(250.0, -0.002), "downward rejected in upward-only mode");
        assert!(!options.passes(250.0, 0.0005), "below gate");
        let both = FlowDisplayOptions {
            upward_only: false,
            ..options
        };
        assert!(both.passes(250.0, -0.002), "downward allowed when not upward-only");
        let off = FlowDisplayOptions {
            vertical_gate_mps: 0.0,
            ..options
        };
        assert!(off.passes(250.0, 0.0), "gate 0 disables extraction");
    }

    #[test]
    fn geo_region_filters_points_and_full_region_passes_everything() {
        let options = FlowDisplayOptions {
            region: GeoRegion { lon: (138.0, 138.5), lat: (34.0, 34.5) },
            ..Default::default()
        };
        assert!(options.passes_geo(138.25, 34.25, 100.0, 0.0));
        assert!(options.passes_geo(138.0, 34.0, 100.0, 0.0), "edges are inclusive");
        assert!(!options.passes_geo(138.6, 34.25, 100.0, 0.0), "east of region");
        assert!(!options.passes_geo(138.25, 33.9, 100.0, 0.0), "south of region");
        assert!(!options.passes_geo(f32::NAN, 34.25, 100.0, 0.0), "non-finite rejected");
        let full = FlowDisplayOptions::default();
        assert!(full.region.is_full());
        assert!(full.passes_geo(0.0, 0.0, 100.0, 0.0));
        // 領域と深度バンドは AND で効く。
        let both = FlowDisplayOptions {
            depth_band: (0.0, 200.0),
            ..options
        };
        assert!(both.passes_geo(138.25, 34.25, 100.0, 0.0));
        assert!(!both.passes_geo(138.25, 34.25, 500.0, 0.0), "out of depth band");
        assert!(!both.passes_geo(138.6, 34.25, 100.0, 0.0), "out of region");
    }

    #[test]
    fn vertical_color_is_diverging_and_saturates() {
        let up = vertical_color(0.002, 0.002);
        let down = vertical_color(-0.002, 0.002);
        let zero = vertical_color(0.0, 0.002);
        assert!(up[0] > up[2], "upwelling must be warm");
        assert!(down[2] > down[0], "downwelling must be cold");
        assert_eq!(zero, NEUTRAL_GRAY);
        assert_eq!(vertical_color(0.01, 0.002), up, "saturates at reference");
    }

    #[test]
    fn speed_ramp_runs_blue_to_red() {
        let slow = speed_color(0.0, 1.0);
        let fast = speed_color(1.0, 1.0);
        assert!(slow[2] > slow[0]);
        assert!(fast[0] > fast[2]);
        assert_eq!(speed_color(2.0, 1.0), fast, "clamped at reference");
    }

    #[test]
    fn origin_color_runs_shallow_warm_to_deep_purple() {
        let shallow = origin_depth_color(0.0, 3750.0);
        let deep = origin_depth_color(3750.0, 3750.0);
        assert!(shallow[0] > shallow[2], "shallow origin must be warm");
        assert!(deep[2] > deep[0], "deep origin must be purple");
        assert_eq!(origin_depth_color(99999.0, 3750.0), deep, "clamped at reference");
        let middle = origin_depth_color(1875.0, 3750.0);
        assert!(middle[0] > deep[0] && middle[0] < shallow[0], "monotonic ramp");
    }

    #[test]
    fn plankton_ramp_runs_dark_to_bright_green() {
        let low = plankton_color(0.0, 1.0);
        let high = plankton_color(1.0, 1.0);
        assert!(high[1] > low[1], "bloom must be brighter green");
        assert!(high[0] > low[0], "bloom shifts toward yellow");
        assert_eq!(plankton_color(9.0, 1.0), high, "clamped at reference");
        let mid = plankton_color(0.5, 1.0);
        assert!(mid[1] > low[1] && mid[1] < high[1], "monotonic green channel");
    }

    #[test]
    fn salinity_ramp_runs_blue_through_white_to_red() {
        let fresh = salinity_color(30.0, 30.0, 34.5);
        let mixed = salinity_color(32.25, 30.0, 34.5);
        let salty = salinity_color(34.5, 30.0, 34.5);
        assert!(fresh[2] > fresh[0], "freshwater must be blue");
        assert!(salty[0] > salty[2], "seawater must be red");
        assert!(mixed[0] > 0.9 && mixed[1] > 0.9 && mixed[2] > 0.9, "midpoint is near white");
        assert_eq!(salinity_color(0.0, 30.0, 34.5), fresh, "clamped below range");
        assert_eq!(salinity_color(99.0, 30.0, 34.5), salty, "clamped above range");
        // 範囲が逆転しても安全に正規化される。
        assert_eq!(salinity_color(31.0, 34.5, 30.0), salinity_color(31.0, 30.0, 34.5));
        // 退化範囲（min==max）でもパニックしない。
        let degenerate = salinity_color(34.0, 34.0, 34.0);
        assert!(degenerate.iter().all(|c| c.is_finite()));
    }

    #[test]
    fn salinity_gate_extracts_freshwater_only() {
        let options = FlowDisplayOptions { salinity_gate_psu: 33.0, ..Default::default() };
        assert!(options.passes_salinity(31.5));
        assert!(!options.passes_salinity(34.2), "salty water hidden");
        assert!(!options.passes_salinity(f32::NAN));
        let off = FlowDisplayOptions::default();
        assert!(off.passes_salinity(34.5), "gate 0 disables extraction");
        assert!((off.salinity_max_psu - off.salinity_min_psu) > 0.0, "default range is non-degenerate");
    }

    #[test]
    fn plankton_gate_extracts_blooms_only() {
        let options = FlowDisplayOptions { plankton_gate_mmol: 0.5, ..Default::default() };
        assert!(options.passes_plankton(0.8));
        assert!(!options.passes_plankton(0.2), "below threshold hidden");
        assert!(!options.passes_plankton(f32::NAN));
        let off = FlowDisplayOptions::default();
        assert!(off.passes_plankton(0.0), "gate 0 disables extraction");
    }

    #[test]
    fn detritus_nutrient_silicate_ramps_run_dark_to_bright() {
        // 砕屑物: 暗褐 → 琥珀（暖色・プランクトン緑と区別）。
        let d_low = detritus_color(0.0, 1.0);
        let d_high = detritus_color(1.0, 1.0);
        assert!(d_high[0] > d_low[0] && d_high[1] > d_low[1]);
        assert_eq!(detritus_color(9.0, 1.0), d_high, "clamped at reference");
        // 栄養塩: 暗紺 → シアン→白（青み増加）。
        let n_low = nutrient_color(0.0, 30.0);
        let n_high = nutrient_color(30.0, 30.0);
        assert!(n_high[2] > n_low[2] && n_high[1] > n_low[1]);
        // ケイ酸: 暗紫 → ティール→白。
        let si_low = silicate_color(0.0, 90.0);
        let si_high = silicate_color(90.0, 90.0);
        assert!(si_high[1] > si_low[1] && si_high[2] > si_low[2]);
        // 中間値は単調（明度が増える）。
        let lum = |c: [f32; 3]| c[0] + c[1] + c[2];
        assert!(lum(detritus_color(0.5, 1.0)) > lum(d_low));
        assert!(lum(nutrient_color(15.0, 30.0)) > lum(n_low));
        assert!(lum(silicate_color(45.0, 90.0)) > lum(si_low));
    }
}
