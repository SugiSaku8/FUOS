//! 設定ファイル駆動の衛星クロロフィル取得（HYCOM の `get --hycom` と同じ流儀）。
//!
//! `cargo run -p simulator -- get --chlorophyll` が
//! `input.observations.chlorophyll`（ERDDAP endpoint・変数・時刻・領域）
//! から griddap CSV クエリを組み立て、curl で取得して SOS 形式 CSV
//! （`ChlObservation::from_sos_csv` が読む形式）へ変換・保存する。
//!
//! - 取得は表示専用の診断入力。ソルバー・海流データは変更しない。
//! - サーバーが返した座標・値の文字列をそのまま保持する（丸め・改変なし）。
//! - 欠測は `NaN` のまま保存し、補完は読み込み側のサンプル時のみ。
//! - 既存ファイルは再利用（再取得は `--force`）。HYCOM と同じ挙動。

use anyhow::{Context, Result, anyhow, ensure};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::config::{ChlorophyllInputConfig, Config};

/// `get --chlorophyll` の本体。設定領域・時刻の ERDDAP CSV を取得して保存する。
pub fn download_chlorophyll(config: &Config, force: bool) -> Result<()> {
    let chl = config.input.observations.chlorophyll.as_ref().ok_or_else(|| anyhow!(
        "クロロフィル取得には input.observations.chlorophyll 設定が必要です（apps/simulator/config/simulator.json）"
    ))?;
    ensure!(chl.enabled, "input.observations.chlorophyll.enabled=false のため取得をスキップします");
    let output = config.resolve(config.chlorophyll_output_path(chl));
    if output.is_file() && fs::metadata(&output)?.len() > 0 && !force {
        println!("[CHL] 既存データを再利用: {} (再取得は --force)", output.display());
        report_observation_file(&output)?;
        return Ok(());
    }
    let time = chl.time.as_deref().ok_or_else(|| anyhow!(
        "input.observations.chlorophyll.time を設定してください（例: 2019-09-02T00:00:00Z）。\
         8日合成データセットは合成の代表時刻を指定します。"
    ))?;
    let region = config.chlorophyll_region(chl)?;
    let url = erddap_query_url(chl, time, region);
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    println!("[CHL] 公開ERDDAPから対象領域を取得します: {}", url);
    println!("[CHL] 要求時刻: {} / 領域 lon {:.4}..{:.4}, lat {:.4}..{:.4}",
        time, region.0, region.1, region.2, region.3);

    // HYCOM と同じ curl 起動パターン。HTTP 400/500 でも応答本文を
    // エラーメッセージに出せるよう、本文は一時ファイルへ残す。
    let tmp = output.with_extension("csv.download.tmp");
    let status_file = output.with_extension("http_status.tmp");
    let status_handle = fs::File::create(&status_file)?;
    let result = Command::new("curl")
        .args([
            "--location", "--show-error", "--progress-bar",
            "--connect-timeout", "20", "--max-time", "300",
            "--retry", "2", "--retry-delay", "2", "--output",
        ])
        .arg(&tmp)
        .arg("--write-out")
        .arg("%{http_code}")
        .arg(&url)
        .stdout(Stdio::from(status_handle))
        .status()
        .context("curlを起動できません。macOS標準環境またはHomebrewのcurlを確認してください")?;
    if !result.success() {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&status_file);
        return Err(anyhow!(
            "ERDDAPへのダウンロードが失敗しました（curl終了コード: {:?}）。接続・転送のタイムアウトはそれぞれ20秒・5分です。",
            result.code()
        ));
    }
    let status_text = fs::read_to_string(&status_file).unwrap_or_default().trim().to_string();
    let _ = fs::remove_file(&status_file);
    let body = fs::read_to_string(&tmp).unwrap_or_default();
    if status_text != "200" {
        let _ = fs::remove_file(&tmp);
        let snippet: String = body.chars().take(700).collect();
        return Err(anyhow!(
            "ERDDAP が HTTP {} を返しました。データセットID・変数名・時刻・領域を確認してください。サーバー応答: {}",
            status_text, snippet.replace('\n', " ")
        ));
    }
    let dataset = chl.erddap_url.trim_end_matches('/')
        .rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("chlorophyll");
    let meta = SosMeta {
        source: &format!("ERDDAP {dataset}"),
        url: chl.erddap_url.trim_end_matches('/'),
        doi: chl.doi.as_deref(),
        time,
        window: chl.window.as_deref(),
        query: &url,
        fetched_date: &today_utc_date(),
    };
    let sos = match erddap_csv_to_sos(&body, &chl.variable, &meta) {
        Ok(sos) => sos,
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            let snippet: String = body.chars().take(400).collect();
            return Err(anyhow!(
                "ERDDAP応答をSOS形式へ変換できません: {error}。応答先頭: {}",
                snippet.replace('\n', " ")
            ));
        }
    };
    // 保存前に読み込み側パーサでラウンドトリップ検証する。
    let observation = s_bio::ChlObservation::from_sos_csv(&sos)
        .map_err(|error| anyhow!("変換したSOS CSVを観測パーサで検証できません: {error}"))?;
    fs::write(&tmp, &sos)?;
    fs::rename(&tmp, &output)
        .with_context(|| format!("取得ファイルを保存できません: {}", output.display()))?;
    println!("[CHL] 保存完了: {} ({}×{} セル, 有効率 {:.1}%)",
        output.display(), observation.height(), observation.width(),
        observation.valid_fraction() * 100.0);
    println!("[CHL] 次回起動からこの観測で表層プランクトンをアンカーします（表示専用）。");
    Ok(())
}

