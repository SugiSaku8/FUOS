//! 衛星海色クロロフィル a 観測（表層アンカー）。
//!
//! NOAA CoastWatch ERDDAP（MODIS-Aqua L3 SMI 4km, science quality）の
//! クロロフィル a 濃度 [mg/m³] を SOS 形式 CSV として読み込み、NPZ モデルの
//! 表層初期場を**実観測でアンカー**する。海流データ・ソルバーは変更しない。
//!
//! ファイル形式（`runs/<case>/observations/chl_*.csv`）:
//! ```text
//! # source=... / time=... / window=...   ← メタデータ（任意）
//! lon,137.4375,137.4792,...              ← 経度（昇順）
//! 33.8542,0.173,NaN,...                  ← 緯度（昇順）ごとに1行
//! ```
//! `NaN` は欠測（陸または雲）。欠測はサンプル時に
//! 「有効角の距離逆数加重 → 最近傍有効セル（≤ 半径）→ 背景値」の順で補う。
//! 補完は表示・初期化のためだけで、ファイルの観測値は書き換えない。

/// クロロフィル a [mg/m³] → 植物プランクトン窒素 [mmol N/m³] 換算係数。
///
/// C:Chl = 50 g/g（中緯度沿岸の代表値）と Redfield C:N = 106:16 より
/// 50/12 × 16/106 ≈ 0.629。**換算は仮定**であり観測そのものではない。
pub const CHL_MG_TO_MMOL_N: f64 = 0.629;

/// 観測が得られない水柱のフォールバック クロロフィル [mg/m³]。
/// 黒潮沖の貧栄養背景（この海域の実観測でも沖側 ~0.1 mg/m³）。
pub const CHL_BACKGROUND_MG_M3: f64 = 0.10;

/// クロロフィル [mg/m³] → 植物プランクトン窒素 [mmol N/m³] 換算係数を
/// C:Chl 比 [g/g] から導く（Redfield C:N = 106:16, 炭素原子量 12）。
///
/// **換算は仮定**であり観測そのものではない。C:Chl は光環境・種組成で
/// 20–100 程度変動するため、設定ファイルで変更できるようにする。
pub fn chl_conversion_from_c_chl(c_chl_g_g: f64) -> f64 {
    c_chl_g_g / 12.0 * 16.0 / 106.0
}

/// 観測アンカーのオプション（設定ファイルから供給される）。
///
/// 既定値は従来のハードコード値と同一なので、オプションを指定しない
/// 呼び出しの挙動は変わらない。
#[derive(Clone, Copy, Debug)]
pub struct AnchorOptions {
    /// クロロフィル → mmol N/m³ 換算係数（仮定）。
    pub mg_to_mmol_n: f64,
    /// 観測が得られない水柱のフォールバック [mg/m³]。
    pub background_mg_m3: f64,
    /// 雲ギャップを最近傍有効セルで補う半径 [度]。
    pub nearest_radius_deg: f64,
}

impl Default for AnchorOptions {
    fn default() -> Self {
        Self {
            mg_to_mmol_n: CHL_MG_TO_MMOL_N,
            background_mg_m3: CHL_BACKGROUND_MG_M3,
            nearest_radius_deg: 0.75,
        }
    }
}

/// 表層クロロフィル観測の格子場（[lat][lon] row-major, NaN = 欠測）。
#[derive(Clone, Debug)]
pub struct ChlObservation {
    /// 経度軸（昇順・度）。
    pub longitude: Vec<f64>,
    /// 緯度軸（昇順・度）。
    pub latitude: Vec<f64>,
    /// クロロフィル a [mg/m³]。`values[y * nx + x]`、NaN = 欠測。
    pub values: Vec<f32>,
    /// データセット名（例: NOAA CoastWatch ERDDAP erdMH1chla8day）。
    pub source: String,
    /// 代表時刻（ISO, 例: 2019-09-02T00:00:00Z）。
    pub time: String,
    /// 合成期間などの注記（例: 2019-08-29..2019-09-05）。
    pub window: String,
}

