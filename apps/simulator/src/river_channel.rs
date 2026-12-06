//! 実河道データ（OpenStreetMap）の取得・読み込み・表示メッシュ生成。
//!
//! 陸地に描く河川を「河口から内陸への直線」ではなく、実際の蛇行・分流を
//! 持つ河道中心線として描くための表示専用データ。
//!
//! - 取得: `cargo run -p simulator -- get --river-channels` が Overpass API
//!   から `simulation.rivers` の各河川（日本語名 / `osm_name`）の
//!   waterway relation（main_stream / side_stream）と名前付き way を取得し、
//!   連鎖・簡略化して `render.river_channels_file`
//!   （既定 `data/rivers/osm_channels.json`）へ保存する。
//! - 描画: 河道中心線を地形標高（GEBCO）にドレープした幅付きリボン
//!   （TriangleList）と岸線（LineList）として描く。幅は OSM の width タグ
//!   優先、無ければ河川別の假定値で上流へ細くなる（表示専用の近似）。
//!
//! 出典: © OpenStreetMap contributors（ODbL 1.0）。河道形状は実データだが、
//! 描画幅・色は表示専用のスタイライズであり、ソルバー・入力データは不変。

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use s_renderer::GeoConverter;
use s_renderer::flow::FlowVertex;
use s_renderer::flow_generator::Seafloor;

use crate::config::{Config, NetcdfRegionConfig, RiverConfig};

/// 河道ファイル全体（メタデータ＋河川ごとの中心線）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RiverChannelFile {
    /// データ出典（ODbL 表記を含む）。
    pub source: String,
    /// 取得時刻（ISO-8601 UTC）。
    pub fetched_at: String,
    /// 幅の假定など、表示上の注意書き。
    pub note: String,
    pub rivers: Vec<RiverChannel>,
}

/// 河川1本の実河道。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RiverChannel {
    /// 設定の river id（例: ooi_river）。
    pub id: String,
    /// 河川名（OSM の name タグ）。
    pub name: String,
    /// 河口 [経度, 緯度]。設定河口に最も近い本流端点。
    pub mouth: [f64; 2],
    /// 河口付近の代表河道幅 [m]（OSM width タグ優先・無ければ假定）。
    pub width_m: f64,
    /// 河道中心線 [経度, 緯度] の列。先頭が河口側。
    /// paths[0] が本流、以降は分流・側流路（あれば）。
    pub paths: Vec<Vec<[f64; 2]>>,
}

impl RiverChannel {
    /// 本流の概算延長 [km]（等距円筒近似）。
    pub fn length_km(&self) -> f64 {
        self.paths.first().map(|p| path_length_m(p) / 1000.0).unwrap_or(0.0)
    }

    /// 全中心線の点数。
    pub fn point_count(&self) -> usize {
        self.paths.iter().map(|p| p.len()).sum()
    }
}

/// 河道ファイルを読み込む（表示専用・失敗時は呼び出し側でフォールバック）。
pub fn load(path: &Path) -> Result<RiverChannelFile> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("河道ファイルを読み込めません: {}", path.display()))?;
    let file: RiverChannelFile = serde_json::from_str(&text)
        .with_context(|| format!("河道JSONを解析できません: {}", path.display()))?;
    ensure!(!file.rivers.is_empty(), "河道ファイルに河川がありません: {}", path.display());
    for river in &file.rivers {
        ensure!(!river.paths.is_empty(), "河道 {} に中心線がありません", river.id);
        for point in river.paths.iter().flatten() {
            ensure!(point[0].is_finite() && point[1].is_finite(), "河道 {} に不正な座標があります", river.id);
        }
    }
    Ok(file)
}

/// 設定から河道ファイルの保存・読み込みパスを決める。
pub fn channels_path(config: &Config) -> PathBuf {
    config.resolve(
        config.render.river_channels_file.clone()
            .unwrap_or_else(|| PathBuf::from("data/rivers/osm_channels.json")),
    )
}

