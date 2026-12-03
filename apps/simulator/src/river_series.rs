//! 河川 forcing の時系列（平年値と実観測の両対応）。
//!
//! 河川流入には2つのデータモードがある:
//!
//! - **平年値**: `RiverConfig.flow_m3_s` / `temperature_c` の固定値。
//! - **実観測時系列**: `RiverConfig.time_series_file` に CSV を指定すると、
//!   その時刻の流量・水温を線形補間して使う（固定値はフォールバック）。
//!
//! CSV 形式（1行目は列名、`#` 始まりはコメント）:
//!
//! ```text
//! time,flow_m3_s,temperature_c
//! 2019-09-01T00:00:00Z,48.0,15.2
//! 2019-09-02T00:00:00Z,52.0,15.0
//! ```
//!
//! `temperature_c` 列は任意（無ければ水温は設定値にフォールバック）。
//! 時刻は ISO-8601（UTC）。データは国土交通省 水文水質データベース等から
//! 手動でエクスポートしたものを使える。同データベースは公共データ利用規約
//! （第1.0版）で公開されているが、単純な REST API は無いため自動取得は
//! 行わず、エクスポートした CSV を読み込む方式とする（クロロフィル観測と
//! 同じ流儀）。これは forcing の入力であり、海流データ自体は改変しない。

use anyhow::{Context, Result, anyhow, ensure};
use std::fs;
use std::path::Path;

/// APIからデータを取得し、キャッシュファイルに保存する。
/// キャッシュが存在し、かつ有効期限内であればそれを使用する。
pub fn fetch_or_use_cache(
    api_url: &str,
    cache_file: &Path,
    max_age_seconds: u64,
) -> Result<String> {
    let _now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    if let Ok(metadata) = fs::metadata(cache_file) {
        if let Ok(modified) = metadata.modified() {
            if let Ok(age) = modified.duration_since(std::time::UNIX_EPOCH) {
                if age.as_secs() < max_age_seconds {
                    return fs::read_to_string(cache_file)
                        .with_context(|| format!("キャッシュファイルを読み込めません: {}", cache_file.display()));
                }
            }
        }
    }

    // APIから取得
    let response = ureq::get(api_url)
        .timeout(std::time::Duration::from_secs(10))
        .call()
        .with_context(|| format!("河川APIへのリクエストに失敗しました: {}", api_url))?;

    let text = response.into_string()
        .with_context(|| "河川APIのレスポンスを読み込めませんでした")?;

    // キャッシュディレクトリが存在することを確認
    if let Some(parent) = cache_file.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("キャッシュディレクトリを作成できません: {}", parent.display()))?;
    }

    fs::write(cache_file, &text)
        .with_context(|| format!("キャッシュファイルに書き込めません: {}", cache_file.display()))?;

    Ok(text)
}

/// 暦日付 → UNIX エポックからの日数（Howard Hinnant の days_from_civil）。
/// `observation_pipeline::civil_date_from_days` の逆変換。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// ISO-8601 文字列を UNIX エポック秒へ変換する。
///
/// 対応形式: `YYYY-MM-DD`、`YYYY-MM-DDTHH:MM:SSZ`、`YYYY-MM-DD HH:MM:SS`。
/// 時刻は UTC とみなす（末尾 `Z`/`z` は許容）。暦として不正な日付は None。
pub fn parse_iso8601_to_epoch(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() { return None; }
    let (date, time) = match text.split_once(['T', ' ']) {
        Some((d, t)) => (d, Some(t)),
        None => (text, None),
    };
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() { return None; }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) { return None; }
    let mut seconds = days_from_civil(year, month, day) as f64 * 86_400.0;
    if let Some(time) = time {
        let time = time.trim().trim_end_matches(['Z', 'z']);
        if time.is_empty() { return Some(seconds); }
        let mut tp = time.split(':');
        let hour: f64 = tp.next()?.parse().ok()?;
        let minute: f64 = tp.next().unwrap_or("0").parse().ok()?;
        let second: f64 = tp.next().unwrap_or("0").parse().ok()?;
        if !(0.0..24.0).contains(&hour) || !(0.0..60.0).contains(&minute)
            || !(0.0..60.0).contains(&second) { return None; }
        seconds += hour * 3600.0 + minute * 60.0 + second;
    }
    Some(seconds)
}