/// 既存観測ファイルを解析して概要を表示する（再利用時の検証）。
fn report_observation_file(path: &Path) -> Result<()> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("観測ファイルを読めません: {}", path.display()))?;
    let observation = s_bio::ChlObservation::from_sos_csv(&text)
        .map_err(|error| anyhow!("観測ファイルを解析できません {}: {error}", path.display()))?;
    println!("[CHL] {}×{} セル, 有効率 {:.1}% / source={} / time={}",
        observation.height(), observation.width(),
        observation.valid_fraction() * 100.0, observation.source, observation.time);
    Ok(())
}

/// ERDDAP griddap の CSV クエリ URL を組み立てる。
/// 次元順は [time][latitude][longitude]（2D+時間データセットの標準）。
pub(crate) fn erddap_query_url(
    chl: &ChlorophyllInputConfig,
    time: &str,
    (lon_min, lon_max, lat_min, lat_max): (f64, f64, f64, f64),
) -> String {
    let base = chl.erddap_url.trim_end_matches('/');
    let encoded_time = time.replace(':', "%3A");
    let (lon_min, lon_max) = (coord_text(lon_min), coord_text(lon_max));
    let (lat_min, lat_max) = (coord_text(lat_min), coord_text(lat_max));
    format!(
        "{base}.csv?{}%5B({encoded_time})%5D%5B({lat_min}):({lat_max})%5D%5B({lon_min}):({lon_max})%5D",
        chl.variable
    )
}

/// クエリ URL の座標表記の浮動小数点ノイズ整形（小数4桁へ丸め・末尾ゼロ除去）。
///
/// `region + margin_deg` の加算では `35.349999999999994` のような 1e-14 程度の
/// ノイズが乗る。ERDDAP は最近傍の格子点へスナップするため、小数4桁（緯度で約11m）
/// への丸めは取得結果に影響しない。これは URL 表記のみの整形で、サーバー応答の
/// 座標・値の文字列には一切触れない（そちらは丸め・改変なしで保存する）。
fn coord_text(value: f64) -> String {
    let rounded = (value * 1.0e4).round() / 1.0e4;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded }; // -0.0 を正規化
    format!("{rounded}")
}

/// SOS CSV に書き込むメタデータ。
pub(crate) struct SosMeta<'a> {
    pub source: &'a str,
    pub url: &'a str,
    pub doi: Option<&'a str>,
    pub time: &'a str,
    pub window: Option<&'a str>,
    pub query: &'a str,
    pub fetched_date: &'a str,
}