impl ChlObservation {
    /// SOS 形式 CSV を解析する。
    pub fn from_sos_csv(text: &str) -> Result<Self, String> {
        let mut source = String::new();
        let mut time = String::new();
        let mut window = String::new();
        let mut longitude: Vec<f64> = Vec::new();
        let mut latitude: Vec<f64> = Vec::new();
        let mut values: Vec<f32> = Vec::new();

        for (line_no, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(comment) = line.strip_prefix('#') {
                if let Some((key, value)) = comment.trim().split_once('=') {
                    match key.trim() {
                        "source" => source = value.trim().to_owned(),
                        "time" => time = value.trim().to_owned(),
                        "window" => window = value.trim().to_owned(),
                        _ => {}
                    }
                }
                continue;
            }
            let mut cells = line.split(',');
            let head = cells.next().unwrap_or("").trim();
            if head == "lon" {
                if !longitude.is_empty() {
                    return Err(format!("{}行目: lon 行が重複しています", line_no + 1));
                }
                for cell in cells {
                    let value: f64 = cell
                        .trim()
                        .parse()
                        .map_err(|_| format!("{}行目: 経度を解析できません: {cell}", line_no + 1))?;
                    longitude.push(value);
                }
                if longitude.len() < 2 {
                    return Err("経度は2点以上必要です".to_owned());
                }
                if !longitude.windows(2).all(|pair| pair[1] > pair[0]) {
                    return Err("経度軸は昇順である必要があります".to_owned());
                }
                continue;
            }
            if longitude.is_empty() {
                return Err(format!("{}行目: lon 行より前にデータ行があります", line_no + 1));
            }
            let lat: f64 = head
                .parse()
                .map_err(|_| format!("{}行目: 緯度を解析できません: {head}", line_no + 1))?;
            if let Some(&last) = latitude.last() {
                if lat <= last {
                    return Err("緯度軸は昇順である必要があります".to_owned());
                }
            }
            let row: Vec<&str> = cells.collect();
            if row.len() != longitude.len() {
                return Err(format!(
                    "{}行目: 値の数が経度数と一致しません（{} != {}）",
                    line_no + 1,
                    row.len(),
                    longitude.len()
                ));
            }
            for cell in row {
                let cell = cell.trim();
                if cell.eq_ignore_ascii_case("nan") || cell.is_empty() {
                    values.push(f32::NAN);
                } else {
                    let value: f32 = cell
                        .parse()
                        .map_err(|_| format!("{}行目: 値を解析できません: {cell}", line_no + 1))?;
                    // 負値は物理的に無効なので欠測扱い。
                    values.push(if value.is_finite() && value >= 0.0 { value } else { f32::NAN });
                }
            }
            latitude.push(lat);
        }
        if longitude.len() < 2 || latitude.len() < 2 {
            return Err("経度・緯度とも2点以上の格子が必要です".to_owned());
        }
        Ok(Self { longitude, latitude, values, source, time, window })
    }

    #[inline]
    pub fn width(&self) -> usize {
        self.longitude.len()
    }

    #[inline]
    pub fn height(&self) -> usize {
        self.latitude.len()
    }

    /// 有効（欠測でない）セルの割合 0..1。
    pub fn valid_fraction(&self) -> f32 {
        if self.values.is_empty() {
            return 0.0;
        }
        let valid = self.values.iter().filter(|v| v.is_finite()).count();
        valid as f32 / self.values.len() as f32
    }