/// 河川 id → OSM の日本語名（`osm_name` 設定が優先）。
pub fn osm_name(river: &RiverConfig) -> Option<String> {
    if let Some(name) = &river.osm_name {
        if !name.trim().is_empty() {
            return Some(name.trim().to_owned());
        }
    }
    let lower = river.id.to_ascii_lowercase();
    for (key, name) in [
        ("fuji", "富士川"),
        ("abe", "安倍川"),
        ("ooi", "大井川"),
        ("kano", "狩野川"),
        ("tenryu", "天竜川"),
    ] {
        if lower.contains(key) {
            return Some(name.to_owned());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 取得（Overpass API）
// ---------------------------------------------------------------------------

const OVERPASS_ENDPOINTS: &[&str] = &[
    "https://overpass-api.de/api/interpreter",
    "https://maps.mail.ru/osm/tools/overpass/api/interpreter",
    "https://overpass.kumi.systems/api/interpreter",
    "https://overpass.private.coffee/api/interpreter",
];

/// 実河道を取得して保存する（`get --river-channels`）。
///
/// 取得対象は設定の全河川（enabled を問わない・表示データなので）。
/// 既存ファイルは `--force` があるときだけ上書きする。
/// `--offline` で前回取得の生レスポンス（target/overpass_river_channels.json）
/// から再処理する（ネットワーク不安定時の再実行用）。
pub fn fetch_and_save(config: &Config, force: bool, offline: bool) -> Result<()> {
    let path = channels_path(config);
    if path.is_file() && !force && !offline {
        println!("河道ファイルは既にあります: {}（再取得は --force）", path.display());
        return Ok(());
    }
    let region = config.input.netcdf.as_ref().map(|nc| nc.region.clone()).unwrap_or_default();
    let mut targets: Vec<(String, String)> = Vec::new();
    for river in &config.simulation.rivers {
        match osm_name(river) {
            Some(name) => targets.push((river.id.clone(), name)),
            None => eprintln!(
                "警告: 河川 {} の OSM 名が不明です（simulation.rivers[].osm_name を設定してください）。スキップします。",
                river.id
            ),
        }
    }
    ensure!(!targets.is_empty(), "取得対象の河川がありません（simulation.rivers を設定してください）");

    let names: Vec<&str> = targets.iter().map(|(_, name)| name.as_str()).collect();
    // relation（main_stream の連結情報）と名前付き way の両方を領域内で取得。
    // relation メンバはダム湖を跨ぐ連結などを含むため本流の連続性が良い。
    // 分流・旧河道の選び分けは端点グラフ＋最短経路側で行う。
    let query = format!(
        "[out:json][timeout:150];(\
         relation[\"waterway\"=\"river\"][\"name\"~\"^({names})$\"]({s},{w},{n},{e});\
         way[\"waterway\"=\"river\"][\"name\"~\"^({names})$\"]({s},{w},{n},{e});\
         );out geom;",
        names = names.join("|"),
        s = region.latitude_min, w = region.longitude_min,
        n = region.latitude_max, e = region.longitude_max,
    );
    let raw_cache = config.workspace_root.join("target").join("overpass_river_channels.json");
    let body = if offline {
        std::fs::read_to_string(&raw_cache)
            .with_context(|| format!("オフライン再処理用の生レスポンスがありません: {}（先に一度取得してください）", raw_cache.display()))?
    } else {
        println!("Overpass API に実河道を問い合わせます: {}", names.join(" / "));
        let mut last_error: Option<String> = None;
        let mut body: Option<String> = None;
        for endpoint in OVERPASS_ENDPOINTS {
            let result = ureq::post(endpoint)
                .timeout(std::time::Duration::from_secs(200))
                .send_form(&[("data", query.as_str())])
                .map_err(|error| error.to_string())
                .and_then(|response| response.into_string().map_err(|error| error.to_string()));
            match result {
                Ok(text) if text.trim_start().starts_with('{') => { body = Some(text); break; }
                Ok(text) => {
                    // HTML エラーページなど JSON 以外は失敗として次の endpoint へ。
                    let head: String = text.chars().take(120).collect();
                    eprintln!("警告: {endpoint} が JSON 以外を返しました: {head}");
                    last_error = Some("JSON 以外のレスポンス".to_owned());
                }
                Err(error) => {
                    eprintln!("警告: {endpoint} に失敗しました: {error}");
                    last_error = Some(error);
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        let body = body.with_context(|| {
            format!("Overpass API から取得できません: {}", last_error.unwrap_or_else(|| "不明なエラー".to_owned()))
        })?;
        // 生レスポンスをキャッシュ（--offline 再処理用・git 管理外の target/）。
        if let Some(parent) = raw_cache.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&raw_cache, &body);
        body
    };

    let file = parse_overpass(&body, &targets, &region)
        .context("Overpass レスポンスから河道を組み立てられません")?;
    ensure!(!file.rivers.is_empty(), "対象河川の河道が OSM に見つかりませんでした");

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("保存ディレクトリを作成できません: {}", parent.display()))?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&file)?)
        .with_context(|| format!("河道ファイルを書き込めません: {}", path.display()))?;

    println!("実河道を保存しました: {}", path.display());
    for river in &file.rivers {
        println!(
            "  {} : 本流 {:.1} km / 中心線 {} 本 / {} 点 / 河口 {:.4}°E {:.4}°N / 幅 ~{:.0} m",
            river.name, river.length_km(), river.paths.len(), river.point_count(),
            river.mouth[0], river.mouth[1], river.width_m,
        );
    }
    println!("  出典: {}", file.source);
    println!("  河口座標を設定（simulation.rivers）に合わせると、注入位置と表示が一致します。");
    Ok(())
}

#[derive(Deserialize)]
struct OverpassResponse {
    #[serde(default)]
    elements: Vec<OverpassElement>,
}

#[derive(Deserialize)]
struct OverpassElement {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    tags: HashMap<String, String>,
    #[serde(default)]
    geometry: Vec<OverpassPoint>,
    #[serde(default)]
    members: Vec<OverpassMember>,
}

#[derive(Deserialize)]
struct OverpassMember {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    geometry: Vec<OverpassPoint>,
}

#[derive(Deserialize, Clone, Copy)]
struct OverpassPoint {
    lat: f64,
    lon: f64,
}

impl OverpassPoint {
    fn lonlat(self) -> [f64; 2] { [self.lon, self.lat] }
}

/// Overpass JSON から河道中心線を組み立てる（テスト可能な純関数）。
fn parse_overpass(
    body: &str,
    targets: &[(String, String)],
    region: &NetcdfRegionConfig,
) -> Result<RiverChannelFile> {
    let response: OverpassResponse = serde_json::from_str(body).context("Overpass JSON を解析できません")?;
    let mut rivers = Vec::new();
    for (id, name) in targets {
        // relation の main_stream（role 空を含む）を本流、side_stream を側流路に。
        let mut main_ways: Vec<Vec<[f64; 2]>> = Vec::new();
        let mut side_ways: Vec<Vec<[f64; 2]>> = Vec::new();
        let mut has_relation = false;
        for element in &response.elements {
            if element.kind != "relation" || element.tags.get("name").map(String::as_str) != Some(name.as_str()) {
                continue;
            }
            has_relation = true;
            for member in &element.members {
                if member.kind != "way" || member.geometry.len() < 2 {
                    continue;
                }
                let points: Vec<[f64; 2]> = member.geometry.iter().map(|p| p.lonlat()).collect();
                if member.role == "side_stream" || member.role == "side_channel" {
                    side_ways.push(points);
                } else {
                    main_ways.push(points);
                }
            }
        }
        // 名前付き way（relation が無い場合の本流候補。width タグもここから）。
        let mut named_ways: Vec<Vec<[f64; 2]>> = Vec::new();
        let mut widths: Vec<f64> = Vec::new();
        for element in &response.elements {
            if element.kind != "way" || element.tags.get("name").map(String::as_str) != Some(name.as_str()) {
                continue;
            }
            if element.geometry.len() >= 2 {
                named_ways.push(element.geometry.iter().map(|p| p.lonlat()).collect());
            }
            if let Some(width) = element.tags.get("width").and_then(|w| parse_width_tag(w)) {
                widths.push(width);
            }
        }
        if main_ways.is_empty() {
            main_ways = named_ways;
        }
        if main_ways.is_empty() {
            eprintln!("警告: {name} の河道が OSM にありません（relation={has_relation}）。スキップします。");
            continue;
        }

        // 本流: 端点グラフ＋河口からの最短経路で「ループの無い本流」を取り出す。
        // （網状流路のレンズを両方向に通って往復する貪欲連鎖のアーティファクトを避ける）
        let hint = targets_mouth_hint(id);
        let (main_path, extra_paths) = extract_main_channel(main_ways, region, hint);
        let Some(main_path) = main_path else {
            eprintln!("警告: {name} の本流が領域内にありません。スキップします。");
            continue;
        };
        let mut side_chains = prepare_chains(side_ways, region, 1.0);
        side_chains.extend(extra_paths);
        side_chains.sort_by(|a, b| path_length_m(b).total_cmp(&path_length_m(a)));

        // 本流は河口→上流へ定向済み。分流は河口側を先頭にする。
        let mouth = main_path[0];
        for chain in side_chains.iter_mut() {
            let head_dist = dist_m(chain[0], mouth);
            let tail_dist = dist_m(*chain.last().unwrap(), mouth);
            if tail_dist < head_dist {
                chain.reverse();
            }
        }
        let mut paths = vec![main_path];
        paths.extend(side_chains);
        paths.truncate(8); // 表示用の上限（本流＋主要分流）

        let width_m = median(&mut widths).unwrap_or_else(|| default_width_m(id));
        rivers.push(RiverChannel {
            id: id.clone(),
            name: name.clone(),
            mouth,
            width_m,
            paths,
        });
    }
    Ok(RiverChannelFile {
        source: "© OpenStreetMap contributors (ODbL 1.0) — Overpass API".to_owned(),
        fetched_at: now_iso8601(),
        note: "中心線は OSM の実河道。描画幅は width タグ優先・無ければ河川別の假定で上流へ細る（表示専用）。".to_owned(),
        rivers,
    })
}

/// 取得時の河口の近似位置（本流の向き付けのヒント・既知の河口付近）。
fn targets_mouth_hint(id: &str) -> [f64; 2] {
    let lower = id.to_ascii_lowercase();
    if lower.contains("fuji") { [138.63, 35.11] }
    else if lower.contains("abe") { [138.39, 34.93] }
    else if lower.contains("ooi") { [138.30, 34.76] }
    else if lower.contains("kano") { [138.86, 35.08] }
    else if lower.contains("tenryu") { [137.78, 34.68] }
    else { [138.4, 34.9] }
}

/// 河川別の假定河道幅 [m]（河口付近の低水路・砂州を含む幅のオーダー）。
fn default_width_m(id: &str) -> f64 {
    let lower = id.to_ascii_lowercase();
    if lower.contains("fuji") { 1000.0 }
    else if lower.contains("ooi") { 900.0 }
    else if lower.contains("abe") { 550.0 }
    else if lower.contains("kano") { 230.0 }
    else if lower.contains("tenryu") { 1200.0 }
    else { 250.0 }
}

/// way 列を端点共有で連鎖し、ギャップ橋渡し・クリップ・簡略化して
/// 最小延長以上の中心線だけ残す（分流・側流路用）。
fn prepare_chains(ways: Vec<Vec<[f64; 2]>>, region: &NetcdfRegionConfig, min_km: f64) -> Vec<Vec<[f64; 2]>> {
    let mut chains = chain_ways(ways);
    bridge_gaps(&mut chains, 0.004); // ~400 m までの欠落をつなぐ
    let mut prepared = Vec::new();
    for chain in chains {
        for segment in clip_to_region(&chain, region) {
            let simplified = simplify(&segment, 0.00025); // ~25 m
            if simplified.len() >= 2 && path_length_m(&simplified) >= min_km * 1000.0 {
                prepared.push(simplified);
            }
        }
    }
    prepared
}

/// way の端点グラフから本流中心線を取り出す（河口→上流・ループなし）。
///
/// 1. way を領域で切り、端点ノード間の辺として登録する。
/// 2. 端点（次数1）と近傍ノードの小さなギャップ（< ~400 m）を合成辺で
///    橋渡しする（OSM の分割・マッピング欠落対策）。
/// 3. 河口ヒントに最も近い端点を河口とし、到達可能な最も遠いノードへの
///    最短経路を本流とする。網状流路のレンズ（両端を共有する並行路）は
///    片側だけを通るので、往復アーティファクトが原理的に出ない。
/// 4. 本流に使われなかった辺は分流候補として返す（≥1 km）。
fn extract_main_channel(
    ways: Vec<Vec<[f64; 2]>>,
    region: &NetcdfRegionConfig,
    mouth_hint: [f64; 2],
) -> (Option<Vec<[f64; 2]>>, Vec<Vec<[f64; 2]>>) {
    fn intern(
        point: [f64; 2],
        nodes: &mut Vec<[f64; 2]>,
        index: &mut HashMap<(i64, i64), usize>,
    ) -> usize {
        let key = endpoint_key(point);
        if let Some(&id) = index.get(&key) {
            return id;
        }
        let id = nodes.len();
        nodes.push(point);
        index.insert(key, id);
        id
    }

    let mut nodes: Vec<[f64; 2]> = Vec::new();
    let mut index: HashMap<(i64, i64), usize> = HashMap::new();
    let mut edges: Vec<(usize, usize, Vec<[f64; 2]>)> = Vec::new();
    for way in ways {
        for segment in clip_to_region(&way, region) {
            let a = intern(segment[0], &mut nodes, &mut index);
            let b = intern(*segment.last().unwrap(), &mut nodes, &mut index);
            if a != b {
                edges.push((a, b, segment));
            }
        }
    }
    if edges.is_empty() {
        return (None, Vec::new());
    }

    // 小さなギャップの橋渡し（次数1の端点 → 近傍の任意ノード）。
    for _ in 0..64 {
        let mut degree = vec![0_usize; nodes.len()];
        let mut connected: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
        for (a, b, _) in &edges {
            degree[*a] += 1;
            degree[*b] += 1;
            connected.insert((*a.min(b), *a.max(b)));
        }
        let mut best: Option<(usize, usize, f64)> = None;
        for i in 0..nodes.len() {
            if degree[i] != 1 { continue; }
            for j in 0..nodes.len() {
                if i == j || connected.contains(&(i.min(j), i.max(j))) { continue; }
                let gap = degree_dist(nodes[i], nodes[j]);
                if gap < 0.004 && best.map(|(_, _, g)| gap < g).unwrap_or(true) {
                    best = Some((i, j, gap));
                }
            }
        }
        let Some((i, j, _)) = best else { break };
        edges.push((i, j, vec![nodes[i], nodes[j]]));
    }

    let n = nodes.len();
    let mut adjacency: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n]; // (辺, 相手ノード)
    let mut degree = vec![0_usize; n];
    for (e, (a, b, _)) in edges.iter().enumerate() {
        adjacency[*a].push((e, *b));
        adjacency[*b].push((e, *a));
        degree[*a] += 1;
        degree[*b] += 1;
    }

    // 河口: ヒントに最も近い端点（次数1）。無ければ最近傍ノード。
    let mouth = (0..n)
        .filter(|&i| degree[i] == 1)
        .min_by(|&i, &j| dist_m(nodes[i], mouth_hint).total_cmp(&dist_m(nodes[j], mouth_hint)))
        .or_else(|| {
            (0..n).min_by(|&i, &j| dist_m(nodes[i], mouth_hint).total_cmp(&dist_m(nodes[j], mouth_hint)))
        })
        .unwrap();

    // Dijkstra（ノード数は高々数百なので O(n²) で十分）。
    let mut distance = vec![f64::INFINITY; n];
    let mut previous: Vec<Option<(usize, usize)>> = vec![None; n]; // (前ノード, 辺)
    let mut visited = vec![false; n];
    distance[mouth] = 0.0;
    loop {
        let mut current = None;
        let mut best = f64::INFINITY;
        for i in 0..n {
            if !visited[i] && distance[i] < best {
                best = distance[i];
                current = Some(i);
            }
        }
        let Some(u) = current else { break };
        visited[u] = true;
        for &(e, v) in &adjacency[u] {
            let weight = path_length_m(&edges[e].2);
            if distance[u] + weight < distance[v] {
                distance[v] = distance[u] + weight;
                previous[v] = Some((u, e));
            }
        }
    }
    let farthest = (0..n)
        .filter(|&i| distance[i].is_finite())
        .max_by(|&i, &j| distance[i].total_cmp(&distance[j]))
        .unwrap();
    if distance[farthest] < 1500.0 {
        return (None, Vec::new());
    }

    // 河口→最遠点の経路を復元し、辺の点列を向きを整えて連結する。
    let mut route: Vec<(usize, usize)> = Vec::new(); // (辺, 出発ノード)
    let mut cursor = farthest;
    while let Some((p, e)) = previous[cursor] {
        route.push((e, p));
        cursor = p;
    }
    route.reverse();
    let mut points: Vec<[f64; 2]> = Vec::new();
    let mut used = vec![false; edges.len()];
    for (e, from) in route {
        used[e] = true;
        let (a, _, segment) = &edges[e];
        let mut segment = segment.clone();
        if *a != from {
            segment.reverse();
        }
        if points.last() == segment.first() {
            points.extend(segment.into_iter().skip(1));
        } else {
            points.extend(segment);
        }
    }
    let main = simplify(&points, 0.00025);

    // 本流に使われなかった辺（レンズの反対側など）は分流候補に。
    let unused: Vec<Vec<[f64; 2]>> = edges.iter().enumerate()
        .filter(|(e, _)| !used[*e])
        .map(|(_, (_, _, segment))| segment.clone())
        .collect();
    let extra = prepare_chains(unused, region, 1.0);
    (Some(main), extra)
}

fn endpoint_key(point: [f64; 2]) -> (i64, i64) {
    ((point[0] * 1.0e7).round() as i64, (point[1] * 1.0e7).round() as i64)
}

/// 端点を共有する way をつないで中心線にする。
///
/// 接続候補が複数ある場合（分流の分岐点など）は、進行方向が最も
/// 滑らかに続く way を選ぶ。共有端点の無い way は別チェーンになる。
fn chain_ways(ways: Vec<Vec<[f64; 2]>>) -> Vec<Vec<[f64; 2]>> {
    let mut remaining: Vec<Vec<[f64; 2]>> = ways.into_iter().filter(|w| w.len() >= 2).collect();
    let mut chains = Vec::new();
    while let Some(first) = remaining.pop() {
        let mut chain = first;
        loop {
            let tail = endpoint_key(*chain.last().unwrap());
            let head = endpoint_key(chain[0]);
            let tail_dir = direction_at_end(&chain);
            let head_dir = direction_at_start(&chain);
            // (残りindex, 反転するか, 前に付けるか, スコア)
            let mut best: Option<(usize, bool, bool, f64)> = None;
            for (index, way) in remaining.iter().enumerate() {
                let a = endpoint_key(way[0]);
                let b = endpoint_key(*way.last().unwrap());
                let candidates = [
                    (a == tail, false, false, dot(tail_dir, direction_at_start(way))),
                    (b == tail, true, false, dot(tail_dir, reversed(direction_at_end(way)))),
                    (b == head, false, true, dot(head_dir, direction_at_end(way))),
                    (a == head, true, true, dot(head_dir, reversed(direction_at_start(way)))),
                ];
                for (matches, reverse, prepend, score) in candidates {
                    if matches && best.map(|(_, _, _, s)| score > s).unwrap_or(true) {
                        best = Some((index, reverse, prepend, score));
                    }
                }
            }
            let Some((index, reverse, prepend, _)) = best else { break };
            let mut way = remaining.remove(index);
            if reverse {
                way.reverse();
            }
            if prepend {
                way.pop(); // 共有端点の重複を除く
                way.extend(chain);
                chain = way;
            } else {
                chain.pop();
                chain.extend(way);
            }
        }
        chains.push(chain);
    }
    chains
}

/// 端点が近い（< max_gap_deg）チェーン同士をつなぐ（OSM の分割欠落対策）。
fn bridge_gaps(chains: &mut Vec<Vec<[f64; 2]>>, max_gap_deg: f64) {
    loop {
        let mut best: Option<(usize, usize, bool, f64)> = None; // (i, j, jを反転, 距離)
        for i in 0..chains.len() {
            for j in 0..chains.len() {
                if i == j { continue; }
                let tail = *chains[i].last().unwrap();
                for (reverse, gap) in [
                    (false, degree_dist(tail, chains[j][0])),
                    (true, degree_dist(tail, *chains[j].last().unwrap())),
                ] {
                    if gap < max_gap_deg && best.map(|(_, _, _, g)| gap < g).unwrap_or(true) {
                        best = Some((i, j, reverse, gap));
                    }
                }
            }
        }
        let Some((i, j, reverse, _)) = best else { break };
        let mut other = chains.remove(j);
        if reverse { other.reverse(); }
        let target = if j < i { i - 1 } else { i };
        chains[target].extend(other);
    }
}

/// 領域（+マージン）内に中心線を切り出す。外に出たらそこで分割する。
fn clip_to_region(path: &[[f64; 2]], region: &NetcdfRegionConfig) -> Vec<Vec<[f64; 2]>> {
    const MARGIN: f64 = 0.01;
    let inside = |p: &[f64; 2]| {
        p[0] >= region.longitude_min - MARGIN && p[0] <= region.longitude_max + MARGIN
            && p[1] >= region.latitude_min - MARGIN && p[1] <= region.latitude_max + MARGIN
    };
    let mut segments = Vec::new();
    let mut current: Vec<[f64; 2]> = Vec::new();
    for &point in path {
        if inside(&point) {
            current.push(point);
        } else if current.len() >= 2 {
            segments.push(std::mem::take(&mut current));
            current.clear();
        } else {
            current.clear();
        }
    }
    if current.len() >= 2 {
        segments.push(current);
    }
    segments
}

/// Douglas–Peucker 簡略化（蛇行の振幅 > epsilon の点は残す）。
fn simplify(path: &[[f64; 2]], epsilon_deg: f64) -> Vec<[f64; 2]> {
    if path.len() <= 2 {
        return path.to_vec();
    }
    let lat0 = path[path.len() / 2][1].to_radians().cos().max(0.1);
    let project = |p: [f64; 2]| [p[0] * lat0, p[1]];
    let mut keep = vec![false; path.len()];
    keep[0] = true;
    keep[path.len() - 1] = true;
    let mut stack = vec![(0_usize, path.len() - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 { continue; }
        let a = project(path[start]);
        let b = project(path[end]);
        let ab = [b[0] - a[0], b[1] - a[1]];
        let ab_len = (ab[0] * ab[0] + ab[1] * ab[1]).sqrt().max(1.0e-12);
        let mut farthest = (0.0_f64, start);
        for index in (start + 1)..end {
            let p = project(path[index]);
            let ap = [p[0] - a[0], p[1] - a[1]];
            let distance = (ap[0] * ab[1] - ap[1] * ab[0]).abs() / ab_len;
            if distance > farthest.0 {
                farthest = (distance, index);
            }
        }
        if farthest.0 > epsilon_deg {
            keep[farthest.1] = true;
            stack.push((start, farthest.1));
            stack.push((farthest.1, end));
        }
    }
    path.iter().enumerate().filter(|(i, _)| keep[*i]).map(|(_, p)| *p).collect()
}

fn path_length_m(path: &[[f64; 2]]) -> f64 {
    path.windows(2).map(|w| dist_m(w[0], w[1])).sum()
}

fn dist_m(a: [f64; 2], b: [f64; 2]) -> f64 {
    let lat0 = ((a[1] + b[1]) * 0.5).to_radians();
    let dx = (a[0] - b[0]) * 111_320.0 * lat0.cos();
    let dy = (a[1] - b[1]) * 110_540.0;
    (dx * dx + dy * dy).sqrt()
}

fn degree_dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    let lat0 = ((a[1] + b[1]) * 0.5).to_radians().cos().max(0.1);
    let dx = (a[0] - b[0]) * lat0;
    let dy = a[1] - b[1];
    (dx * dx + dy * dy).sqrt()
}

fn direction_at_start(path: &[[f64; 2]]) -> [f64; 2] {
    [path[1][0] - path[0][0], path[1][1] - path[0][1]]
}

fn direction_at_end(path: &[[f64; 2]]) -> [f64; 2] {
    let n = path.len();
    [path[n - 1][0] - path[n - 2][0], path[n - 1][1] - path[n - 2][1]]
}

fn reversed(v: [f64; 2]) -> [f64; 2] { [-v[0], -v[1]] }

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    let la = (a[0] * a[0] + a[1] * a[1]).sqrt().max(1.0e-12);
    let lb = (b[0] * b[0] + b[1] * b[1]).sqrt().max(1.0e-12);
    (a[0] * b[0] + a[1] * b[1]) / (la * lb)
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() { return None; }
    values.sort_by(f64::total_cmp);
    Some(values[values.len() / 2])
}