/// ERDDAP griddap CSV（time,latitude,longitude,<variable> 形式）を
/// SOS 観測 CSV へ変換する。
///
/// - 1行目は列名、2行目は単位。列順は列名で判定する。
/// - 座標と値はサーバーの文字列をそのまま保持する（丸め・改変なし）。
/// - 完全な矩形格子（全 lat×lon の組み合わせ）でなければエラー。
/// - 複数時刻が混ざっていたらエラー（単一時刻スライスを要求する）。
pub(crate) fn erddap_csv_to_sos(text: &str, variable: &str, meta: &SosMeta<'_>) -> Result<String> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header = lines.next().ok_or_else(|| anyhow!("ERDDAP応答が空です"))?;
    let columns: Vec<&str> = header.split(',').map(|c| c.trim()).collect();
    let column_of = |name: &str| columns.iter().position(|c| c.eq_ignore_ascii_case(name));
    let lat_col = column_of("latitude").ok_or_else(|| anyhow!("ERDDAP応答に latitude 列がありません"))?;
    let lon_col = column_of("longitude").ok_or_else(|| anyhow!("ERDDAP応答に longitude 列がありません"))?;
    let val_col = column_of(variable)
        .ok_or_else(|| anyhow!("ERDDAP応答に変数 {variable} の列がありません（列: {}）", columns.join(",")))?;
    let time_col = column_of("time");
    let _units = lines.next().ok_or_else(|| anyhow!("ERDDAP応答に単位行がありません"))?;

    // (lat, lon) → (座標文字列, 値文字列)。文字列はサーバーの表記を保持。
    let mut lat_labels: BTreeMap<OrdF64, String> = BTreeMap::new();
    let mut lon_labels: BTreeMap<OrdF64, String> = BTreeMap::new();
    let mut cells: BTreeMap<OrdF64, BTreeMap<OrdF64, String>> = BTreeMap::new();
    let mut seen_time: Option<String> = None;
    for (index, line) in lines.enumerate() {
        let row: Vec<&str> = line.split(',').map(|c| c.trim()).collect();
        let get = |col: usize| -> Result<&str> {
            row.get(col).copied().filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("データ行 {} に列 {} がありません: {line}", index + 3, col))
        };
        let lat_text = get(lat_col)?;
        let lon_text = get(lon_col)?;
        let value_text = get(val_col)?;
        let lat: f64 = lat_text.parse().map_err(|_| anyhow!("緯度を解析できません: {lat_text}"))?;
        let lon: f64 = lon_text.parse().map_err(|_| anyhow!("経度を解析できません: {lon_text}"))?;
        ensure!(lat.is_finite() && lon.is_finite(), "座標が有限値ではありません: {lat_text},{lon_text}");
        if value_text != "NaN" {
            let value: f64 = value_text.parse()
                .map_err(|_| anyhow!("値を解析できません: {value_text}"))?;
            ensure!(value.is_finite(), "値が有限値ではありません: {value_text}");
        }
        if let Some(time_col) = time_col {
            let time_text = get(time_col)?.to_string();
            if let Some(first) = &seen_time {
                ensure!(first == &time_text,
                    "複数時刻のデータが混ざっています（{first} と {time_text}）。単一時刻を指定してください");
            } else {
                seen_time = Some(time_text);
            }
        }
        let (lat_key, lon_key) = (OrdF64(lat), OrdF64(lon));
        lat_labels.entry(lat_key).or_insert_with(|| lat_text.to_string());
        lon_labels.entry(lon_key).or_insert_with(|| lon_text.to_string());
        let row_map = cells.entry(lat_key).or_default();
        ensure!(row_map.insert(lon_key, value_text.to_string()).is_none(),
            "同じ座標 ({lat_text},{lon_text}) が重複しています");
    }
    ensure!(lat_labels.len() >= 2 && lon_labels.len() >= 2,
        "観測格子は経度・緯度とも2点以上必要です（{}×{}）", lat_labels.len(), lon_labels.len());
    for (lat, row) in &cells {
        ensure!(row.len() == lon_labels.len(),
            "ERDDAP応答が完全な矩形格子ではありません（lat={} の行は {} 列 / 期待 {} 列）",
            lat.0, row.len(), lon_labels.len());
    }

    let mut out = String::new();
    out.push_str("# SOS surface chlorophyll observation (satellite ocean color)\n");
    out.push_str(&format!("# source={}\n", meta.source));
    out.push_str(&format!("# url={}\n", meta.url));
    if let Some(doi) = meta.doi {
        out.push_str(&format!("# doi={doi}\n"));
    }
    out.push_str(&format!("# time={}\n", meta.time));
    if let Some(window) = meta.window {
        out.push_str(&format!("# window={window}\n"));
    }
    out.push_str("# units=mg m-3\n");
    out.push_str("# layout=first row 'lon,<longitudes ascending>'; then one row per latitude ascending: '<lat>,<values>'; NaN=missing (land or cloud)\n");
    out.push_str(&format!("# query={}\n", meta.query));
    out.push_str(&format!("# fetched={} (downloaded by `get --chlorophyll`)\n", meta.fetched_date));
    out.push_str("lon,");
    out.push_str(&lon_labels.values().cloned().collect::<Vec<_>>().join(","));
    out.push('\n');
    for (lat, row) in &cells {
        out.push_str(&lat_labels[lat]);
        for lon in lon_labels.keys() {
            out.push(',');
            out.push_str(&row[lon]);
        }
        out.push('\n');
    }
    Ok(out)
}