/// 河川流量・水温の時系列。時刻はエポック秒で狭義単調増加。
#[derive(Clone, Debug)]
pub struct RiverSeries {
    times: Vec<f64>,
    flow: Vec<f64>,
    temp: Vec<f64>,
}

impl RiverSeries {
    /// `time,flow_m3_s[,temperature_c]` 形式の CSV を解析する。
    pub fn from_csv(text: &str) -> Result<Self> {
        let mut lines = text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        let header = lines.next().ok_or_else(|| anyhow!("河川時系列CSVが空です"))?;
        let columns: Vec<&str> = header.split(',').map(|c| c.trim()).collect();
        let column_of = |name: &str| columns.iter().position(|c| c.eq_ignore_ascii_case(name));
        let time_col = column_of("time")
            .ok_or_else(|| anyhow!("河川時系列CSVに time 列がありません（列: {}）", columns.join(",")))?;
        let flow_col = column_of("flow_m3_s")
            .ok_or_else(|| anyhow!("河川時系列CSVに flow_m3_s 列がありません"))?;
        let temp_col = column_of("temperature_c");
        let mut rows: Vec<(f64, f64, f64)> = Vec::new();
        for (index, line) in lines.enumerate() {
            let row: Vec<&str> = line.split(',').map(|c| c.trim()).collect();
            let time_text = row.get(time_col).copied().unwrap_or("");
            let time = parse_iso8601_to_epoch(time_text)
                .ok_or_else(|| anyhow!("{}行目: 時刻を解析できません: {time_text}", index + 2))?;
            let flow_text = row.get(flow_col).copied().unwrap_or("");
            let flow: f64 = flow_text.parse()
                .map_err(|_| anyhow!("{}行目: 流量を解析できません: {flow_text}", index + 2))?;
            ensure!(flow.is_finite() && flow >= 0.0,
                "{}行目: 流量は0以上の有限値にしてください: {flow_text}", index + 2);
            let temp = match temp_col.and_then(|c| row.get(c)).copied() {
                Some(t) if !t.is_empty() && t != "NaN" => t.parse::<f64>()
                    .map_err(|_| anyhow!("{}行目: 水温を解析できません: {t}", index + 2))?,
                _ => f64::NAN,
            };
            rows.push((time, flow, temp));
        }
        ensure!(!rows.is_empty(), "河川時系列CSVにデータ行がありません");
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        for pair in rows.windows(2) {
            ensure!(pair[0].0 < pair[1].0, "河川時系列CSVに重複する時刻があります");
        }
        Ok(Self {
            times: rows.iter().map(|r| r.0).collect(),
            flow: rows.iter().map(|r| r.1).collect(),
            temp: rows.iter().map(|r| r.2).collect(),
        })
    }

    /// 時刻 `t`（エポック秒）の流量・水温を線形補間する。
    /// 範囲外は端点固定。水温が無い場合は NaN を返す（呼び出し側がフォールバック）。
    pub fn sample(&self, t: f64) -> (f64, f64) {
        let n = self.times.len();
        if n == 0 { return (f64::NAN, f64::NAN); }
        if n == 1 || t <= self.times[0] { return (self.flow[0], self.temp[0]); }
        if t >= self.times[n - 1] { return (self.flow[n - 1], self.temp[n - 1]); }
        let upper = self.times.partition_point(|&x| x < t).clamp(1, n - 1);
        let lower = upper - 1;
        let span = self.times[upper] - self.times[lower];
        let w = if span > 0.0 { (t - self.times[lower]) / span } else { 0.0 };
        let flow = self.flow[lower] + w * (self.flow[upper] - self.flow[lower]);
        let temp = if self.temp[lower].is_finite() && self.temp[upper].is_finite() {
            self.temp[lower] + w * (self.temp[upper] - self.temp[lower])
        } else {
            f64::NAN
        };
        (flow, temp)
    }