    /// 指定地点のクロロフィル [mg/m³] を補間して返す。
    ///
    /// 軸範囲外・近傍が全て欠測なら None（呼び出し側が `nearest` へ）。
    /// 4角が有効なら双線形、一部欠測なら有効角の距離逆数加重。
    pub fn sample(&self, lon: f64, lat: f64) -> Option<f32> {
        let (ix, tx) = bracket(&self.longitude, lon)?;
        let (iy, ty) = bracket(&self.latitude, lat)?;
        let nx = self.width();
        // (値, 双線形重み, その角までの距離成分)。
        let corners = [
            (self.values[iy * nx + ix], (1.0 - tx) * (1.0 - ty), (tx, ty)),
            (self.values[iy * nx + ix + 1], tx * (1.0 - ty), (1.0 - tx, ty)),
            (self.values[(iy + 1) * nx + ix], (1.0 - tx) * ty, (tx, 1.0 - ty)),
            (self.values[(iy + 1) * nx + ix + 1], tx * ty, (1.0 - tx, 1.0 - ty)),
        ];
        let valid: Vec<_> = corners.iter().filter(|(v, _, _)| v.is_finite()).collect();
        if valid.is_empty() {
            return None;
        }
        if valid.len() == 4 {
            let value = corners.iter().map(|(v, w, _)| *v as f64 * w).sum::<f64>();
            return Some(value as f32);
        }
        // 一部欠測: 有効角までの距離逆数で加重する（欠測角は使わない）。
        let mut weight_sum = 0.0_f64;
        let mut value_sum = 0.0_f64;
        for (v, _, (dx, dy)) in valid {
            let d2 = dx * dx + dy * dy;
            let weight = 1.0 / (d2 + 1.0e-9);
            weight_sum += weight;
            value_sum += *v as f64 * weight;
        }
        Some((value_sum / weight_sum) as f32)
    }

    /// 最近傍の有効セル値を返す（半径 `max_radius_deg` 以内・度）。
    /// 雲ギャップの補完用。全セル走査だが初期化時にしか呼ばれない。
    pub fn nearest(&self, lon: f64, lat: f64, max_radius_deg: f64) -> Option<f32> {
        let nx = self.width();
        let mut best: Option<(f64, f32)> = None;
        for (iy, &y) in self.latitude.iter().enumerate() {
            for (ix, &x) in self.longitude.iter().enumerate() {
                let value = self.values[iy * nx + ix];
                if !value.is_finite() {
                    continue;
                }
                let d2 = (x - lon) * (x - lon) + (y - lat) * (y - lat);
                if best.map(|(d, _)| d2 < d).unwrap_or(true) {
                    best = Some((d2, value));
                }
            }
        }
        best.filter(|(d2, _)| *d2 <= max_radius_deg * max_radius_deg).map(|(_, v)| v)
    }
}