/// f64 の全順序キー（BTreeMap 用・NaN は上で排除済み）。
#[derive(Clone, Copy, PartialEq)]
struct OrdF64(f64);
impl Eq for OrdF64 {}
impl PartialOrd for OrdF64 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> { Some(self.cmp(other)) }
}
impl Ord for OrdF64 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering { self.0.total_cmp(&other.0) }
}

/// UTC の今日の日付（YYYY-MM-DD）。外部クレートなしで暦変換する。
fn today_utc_date() -> String {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    civil_date_from_days((seconds / 86_400) as i64)
}

/// UNIX エポックからの日数 → 暦日付（Howard Hinnant の civil_from_days）。
fn civil_date_from_days(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 { year += 1; }
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> SosMeta<'static> {
        SosMeta {
            source: "ERDDAP test",
            url: "https://example.com/erddap/griddap/test",
            doi: Some("10.1234/test"),
            time: "2019-09-02T00:00:00Z",
            window: Some("2019-08-29..2019-09-05"),
            query: "https://example.com/query",
            fetched_date: "2026-12-01",
        }
    }

    const ERDDAP: &str = "time,latitude,longitude,chlorophyll\n\
UTC,degrees_north,degrees_east,mg m-3\n\
2019-09-02T00:00:00Z,34.1,138.0,0.20\n\
2019-09-02T00:00:00Z,34.0,138.2,0.30\n\
2019-09-02T00:00:00Z,34.0,138.0,0.10\n\
2019-09-02T00:00:00Z,34.1,138.1,NaN\n\
2019-09-02T00:00:00Z,34.0,138.1,0.15\n\
2019-09-02T00:00:00Z,34.1,138.2,0.40\n";

    #[test]
    fn erddap_csv_to_sos_pivots_unsorted_rows_and_keeps_nan() {
        let sos = erddap_csv_to_sos(ERDDAP, "chlorophyll", &meta()).unwrap();
        let obs = s_bio::ChlObservation::from_sos_csv(&sos).unwrap();
        assert_eq!(obs.width(), 3);
        assert_eq!(obs.height(), 2);
        assert_eq!(obs.longitude, vec![138.0, 138.1, 138.2]);
        assert_eq!(obs.latitude, vec![34.0, 34.1]);
        // 値はサーバーの文字列をそのまま保持（0.15 は f32 で厳密に近い）。
        assert!((obs.values[0] - 0.10).abs() < 1.0e-7);
        assert!((obs.values[1] - 0.15).abs() < 1.0e-7);
        assert!(obs.values[4].is_nan(), "NaN must stay missing in the file");
        assert_eq!(obs.source, "ERDDAP test");
        assert_eq!(obs.time, "2019-09-02T00:00:00Z");
        assert!(sos.contains("# doi=10.1234/test"));
        assert!(sos.contains("# window=2019-08-29..2019-09-05"));
        assert!(sos.contains("# query=https://example.com/query"));
    }

    #[test]
    fn erddap_csv_to_sos_accepts_reordered_columns() {
        let reordered = "longitude,chlorophyll,latitude,time\n\
degrees_east,mg m-3,degrees_north,UTC\n\
138.0,0.10,34.0,2019-09-02T00:00:00Z\n\
138.1,0.15,34.0,2019-09-02T00:00:00Z\n\
138.0,0.20,34.1,2019-09-02T00:00:00Z\n\
138.1,0.25,34.1,2019-09-02T00:00:00Z\n";
        let sos = erddap_csv_to_sos(reordered, "chlorophyll", &meta()).unwrap();
        let obs = s_bio::ChlObservation::from_sos_csv(&sos).unwrap();
        assert_eq!(obs.width(), 2);
        assert!((obs.values[3] - 0.25).abs() < 1.0e-7);
    }

    #[test]
    fn erddap_csv_to_sos_rejects_incomplete_grid_and_duplicates() {
        let missing = "time,latitude,longitude,chlorophyll\n\
UTC,degrees_north,degrees_east,mg m-3\n\
2019-09-02T00:00:00Z,34.0,138.0,0.10\n\
2019-09-02T00:00:00Z,34.0,138.1,0.15\n\
2019-09-02T00:00:00Z,34.1,138.0,0.20\n";
        assert!(erddap_csv_to_sos(missing, "chlorophyll", &meta()).is_err());
        let duplicate = "time,latitude,longitude,chlorophyll\n\
UTC,degrees_north,degrees_east,mg m-3\n\
2019-09-02T00:00:00Z,34.0,138.0,0.10\n\
2019-09-02T00:00:00Z,34.0,138.0,0.11\n\
2019-09-02T00:00:00Z,34.1,138.0,0.20\n\
2019-09-02T00:00:00Z,34.1,138.1,0.25\n\
2019-09-02T00:00:00Z,34.0,138.1,0.15\n";
        assert!(erddap_csv_to_sos(duplicate, "chlorophyll", &meta()).is_err());
    }

    #[test]
    fn erddap_csv_to_sos_rejects_multiple_times_and_unknown_variable() {
        let two_times = ERDDAP.replace("2019-09-02T00:00:00Z,34.1,138.2,0.40",
            "2019-09-10T00:00:00Z,34.1,138.2,0.40");
        assert!(erddap_csv_to_sos(&two_times, "chlorophyll", &meta()).is_err());
        assert!(erddap_csv_to_sos(ERDDAP, "not_a_variable", &meta()).is_err());
        assert!(erddap_csv_to_sos("", "chlorophyll", &meta()).is_err());
    }

    #[test]
    fn erddap_query_url_encodes_time_and_brackets() {
        let chl = ChlorophyllInputConfig::default();
        let url = erddap_query_url(&chl, "2019-09-02T00:00:00Z", (137.45, 139.45, 33.85, 35.35));
        assert_eq!(url, "https://coastwatch.pfeg.noaa.gov/erddap/griddap/erdMH1chla8day.csv?\
chlorophyll%5B(2019-09-02T00%3A00%3A00Z)%5D%5B(33.85):(35.35)%5D%5B(137.45):(139.45)%5D");
    }

    #[test]
    fn erddap_query_url_rounds_coordinate_noise_for_display() {
        let chl = ChlorophyllInputConfig::default();
        // 35.3 + 0.05 などの加算ノイズ（35.349999999999994）が URL に漏れない。
        let url = erddap_query_url(&chl, "2019-09-02T00:00:00Z",
            (137.5 - 0.05, 139.4 + 0.05, 33.9 - 0.05, 35.3 + 0.05));
        assert!(url.contains("%5B(33.85):(35.35)%5D"), "lat noise must be rounded: {url}");
        assert!(url.contains("%5B(137.45):(139.45)%5D"), "lon noise must be rounded: {url}");
        assert!(!url.contains("35.349999"), "raw f64 noise must not leak into the URL: {url}");
        // 5桁目は4桁へ丸める（ERDDAP は最近傍格子点へスナップするので取得結果に影響しない）。
        let url = erddap_query_url(&chl, "2019-09-02T00:00:00Z", (138.123456, 139.4, 33.9, 35.3));
        assert!(url.contains("%5B(138.1235):(139.4)%5D"), "5th decimal rounds to 4: {url}");
    }

    #[test]
    fn civil_date_from_days_matches_known_dates() {
        assert_eq!(civil_date_from_days(0), "1970-01-01");
        // 2019-09-02 はエポックから 18141 日。
        assert_eq!(civil_date_from_days(18_141), "2019-09-02");
        assert_eq!(civil_date_from_days(20_453), "2025-12-31");
    }
}