    pub fn len(&self) -> usize { self.times.len() }
    pub fn is_empty(&self) -> bool { self.times.is_empty() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_from_civil_inverts_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2019, 9, 2), 18_141);
        assert_eq!(days_from_civil(2025, 12, 31), 20_453);
    }

    #[test]
    fn parses_iso8601_date_and_datetime() {
        assert_eq!(parse_iso8601_to_epoch("1970-01-01"), Some(0.0));
        assert_eq!(parse_iso8601_to_epoch("2019-09-02T00:00:00Z"), Some(18_141.0 * 86_400.0));
        let noon = parse_iso8601_to_epoch("2019-09-02T12:30:00Z").unwrap();
        assert!((noon - (18_141.0 * 86_400.0 + 45_000.0)).abs() < 1.0e-6);
        assert_eq!(parse_iso8601_to_epoch("2019-13-01"), None);
        assert_eq!(parse_iso8601_to_epoch("not-a-date"), None);
    }

    const CSV: &str = "# river gauge export\n\
time,flow_m3_s,temperature_c\n\
2019-09-01T00:00:00Z,40.0,14.0\n\
2019-09-03T00:00:00Z,60.0,16.0\n";

    #[test]
    fn interpolates_midpoint_and_clamps_endpoints() {
        let series = RiverSeries::from_csv(CSV).unwrap();
        assert_eq!(series.len(), 2);
        let t0 = parse_iso8601_to_epoch("2019-09-01T00:00:00Z").unwrap();
        let mid = parse_iso8601_to_epoch("2019-09-02T00:00:00Z").unwrap();
        let (flow, temp) = series.sample(mid);
        assert!((flow - 50.0).abs() < 1.0e-9, "midpoint flow must be 50, got {flow}");
        assert!((temp - 15.0).abs() < 1.0e-9);
        // Before the first sample -> first value; after the last -> last value.
        assert_eq!(series.sample(t0 - 86_400.0).0, 40.0);
        assert_eq!(series.sample(t0 + 10.0 * 86_400.0).0, 60.0);
    }

    #[test]
    fn temperature_column_is_optional() {
        let csv = "time,flow_m3_s\n2019-09-01T00:00:00Z,40.0\n2019-09-02T00:00:00Z,50.0\n";
        let series = RiverSeries::from_csv(csv).unwrap();
        let mid = parse_iso8601_to_epoch("2019-09-01T12:00:00Z").unwrap();
        let (flow, temp) = series.sample(mid);
        assert!((flow - 45.0).abs() < 1.0e-9);
        assert!(temp.is_nan(), "missing temperature must fall back (NaN)");
    }

    #[test]
    fn rejects_duplicate_times_and_bad_flow() {
        let dup = "time,flow_m3_s\n2019-09-01T00:00:00Z,40.0\n2019-09-01T00:00:00Z,50.0\n";
        assert!(RiverSeries::from_csv(dup).is_err());
        let neg = "time,flow_m3_s\n2019-09-01T00:00:00Z,-5.0\n";
        assert!(RiverSeries::from_csv(neg).is_err());
        assert!(RiverSeries::from_csv("time,flow_m3_s\n").is_err());
    }

    #[test]
    fn sorts_unsorted_rows() {
        let csv = "time,flow_m3_s\n2019-09-03T00:00:00Z,60.0\n2019-09-01T00:00:00Z,40.0\n";
        let series = RiverSeries::from_csv(csv).unwrap();
        let t0 = parse_iso8601_to_epoch("2019-09-01T00:00:00Z").unwrap();
        assert_eq!(series.sample(t0).0, 40.0);
    }
}