/// 昇順軸上で value を挟む区間 (左index, 0..1 の位置) を返す。範囲外は None。
fn bracket(axis: &[f64], value: f64) -> Option<(usize, f64)> {
    let first = *axis.first()?;
    let last = *axis.last()?;
    if value < first || value > last || axis.len() < 2 {
        return None;
    }
    let upper = axis.partition_point(|&x| x < value);
    let i0 = upper.saturating_sub(1).min(axis.len() - 2);
    let span = axis[i0 + 1] - axis[i0];
    let t = if span > 0.0 { ((value - axis[i0]) / span).clamp(0.0, 1.0) } else { 0.0 };
    Some((i0, t))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# source=test dataset\n# time=2019-09-02T00:00:00Z\n# window=2019-08-29..2019-09-05\nlon,138.0,138.1,138.2\n34.0,0.10,0.20,0.30\n34.1,0.20,NaN,0.40\n34.2,0.30,0.40,0.50\n";

    #[test]
    fn parses_axes_metadata_and_nan() {
        let obs = ChlObservation::from_sos_csv(SAMPLE).unwrap();
        assert_eq!(obs.width(), 3);
        assert_eq!(obs.height(), 3);
        assert_eq!(obs.source, "test dataset");
        assert_eq!(obs.time, "2019-09-02T00:00:00Z");
        assert!(obs.values[4].is_nan(), "center must stay missing in the file");
        assert!((obs.valid_fraction() - 8.0 / 9.0).abs() < 1.0e-6);
    }

    #[test]
    fn bilinear_interpolation_of_valid_corners() {
        let obs = ChlObservation::from_sos_csv(SAMPLE).unwrap();
        // 左下ブロック (138.0..138.1, 34.0..34.1) の角は 0.1,0.2,0.2,NaN → 欠測あり。
        // 右下ブロック (138.1..138.2, 34.1..34.2) は NaN,0.4,0.4,0.5 → 欠測あり。
        // 上段ブロック (138.0..138.1, 34.0..34.1) を全部有効な塊で作って確認する。
        let full = ChlObservation::from_sos_csv(
            "lon,138.0,138.1\n34.0,0.10,0.30\n34.1,0.30,0.50\n",
        )
        .unwrap();
        let center = full.sample(138.05, 34.05).unwrap();
        assert!((center - 0.30).abs() < 1.0e-6, "bilinear center = mean of corners");
        let corner = full.sample(138.0, 34.0).unwrap();
        assert!((corner - 0.10).abs() < 1.0e-6);
        assert!(obs.sample(137.0, 34.0).is_none(), "outside axes must be None");
    }

    #[test]
    fn missing_corner_uses_weighted_valid_corners() {
        let obs = ChlObservation::from_sos_csv(SAMPLE).unwrap();
        // (138.05, 34.05) は対称点。有効角 0.10,0.20,0.20 の加重平均。
        let value = obs.sample(138.05, 34.05).unwrap();
        assert!(value.is_finite());
        assert!((0.10..=0.20).contains(&value), "must stay within valid corner range: {value}");
        // 欠測セル (138.1, 34.1) の真上では、近い有効角（0.20 同士）が
        // 遠い角（0.10）より強く効くこと（距離逆数加重の向きの検証）。
        let value = obs.sample(138.1, 34.1).unwrap();
        assert!(value.is_finite());
        assert!(value > 0.15, "nearer valid corners (0.20) must dominate the far one (0.10): {value}");
    }

    #[test]
    fn nearest_valid_within_radius_and_none_outside() {
        let obs = ChlObservation::from_sos_csv(SAMPLE).unwrap();
        let value = obs.nearest(138.1, 34.1, 0.2).unwrap();
        assert!(value.is_finite());
        assert!(obs.nearest(150.0, 40.0, 0.75).is_none(), "far away must be None");
        let all_missing = ChlObservation::from_sos_csv(
            "lon,138.0,138.1\n34.0,NaN,NaN\n34.1,NaN,NaN\n",
        )
        .unwrap();
        assert!(all_missing.sample(138.05, 34.05).is_none());
        assert!(all_missing.nearest(138.05, 34.05, 1.0).is_none());
    }

    #[test]
    fn rejects_ragged_rows_and_descending_axes() {
        assert!(ChlObservation::from_sos_csv("lon,138.0,138.1\n34.0,0.1\n34.1,0.1,0.2\n").is_err());
        assert!(ChlObservation::from_sos_csv("lon,138.1,138.0\n34.0,0.1,0.2\n34.1,0.1,0.2\n").is_err());
        assert!(ChlObservation::from_sos_csv("lon,138.0,138.1\n34.1,0.1,0.2\n34.0,0.1,0.2\n").is_err());
        assert!(ChlObservation::from_sos_csv("34.0,0.1,0.2\n").is_err());
    }

    #[test]
    fn conversion_factor_matches_redfield_derivation() {
        let derived = 50.0 / 12.0 * 16.0 / 106.0;
        assert!((CHL_MG_TO_MMOL_N - derived).abs() < 1.0e-3);
        assert!((chl_conversion_from_c_chl(50.0) - derived).abs() < 1.0e-12);
        // C:Chl を変えると換算も比例して変わる（設定ファイル用の仮定係数）。
        assert!((chl_conversion_from_c_chl(100.0) - 2.0 * derived).abs() < 1.0e-12);
    }

    #[test]
    fn anchor_options_default_matches_legacy_constants() {
        let options = AnchorOptions::default();
        assert_eq!(options.mg_to_mmol_n, CHL_MG_TO_MMOL_N);
        assert_eq!(options.background_mg_m3, CHL_BACKGROUND_MG_M3);
        assert_eq!(options.nearest_radius_deg, 0.75);
    }
}