/// OSM width タグ（"120", "120 m", "~100" 等）からメートル値を読む。
fn parse_width_tag(text: &str) -> Option<f64> {
    let cleaned: String = text.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let value: f64 = cleaned.parse().ok()?;
    (value > 0.0 && value < 5000.0).then_some(value)
}

fn now_iso8601() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    let (hh, mm, ss) = (secs % 86_400 / 3600, secs % 3600 / 60, secs % 60);
    format!("{year:04}-{month:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

/// UNIX 日数 → 暦（Howard Hinnant の civil_from_days）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

// ---------------------------------------------------------------------------
// 表示メッシュ（地形にドレープした幅付きリボン＋岸線）
// ---------------------------------------------------------------------------

/// 河道の表示メッシュ。
pub struct ChannelMeshes {
    /// 半透明リボン（TriangleList・section_fill パスで描く）。
    pub fill: Vec<FlowVertex>,
    /// 岸線（LineList・river_markers パスで描く）。
    pub banks: Vec<FlowVertex>,
}

/// 実河道を地形標高に沿った幅付きリボンと岸線に変換する（表示専用）。
///
/// 幅は河口の `width_m` から上流へ線形に細る（最小 20%）。分流（paths[1]
/// 以降）は本流の 35% 幅。中心線形状は OSM 実データのまま変更しない。
pub fn build_channel_meshes(
    file: &RiverChannelFile,
    rivers: &[RiverConfig],
    converter: &GeoConverter,
    seafloor: &Seafloor,
    vertical_scale: f32,
) -> ChannelMeshes {
    let scale = converter.scale().max(1.0);
    let lift_fill = scale * 0.0005;
    let lift_bank = scale * 0.0008;
    let fill_color = [0.16, 0.42, 0.92];
    let bank_color = [0.55, 0.80, 1.0];
    let mut fill = Vec::new();
    let mut banks = Vec::new();

    for river in rivers {
        if !river.enabled { continue; }
        let Some(channel) = file.rivers.iter().find(|c| c.id == river.id) else { continue };
        for (path_index, path) in channel.paths.iter().enumerate() {
            if path.len() < 2 { continue; }
            let branch_factor = if path_index == 0 { 1.0 } else { 0.35 };
            let total = path_length_m(path).max(1.0);
            let lat0 = path[path.len() / 2][1].to_radians();
            let m_per_deg_lon = 111_320.0 * lat0.cos().max(0.1);
            let m_per_deg_lat = 110_540.0;

            // 各点の接線から法線を求め、幅の半分だけ左右へ offset する。
            let mut cumulative = 0.0;
            let mut sections: Vec<([f64; 2], [f64; 2])> = Vec::with_capacity(path.len());
            for i in 0..path.len() {
                if i > 0 { cumulative += dist_m(path[i - 1], path[i]); }
                let prev = path[i.saturating_sub(1)];
                let next = path[(i + 1).min(path.len() - 1)];
                let tx = (next[0] - prev[0]) * m_per_deg_lon;
                let ty = (next[1] - prev[1]) * m_per_deg_lat;
                let len = (tx * tx + ty * ty).sqrt().max(1.0e-9);
                let (nx, ny) = (-ty / len, tx / len);
                let taper = (1.0 - 0.8 * (cumulative / total)).clamp(0.2, 1.0);
                let half = channel.width_m * branch_factor * taper * 0.5;
                let left = [path[i][0] + nx * half / m_per_deg_lon, path[i][1] + ny * half / m_per_deg_lat];
                let right = [path[i][0] - nx * half / m_per_deg_lon, path[i][1] - ny * half / m_per_deg_lat];
                sections.push((left, right));
            }

            let drape = |lonlat: [f64; 2], lift: f32| -> [f32; 3] {
                let mut world = converter.geo_to_world(lonlat[0], lonlat[1]);
                let ground = seafloor.elevation_at(lonlat[0], lonlat[1]).max(0.0);
                world[1] = ground * vertical_scale + lift;
                world
            };
            for i in 0..sections.len() - 1 {
                let (l0, r0) = (drape(sections[i].0, lift_fill), drape(sections[i].1, lift_fill));
                let (l1, r1) = (drape(sections[i + 1].0, lift_fill), drape(sections[i + 1].1, lift_fill));
                fill.push(FlowVertex { position: l0, color: fill_color });
                fill.push(FlowVertex { position: r0, color: fill_color });
                fill.push(FlowVertex { position: r1, color: fill_color });
                fill.push(FlowVertex { position: l0, color: fill_color });
                fill.push(FlowVertex { position: r1, color: fill_color });
                fill.push(FlowVertex { position: l1, color: fill_color });

                let (bl0, br0) = (drape(sections[i].0, lift_bank), drape(sections[i].1, lift_bank));
                let (bl1, br1) = (drape(sections[i + 1].0, lift_bank), drape(sections[i + 1].1, lift_bank));
                banks.push(FlowVertex { position: bl0, color: bank_color });
                banks.push(FlowVertex { position: bl1, color: bank_color });
                banks.push(FlowVertex { position: br0, color: bank_color });
                banks.push(FlowVertex { position: br1, color: bank_color });
            }
        }
    }
    ChannelMeshes { fill, banks }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region() -> NetcdfRegionConfig {
        NetcdfRegionConfig {
            longitude_min: 137.5, longitude_max: 139.4,
            latitude_min: 33.9, latitude_max: 35.3,
        }
    }

    #[test]
    fn chain_ways_joins_unordered_and_reversed_ways() {
        // 河口(南) → 上流(北) の3 way がバラバラ・逆向きで来てもつながる。
        let ways = vec![
            vec![[138.30, 34.80], [138.30, 34.85]],
            vec![[138.30, 34.75], [138.30, 34.80]],
            vec![[138.30, 34.90], [138.30, 34.85]], // 逆向き
        ];
        let chains = chain_ways(ways);
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].len(), 4);
        let ends = [chains[0][0], *chains[0].last().unwrap()];
        assert!(ends.contains(&[138.30, 34.75]));
        assert!(ends.contains(&[138.30, 34.90]));
    }

    #[test]
    fn chain_ways_keeps_disjoint_ways_separate() {
        let ways = vec![
            vec![[138.30, 34.75], [138.30, 34.80]],
            vec![[138.60, 35.00], [138.60, 35.05]],
        ];
        assert_eq!(chain_ways(ways).len(), 2);
    }

    #[test]
    fn chain_ways_prefers_smooth_continuation_at_junctions() {
        // 本流が北向きに直進する分岐点で、大きく曲がる分流より直進を選ぶ。
        // （pop で最後の way から連鎖が始まるため、本流下流側を末尾に置く）
        let ways = vec![
            vec![[138.30, 34.75], [138.30, 34.80]], // 直進
            vec![[138.30, 34.75], [138.40, 34.76]], // ほぼ直角の分流
            vec![[138.30, 34.70], [138.30, 34.75]], // 本流下流側（ここから始まる）
        ];
        let chains = chain_ways(ways);
        let main = chains.iter().max_by_key(|c| c.len()).unwrap();
        assert!(main.contains(&[138.30, 34.80]));
        assert!(!main.contains(&[138.40, 34.76]));
    }

    #[test]
    fn bridge_gaps_connects_near_endpoints_only() {
        let mut chains = vec![
            vec![[138.30, 34.70], [138.30, 34.75]],
            vec![[138.30, 34.752], [138.30, 34.80]], // ~220 m ギャップ
            vec![[138.60, 35.00], [138.60, 35.05]], // 遠く離れている
        ];
        bridge_gaps(&mut chains, 0.004);
        assert_eq!(chains.len(), 2);
        let long = chains.iter().max_by_key(|c| c.len()).unwrap();
        assert_eq!(long.len(), 4);
    }

    #[test]
    fn simplify_keeps_meander_peaks_and_removes_collinear_points() {
        // 直線区間に大きな蛇行（振幅 ~0.01° ≈ 1 km）が1つ。
        let path = vec![
            [138.30, 34.70], [138.30, 34.71], [138.30, 34.72],
            [138.31, 34.73], // 蛇行の頂点
            [138.30, 34.74], [138.30, 34.75], [138.30, 34.76],
        ];
        let simplified = simplify(&path, 0.00025);
        assert!(simplified.contains(&[138.31, 34.73]));
        assert!(simplified.len() < path.len());
        assert_eq!(simplified[0], path[0]);
        assert_eq!(*simplified.last().unwrap(), *path.last().unwrap());
    }

    #[test]
    fn clip_to_region_splits_at_boundary() {
        let path = vec![
            [138.30, 35.20], [138.30, 35.25],
            [138.30, 35.40], // 領域外
            [138.30, 35.28], [138.30, 35.29],
        ];
        let segments = clip_to_region(&path, &region());
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].len(), 2);
        assert_eq!(segments[1].len(), 2);
    }

    #[test]
    fn parse_overpass_builds_main_channel_oriented_from_mouth() {
        // 大井川の relation（main_stream 2 way・順不同）＋側流路。
        let body = r#"{
          "elements": [
            {"type":"relation","tags":{"name":"大井川","waterway":"river"},"members":[
              {"type":"way","role":"main_stream","geometry":[
                {"lat":34.80,"lon":138.29},{"lat":34.86,"lon":138.28}]},
              {"type":"way","role":"main_stream","geometry":[
                {"lat":34.757,"lon":138.307},{"lat":34.80,"lon":138.29}]},
              {"type":"way","role":"side_stream","geometry":[
                {"lat":34.77,"lon":138.30},{"lat":34.79,"lon":138.295}]}
            ]},
            {"type":"way","tags":{"name":"大井川","waterway":"river","width":"900 m"},
             "geometry":[{"lat":34.757,"lon":138.307},{"lat":34.80,"lon":138.29}]}
          ]
        }"#;
        let targets = vec![("ooi_river".to_owned(), "大井川".to_owned())];
        let file = parse_overpass(body, &targets, &region()).unwrap();
        assert_eq!(file.rivers.len(), 1);
        let ooi = &file.rivers[0];
        // 本流は河口（南端）から始まる。
        assert_eq!(ooi.paths[0][0], [138.307, 34.757]);
        assert!((ooi.mouth[1] - 34.757).abs() < 1.0e-9);
        assert_eq!(ooi.width_m, 900.0);
        assert!(ooi.length_km() > 10.0);
        // 側流路（~2.2 km）も保持される。
        assert_eq!(ooi.paths.len(), 2);
    }

    #[test]
    fn parse_overpass_falls_back_to_named_ways_without_relation() {
        let body = r#"{
          "elements": [
            {"type":"way","tags":{"name":"狩野川","waterway":"river"},
             "geometry":[{"lat":35.078,"lon":138.858},{"lat":35.02,"lon":138.85},{"lat":34.97,"lon":138.84}]}
          ]
        }"#;
        let targets = vec![("kano_river".to_owned(), "狩野川".to_owned())];
        let file = parse_overpass(body, &targets, &region()).unwrap();
        let kano = &file.rivers[0];
        // 狩野川は北向き流。河口（北端）が先頭になる。
        assert_eq!(kano.paths[0][0], [138.858, 35.078]);
        assert_eq!(kano.width_m, default_width_m("kano_river"));
    }

    #[test]
    fn main_channel_avoids_lens_backtracking_and_bridges_small_gaps() {
        // レンズ（両端 J/T を共有する2本の並行 way）＋ T から 6 m 先に
        // 始まる上流 way（マッピング欠落）。本流は往復せず上流まで届く。
        let j = [138.37, 35.02];
        let t = [138.373, 35.033];
        let ways = vec![
            vec![[138.39, 34.93], j],                          // 河口 → J
            vec![j, [138.368, 35.027], t],                     // レンズ西側
            vec![j, [138.372, 35.027], t],                     // レンズ東側
            vec![[138.3730006, 35.0330005], [138.36, 35.10]],  // 上流（6 m ギャップ）
        ];
        let (main, extra) = extract_main_channel(ways, &region(), [138.39, 34.93]);
        let main = main.expect("本流が取り出せる");
        assert_eq!(main[0], [138.39, 34.93], "河口が先頭");
        assert!(main.contains(&[138.36, 35.10]), "ギャップを越えて上流へ届く");
        let mut seen = std::collections::HashSet::new();
        for point in &main {
            assert!(seen.insert(endpoint_key(*point)), "本流にループ（往復）がない");
        }
        assert!(!extra.is_empty(), "レンズの反対側は分流として残る");
    }

    #[test]
    fn width_tag_parsing() {
        assert_eq!(parse_width_tag("120"), Some(120.0));
        assert_eq!(parse_width_tag("120 m"), Some(120.0));
        assert_eq!(parse_width_tag("~90"), Some(90.0));
        assert_eq!(parse_width_tag("unknown"), None);
        assert_eq!(parse_width_tag("0"), None);
    }

    #[test]
    fn channel_meshes_drape_on_land_and_emit_ribbons() {
        // 陸地（標高 +20 m）の小さな地形グリッド。
        let lon = [138.20_f32, 138.25, 138.30, 138.35];
        let lat = [34.70_f32, 34.75, 34.80, 34.85];
        let bathymetry = vec![20.0_f32; 16];
        let seafloor = Seafloor::from_axes(&lon, &lat, &bathymetry).unwrap();
        let converter = GeoConverter::new(
            s_renderer::GeoBounds::new(138.20, 138.35, 34.70, 34.85), 100_000.0,
        );
        let file = RiverChannelFile {
            source: "test".into(), fetched_at: "test".into(), note: "test".into(),
            rivers: vec![RiverChannel {
                id: "ooi_river".into(), name: "大井川".into(),
                mouth: [138.30, 34.72], width_m: 900.0,
                paths: vec![vec![[138.30, 34.72], [138.29, 34.76], [138.30, 34.80]]],
            }],
        };
        let rivers = vec![RiverConfig {
            id: "ooi_river".into(), longitude: 138.30, latitude: 34.72,
            flow_m3_s: 70.0, temperature_c: 16.0, salinity_psu: 0.0,
            nitrate_mmol_m3: 80.0, silicate_mmol_m3: 200.0,
            spread_cells: 0, depth_layers: 2,
            time_series_file: None, api_url: None, cache_file: None,
            estuary_volume_m3: 1.0e6, enabled: true, osm_name: None,
        }];
        let meshes = build_channel_meshes(&file, &rivers, &converter, &seafloor, 5.0);
        // 2 区間 × 2 三角形 × 3 頂点 = 12、岸線は 2 区間 × 2 本 × 2 頂点 = 8。
        assert_eq!(meshes.fill.len(), 12);
        assert_eq!(meshes.banks.len(), 8);
        for vertex in meshes.fill.iter().chain(meshes.banks.iter()) {
            assert!(vertex.position.iter().all(|v| v.is_finite()));
            // 陸地標高 20 m × 鉛直スケール 5 より上（ドレープ + リフト）。
            assert!(vertex.position[1] >= 100.0);
        }
    }

    #[test]
    fn channel_file_json_roundtrip() {
        let file = RiverChannelFile {
            source: "© OpenStreetMap contributors (ODbL 1.0)".into(),
            fetched_at: "2026-12-04T00:00:00Z".into(),
            note: "test".into(),
            rivers: vec![RiverChannel {
                id: "ooi_river".into(), name: "大井川".into(),
                mouth: [138.307, 34.757], width_m: 900.0,
                paths: vec![vec![[138.307, 34.757], [138.29, 34.80]]],
            }],
        };
        let json = serde_json::to_string(&file).unwrap();
        let parsed: RiverChannelFile = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.rivers[0].mouth, [138.307, 34.757]);
        assert_eq!(parsed.rivers[0].paths[0].len(), 2);
    }

    #[test]
    fn civil_from_days_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        // 2026-12-04 は UNIX 日数 20791。
        assert_eq!(civil_from_days(20_791), (2026, 12, 4));
    }
}