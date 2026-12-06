use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::{Path, PathBuf}};

#[derive(Clone, Debug, Deserialize)]
pub struct Config {
    pub name: String,
    pub input: InputConfig,
    #[serde(default)]
    pub study: StudyConfig,
    pub grid: GridConfig,
    pub simulation: SimulationConfig,
    pub render: RenderConfig,
    pub output: OutputConfig,
    #[serde(skip)]
    pub workspace_root: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
pub struct InputConfig {
    /// Public source terrain file (NetCDF or GeoTIFF).
    #[serde(default)]
    pub terrain_source: Option<PathBuf>,
    /// Generated terrain SNC consumed by the solver. `terrain_grid` is a legacy alias.
    #[serde(default, alias = "terrain_grid")]
    pub terrain_output: Option<PathBuf>,
    /// Preferred compact source file containing coordinates and selected physical fields.
    #[serde(default)]
    pub source_bundle: Option<PathBuf>,
    /// Legacy paths are retained for backward compatibility and one-time bundling.
    #[serde(default)]
    pub source_coordinates: Option<PathBuf>,
    #[serde(default)]
    pub velocity_u: Option<PathBuf>,
    #[serde(default)]
    pub velocity_v: Option<PathBuf>,
    #[serde(default)]
    pub temperature: Option<PathBuf>,
    #[serde(default)]
    pub salinity: Option<PathBuf>,
    /// Public NetCDF input configuration (GEBCO terrain + HYCOM/ocean fields).
    #[serde(default)]
    pub netcdf: Option<NetcdfInputConfig>,
    /// Satellite observation inputs (surface chlorophyll for the plankton anchor).
    #[serde(default)]
    pub observations: ObservationsConfig,
}

/// 衛星観測入力の設定（HYCOM の input.netcdf と同じく設定ファイルで取得先を
/// 切り替えられる）。表示専用の診断入力であり、ソルバーの入力は変わらない。
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ObservationsConfig {
    /// 表層クロロフィル a（衛星海色）。未設定なら従来どおり
    /// runs/<case>/observations/chl_*.csv の自動探索のみ行う。
    #[serde(default)]
    pub chlorophyll: Option<ChlorophyllInputConfig>,
}

/// 表層クロロフィル観測の取得・読み込み設定。
///
/// `cargo run -p simulator -- get --chlorophyll` が ERDDAP griddap から
/// 設定領域・時刻の CSV を取得して SOS 形式で保存する。シミュレーション
/// 起動時は `file`（明示パス）→ 出力ディレクトリの chl_*.csv 自動探索
/// の順で読み込む。`enabled=false` で観測読み込みを無効化できる。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ChlorophyllInputConfig {
    /// 観測の読み込み・取得を有効にするか。
    #[serde(default = "default_chl_enabled")]
    pub enabled: bool,
    /// ERDDAP griddap データセット endpoint（.csv は付けない）。
    #[serde(default = "default_chl_erddap_url")]
    pub erddap_url: String,
    /// 取得変数名（ERDDAP の変数 ID）。
    #[serde(default = "default_chl_variable")]
    pub variable: String,
    /// 要求時刻（ISO-8601）。8日合成データセットは合成の代表時刻を指定する。
    /// 未取得時は必須（get --chlorophyll がエラーで案内する）。
    #[serde(default)]
    pub time: Option<String>,
    /// 合成期間などの注記（CSV メタデータとパネルに記録）。
    #[serde(default)]
    pub window: Option<String>,
    /// 明示的な取得領域。未設定なら input.netcdf.region + margin_deg。
    #[serde(default)]
    pub region: Option<NetcdfRegionConfig>,
    /// netcdf.region から外側へ広げるマージン [度]。
    #[serde(default = "default_chl_margin")]
    pub margin_deg: f64,
    /// SOS CSV の保存・読み込みパス（ワークスペース相対可）。
    /// 未設定なら <output.root>/observations/chl_<dataset>_<date>.csv。
    #[serde(default)]
    pub file: Option<PathBuf>,
    /// 観測が得られない水柱のフォールバック クロロフィル [mg/m³]。
    #[serde(default = "default_chl_background")]
    pub background_mg_m3: f64,
    /// 雲ギャップを最近傍有効セルで補う半径 [度]。
    #[serde(default = "default_chl_radius")]
    pub nearest_radius_deg: f64,
    /// クロロフィル → 植物プランクトン窒素換算の C:Chl 比 [g/g]（仮定）。
    /// Redfield C:N=106:16 と炭素原子量 12 から換算係数を導く。
    #[serde(default = "default_chl_c_chl")]
    pub c_chl_g_g: f64,
    /// CSV メタデータに記録する DOI（任意）。
    #[serde(default)]
    pub doi: Option<String>,
}

impl Default for ChlorophyllInputConfig {
    fn default() -> Self {
        Self {
            enabled: default_chl_enabled(),
            erddap_url: default_chl_erddap_url(),
            variable: default_chl_variable(),
            time: None,
            window: None,
            region: None,
            margin_deg: default_chl_margin(),
            file: None,
            background_mg_m3: default_chl_background(),
            nearest_radius_deg: default_chl_radius(),
            c_chl_g_g: default_chl_c_chl(),
            doi: None,
        }
    }
}

fn default_chl_enabled() -> bool { true }
fn default_chl_erddap_url() -> String {
    "https://coastwatch.pfeg.noaa.gov/erddap/griddap/erdMH1chla8day".to_string()
}
fn default_chl_variable() -> String { "chlorophyll".to_string() }
fn default_chl_margin() -> f64 { 0.05 }
fn default_chl_background() -> f64 { 0.10 }
fn default_chl_radius() -> f64 { 0.75 }
fn default_chl_c_chl() -> f64 { 50.0 }


#[derive(Clone, Debug, Deserialize)]
pub struct StudyConfig {
    /// Scientific objective controls which HYCOM variables are requested.
    #[serde(default = "default_study_goal")]
    pub goal: String,
}
impl Default for StudyConfig {
    fn default() -> Self { Self { goal: default_study_goal() } }
}
fn default_study_goal() -> String { "kuroshio_transport".to_string() }

impl StudyConfig {
    pub fn requested_fields(&self) -> Result<Vec<&'static str>> {
        let fields = match self.goal.as_str() {
            "current_field" => vec!["u", "v"],
            "kuroshio_transport" | "full_ocean_state" => vec!["u", "v", "w", "temperature", "salinity"],
            "temperature_distribution" => vec!["u", "v", "temperature"],
            "salinity_distribution" => vec!["u", "v", "salinity"],
            "heat_transport" => vec!["u", "v", "temperature"],
            "water_mass" => vec!["u", "v", "temperature", "salinity"],
            other => anyhow::bail!("study.goal '{}' は未対応です。kuroshio_transport / current_field / temperature_distribution / salinity_distribution / heat_transport / water_mass / full_ocean_state から選んでください", other),
        };
        Ok(fields)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NetcdfInputConfig {
    /// Legacy terrain input override. Prefer input.terrain_source.
    #[serde(default)]
    pub terrain_file: Option<PathBuf>,
    /// Public ocean physical-field NetCDF (for example HYCOM).
    /// Optional legacy output override. Normally derived from study.goal.
    #[serde(default)]
    pub ocean_file: Option<PathBuf>,
    #[serde(default = "default_prepared_dir")]
    pub prepared_dir: PathBuf,
    #[serde(default)]
    pub region: NetcdfRegionConfig,
    #[serde(default)]
    pub time_index: usize,
    /// Legacy compatibility setting. All available depth levels are retained; this value is not used to limit depth.
    #[serde(default = "default_hycom_max_depth")]
    pub hycom_max_depth_m: f64,
    /// Optional HYCOM NCSS endpoint override.
    #[serde(default)]
    pub hycom_url: Option<String>,
    /// Exact timestamp requested from the archived GLBy0.08/expt_93.0 dataset.
    /// The archive currently ends at 2024-09-04T21:00:00Z.
    #[serde(default)]
    pub hycom_time: Option<String>,
    /// Explicit NetCDF variable/coordinate overrides. Keys are documented in tools/netcdf/README.md.
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NetcdfRegionConfig {
    #[serde(default = "default_lon_min")]
    pub longitude_min: f64,
    #[serde(default = "default_lon_max")]
    pub longitude_max: f64,
    #[serde(default = "default_lat_min")]
    pub latitude_min: f64,
    #[serde(default = "default_lat_max")]
    pub latitude_max: f64,
}

impl Default for NetcdfRegionConfig {
    fn default() -> Self {
        Self { longitude_min: default_lon_min(), longitude_max: default_lon_max(),
            latitude_min: default_lat_min(), latitude_max: default_lat_max() }
    }
}

fn default_prepared_dir() -> PathBuf { PathBuf::from("runs/suruga_bay/preprocessed") }
fn default_hycom_max_depth() -> f64 { 2000.0 }
fn default_lon_min() -> f64 { 137.5 }
fn default_lon_max() -> f64 { 139.5 }
fn default_lat_min() -> f64 { 33.5 }
fn default_lat_max() -> f64 { 35.5 }

#[derive(Clone, Debug, Deserialize)]
pub struct GridConfig {
    pub depth_interval_m: f32,
    pub deep_velocity_decay_scale_m: f32,
    pub terrain_vertical_scale: f32,
    pub world_scale: f32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SimulationConfig {
    pub dt_seconds: f32,
    pub duration_seconds: f64,
    pub steps_per_frame: usize,
    pub steps_per_checkpoint: u64,
    pub use_metal: bool,
    pub kuroshio_inflow: bool,
    #[serde(default = "default_scalar_diffusivity")]
    pub scalar_diffusivity_m2_s: f32,
    #[serde(default = "default_horizontal_viscosity")]
    pub horizontal_viscosity_m2_s: f32,
    #[serde(default = "default_vertical_viscosity")]
    pub vertical_viscosity_m2_s: f32,
    #[serde(default = "default_bottom_drag")]
    pub bottom_drag_coefficient: f32,
    /// Maximum vertical line-relaxation sweeps for the pressure projection.
    /// More sweeps reduce the residual divergence (higher accuracy) at more GPU
    /// work. The anisotropic ocean grid converges far faster with line relaxation
    /// than with the legacy point-Jacobi iterations.
    #[serde(default = "default_pressure_max_sweeps")]
    pub pressure_max_sweeps: usize,
    /// Relative Poisson-residual tolerance for early exit of the pressure solve
    /// (CPU backend). Smaller means a more nearly divergence-free projection.
    #[serde(default = "default_pressure_tolerance")]
    pub pressure_tolerance: f32,
    /// 河川流入ソース（淡水・熱量・体積）の配列。設定ファイルで任意に追加・
    /// 削除できる。空配列（既定）では河川流入なし。
    #[serde(default)]
    pub rivers: Vec<RiverConfig>,
    /// 河川流入によるセル内流速変化の上限 [m/s]。急激な変化を防ぐ安全弁。
    #[serde(default = "default_river_velocity_cap")]
    pub river_velocity_cap_m_s: f32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RenderConfig {
    pub enabled: bool,
    pub show_ocean_surface: bool,
    pub show_bathymetry_contours: bool,
    pub contour_interval_m: f32,
    /// Maximum number of particle seeds rendered; trails may grow until their speed threshold is met.
    #[serde(default = "default_flow_line_count")]
    pub flow_line_count: usize,
    /// Initial capacity hint for each particle trail, not a hard maximum length.
    pub particle_trail_points: usize,
    pub particle_speed_multiplier: f32,
    /// Clear a trail when local 3-D speed is at or below this threshold (m/s).
    #[serde(default = "default_particle_disappear_speed")]
    pub particle_disappear_speed_mps: f32,
    pub seed_stride_x: usize,
    pub seed_stride_y: usize,
    /// 陸地に描く実河道データ（OSM 中心線・表示専用）のファイル。
    /// `cargo run -p simulator -- get --river-channels` で取得・保存される。
    /// null を指定すると河道描画を無効化（河口ビーコンのみ）。
    #[serde(default = "default_river_channels_file")]
    pub river_channels_file: Option<PathBuf>,
}
fn default_flow_line_count() -> usize { 9676 }
fn default_particle_disappear_speed() -> f32 { 0.02 }
fn default_river_channels_file() -> Option<PathBuf> {
    Some(PathBuf::from("data/rivers/osm_channels.json"))
}

#[derive(Clone, Debug, Deserialize)]
pub struct OutputConfig {
    pub root: PathBuf,
    pub save_checkpoints: bool,
    pub save_final: bool,
    #[serde(default)]
    pub resume_from_latest: bool,
}

fn default_scalar_diffusivity() -> f32 { 1.0e-5 }
fn default_horizontal_viscosity() -> f32 { 10.0 }
fn default_vertical_viscosity() -> f32 { 1.0e-4 }
fn default_bottom_drag() -> f32 { 2.5e-3 }
fn default_pressure_max_sweeps() -> usize { 96 }
fn default_pressure_tolerance() -> f32 { 1.0e-4 }
fn default_river_velocity_cap() -> f32 { 0.05 }

/// 河川流入の設定。
///
/// 流量 [m³/s]・水温 [°C]・塩分 [PSU] を指定する。流入位置（経度・緯度）に
/// 最も近い海域セルの表層数層にソース項として加算する。設定ファイルで
/// 追加・削除・編集でき、平年値と実観測時系列の両方をサポートする。
/// 硝酸塩・ケイ酸濃度（nitrate/silicate_mmol_m3・平年値の仮定）は
/// 表示専用のプランクトンモデル（s-bio）の河口施肥にのみ使われ、
/// 海洋ソルバーのトレーサーには影響しない。
///
/// ## データソース
/// - **平年値**（既定）: `flow_m3_s` / `temperature_c` を固定値で指定。
///   例: 富士川 ≈50、安倍川 ≈30、大井川 ≈70、狩野川 ≈15 m³/s
/// - **実観測時系列**: `time_series_file` に CSV を指定。
///   フォーマット: `time,flow_m3_s[,temperature_c]`（ISO-8601・UTC）。
/// - **リアルタイムAPI**: `api_url` にエンドポイントを指定すると、
///   起動時または定期実行時に HTTP GET でデータを取得し、`cache_file`
///   に保存して使用する（例: 国交省リアルタイム水文API等）。
///   取得に失敗した場合やキャッシュが有効な場合はキャッシュを使用する。
#[derive(Clone, Debug, Deserialize)]
pub struct RiverConfig {
    /// 識別子（ログと診断に使用）。
    pub id: String,
    /// 河口の経度 [°E]。
    pub longitude: f64,
    /// 河口の緯度 [°N]。
    pub latitude: f64,
    /// 流量 [m³/s]。`time_series_file` または `api_url` があれば初期値としてのみ使用。
    #[serde(default = "default_river_flow")]
    pub flow_m3_s: f64,
    /// 河川水温 [°C]。`time_series_file` または `api_url` があれば初期値としてのみ使用。
    #[serde(default = "default_river_temperature")]
    pub temperature_c: f64,
    /// 河川塩分 [PSU]。通常は 0（淡水）。
    #[serde(default)]
    pub salinity_psu: f64,
    /// 河川の硝酸塩濃度 [mmol N/m³]（平年値の仮定）。
    /// 表示専用のプランクトンモデル（s-bio）の河口施肥にのみ使う。
    /// 海洋ソルバーのトレーサーには影響しない。
    /// 既定 80 は日本の沿岸河川の代表値（~50–150 µM）の仮定。
    #[serde(default = "default_river_nitrate")]
    pub nitrate_mmol_m3: f64,
    /// 河川の溶存ケイ酸濃度 [mmol Si/m³]（平年値の仮定）。
    /// 珪藻の殻形成に使う。風化由来で硝酸塩より高い（~100–300 µM）。
    /// 表示専用のプランクトンモデルの河口施肥にのみ使う。
    #[serde(default = "default_river_silicate")]
    pub silicate_mmol_m3: f64,
    /// 流入を広げるセル半径（水平）。0なら単一セル、1なら3×3セル。
    #[serde(default = "default_river_spread")]
    pub spread_cells: usize,
    /// 流入を及ぼす表層からの層数。既定2層。
    #[serde(default = "default_river_depth_layers")]
    pub depth_layers: usize,
    /// 実観測時系列 CSV のパス（オプション）。
    #[serde(default)]
    pub time_series_file: Option<PathBuf>,
    /// リアルタイム水文APIのエンドポイント（オプション）。
    /// 設定されていれば、起動時に取得して `cache_file` に保存する。
    #[serde(default)]
    pub api_url: Option<String>,
    /// API取得データのキャッシュファイルパス（オプション）。
    /// 未設定の場合は `<output_root>/cache/rivers/<id>.csv` が使用される。
    #[serde(default)]
    pub cache_file: Option<PathBuf>,
    /// サブグリッド河口湾の体積 [m³]。河川が flushing する河口水量で、
    /// トレーサーと運動量の交換率 f = Q·dt / estuary_volume を決める。
    /// 粗い格子では河口を解像できないため、これは観測ではなく河口交換の
    /// パラメタリゼーション。小さいほど河口セルが速く淡水化する。
    #[serde(default = "default_river_estuary_volume")]
    pub estuary_volume_m3: f64,
    /// 有効/無効。
    #[serde(default = "default_river_enabled")]
    pub enabled: bool,
    /// OSM での河川名（実河道データの取得・照合に使用・表示専用）。
    /// 未設定なら id から既知の日本語名（大井川・富士川など）を推定する。
    #[serde(default)]
    pub osm_name: Option<String>,
}

fn default_river_flow() -> f64 { 50.0 }
fn default_river_temperature() -> f64 { 15.0 }
fn default_river_nitrate() -> f64 { 80.0 }
fn default_river_silicate() -> f64 { 200.0 }
fn default_river_spread() -> usize { 0 }
fn default_river_depth_layers() -> usize { 2 }
fn default_river_estuary_volume() -> f64 { 1.0e6 }
fn default_river_enabled() -> bool { true }

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let requested = path.as_ref();
        let path = if requested.is_absolute() {
            requested.to_path_buf()
        } else {
            std::env::current_dir()?.join(requested)
        };
        let text = fs::read_to_string(&path)
            .with_context(|| format!("設定ファイルを読み込めません: {}", path.display()))?;
        let mut config: Self = serde_json::from_str(&text)
            .with_context(|| format!("設定JSONを解析できません: {}", path.display()))?;
        let start = path.parent().unwrap_or(Path::new("."));
        config.workspace_root = find_workspace_root(start)
            .or_else(|| find_workspace_root(&std::env::current_dir().ok()?))
            .ok_or_else(|| anyhow::anyhow!("Cargo workspace のルートを特定できません"))?;
        config.validate()?;
        Ok(config)
    }

    pub fn resolve(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        if path.is_absolute() { path.to_path_buf() } else { self.workspace_root.join(path) }
    }

    pub fn output_root(&self) -> PathBuf {
        self.resolve(&self.output.root)
    }

    /// HYCOM output is derived from the requested scientific objective unless a legacy override is set.
    pub fn hycom_output_path(&self, netcdf: &NetcdfInputConfig) -> PathBuf {
        netcdf.ocean_file.clone().unwrap_or_else(|| PathBuf::from(format!("data/raw/hycom_{}.nc", self.study.goal)))
    }

    /// 有効なクロロフィル観測設定（enabled=false なら None）。
    pub fn chlorophyll(&self) -> Option<&ChlorophyllInputConfig> {
        self.input.observations.chlorophyll.as_ref().filter(|chl| chl.enabled)
    }

    /// クロロフィル SOS CSV の保存・読み込みパス（未解決パス）。
    pub fn chlorophyll_output_path(&self, chl: &ChlorophyllInputConfig) -> PathBuf {
        if let Some(file) = &chl.file {
            return file.clone();
        }
        let dataset = chl.erddap_url.trim_end_matches('/')
            .rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("chlorophyll");
        let date: String = chl.time.as_deref()
            .map(|t| t.chars().take(10).collect())
            .unwrap_or_else(|| "latest".to_string());
        self.output.root.join("observations").join(format!("chl_{dataset}_{date}.csv"))
    }

    /// クロロフィル取得領域 (lon_min, lon_max, lat_min, lat_max)。
    /// 明示 region があればそれを使い、無ければ netcdf.region を
    /// margin_deg だけ外側へ広げる。どちらも無ければエラー。
    pub fn chlorophyll_region(&self, chl: &ChlorophyllInputConfig) -> Result<(f64, f64, f64, f64)> {
        if let Some(region) = &chl.region {
            return Ok((region.longitude_min, region.longitude_max, region.latitude_min, region.latitude_max));
        }
        let netcdf = self.input.netcdf.as_ref().ok_or_else(|| anyhow::anyhow!(
            "クロロフィル取得領域には input.observations.chlorophyll.region か input.netcdf.region が必要です"))?;
        let margin = chl.margin_deg.max(0.0);
        Ok((
            netcdf.region.longitude_min - margin,
            netcdf.region.longitude_max + margin,
            netcdf.region.latitude_min - margin,
            netcdf.region.latitude_max + margin,
        ))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(!self.name.trim().is_empty(), "name は空にできません");
        self.study.requested_fields()?;
        if let Some(netcdf) = &self.input.netcdf {
            ensure!(netcdf.region.longitude_min.is_finite() && netcdf.region.longitude_max.is_finite()
                && netcdf.region.latitude_min.is_finite() && netcdf.region.latitude_max.is_finite(),
                "input.netcdf.region は有限値で指定してください");
            ensure!(netcdf.region.longitude_min < netcdf.region.longitude_max,
                "input.netcdf.region.longitude_min は longitude_max より小さくしてください");
            ensure!(netcdf.region.latitude_min < netcdf.region.latitude_max,
                "input.netcdf.region.latitude_min は latitude_max より小さくしてください");
            ensure!(netcdf.hycom_max_depth_m.is_finite() && netcdf.hycom_max_depth_m > 0.0,
                "input.netcdf.hycom_max_depth_m は正の有限値にしてください");
            if let Some(url) = &netcdf.hycom_url {
                ensure!(url.starts_with("https://") || url.starts_with("http://"),
                    "input.netcdf.hycom_url は http(s) URL にしてください");
            }
            if let Some(time) = &netcdf.hycom_time {
                ensure!(time.contains('T') && (time.ends_with('Z') || time.contains('+') || time.rfind('-').is_some()),
                    "input.netcdf.hycom_time は ISO-8601 時刻（例: 2024-09-04T21:00:00Z）にしてください");
            }
            for (key, value) in &netcdf.variables {
                ensure!(!key.trim().is_empty() && !value.trim().is_empty(),
                    "input.netcdf.variables のキー・値は空にできません");
            }
        }
        if let Some(chl) = &self.input.observations.chlorophyll {
            ensure!(chl.erddap_url.starts_with("https://") || chl.erddap_url.starts_with("http://"),
                "input.observations.chlorophyll.erddap_url は http(s) URL にしてください");
            ensure!(!chl.variable.trim().is_empty(),
                "input.observations.chlorophyll.variable は空にできません");
            if let Some(time) = &chl.time {
                ensure!(time.contains('T'),
                    "input.observations.chlorophyll.time は ISO-8601 時刻（例: 2019-09-02T00:00:00Z）にしてください");
            }
            ensure!(chl.margin_deg.is_finite() && chl.margin_deg >= 0.0,
                "input.observations.chlorophyll.margin_deg は0以上の有限値にしてください");
            ensure!(chl.background_mg_m3.is_finite() && chl.background_mg_m3 >= 0.0,
                "input.observations.chlorophyll.background_mg_m3 は0以上の有限値にしてください");
            ensure!(chl.nearest_radius_deg.is_finite() && chl.nearest_radius_deg > 0.0,
                "input.observations.chlorophyll.nearest_radius_deg は正の有限値にしてください");
            ensure!(chl.c_chl_g_g.is_finite() && chl.c_chl_g_g > 0.0,
                "input.observations.chlorophyll.c_chl_g_g は正の有限値にしてください（C:Chl 比の仮定）");
            if let Some(region) = &chl.region {
                ensure!(region.longitude_min < region.longitude_max && region.latitude_min < region.latitude_max,
                    "input.observations.chlorophyll.region は min < max にしてください");
            }
        }
        ensure!(self.grid.depth_interval_m.is_finite() && self.grid.depth_interval_m > 0.0,
            "grid.depth_interval_m は正の有限値にしてください");
        ensure!(self.grid.deep_velocity_decay_scale_m.is_finite() && self.grid.deep_velocity_decay_scale_m > 0.0,
            "grid.deep_velocity_decay_scale_m は正の有限値にしてください");
        ensure!(self.grid.terrain_vertical_scale.is_finite() && self.grid.terrain_vertical_scale > 0.0,
            "grid.terrain_vertical_scale は正の有限値にしてください");
        ensure!(self.grid.world_scale.is_finite() && self.grid.world_scale > 0.0,
            "grid.world_scale は正の有限値にしてください");
        ensure!(self.simulation.dt_seconds.is_finite() && self.simulation.dt_seconds > 0.0,
            "simulation.dt_seconds は正の有限値にしてください");
        ensure!(self.simulation.duration_seconds.is_finite() && self.simulation.duration_seconds > 0.0,
            "simulation.duration_seconds は正の有限値にしてください");
        ensure!(self.simulation.steps_per_frame > 0, "simulation.steps_per_frame は1以上にしてください");
        ensure!(self.simulation.steps_per_checkpoint > 0, "simulation.steps_per_checkpoint は1以上にしてください");
        ensure!(self.simulation.scalar_diffusivity_m2_s.is_finite() && self.simulation.scalar_diffusivity_m2_s >= 0.0,
            "simulation.scalar_diffusivity_m2_s は0以上の有限値にしてください");
        ensure!(self.simulation.horizontal_viscosity_m2_s.is_finite() && self.simulation.horizontal_viscosity_m2_s >= 0.0,
            "simulation.horizontal_viscosity_m2_s は0以上の有限値にしてください");
        ensure!(self.simulation.vertical_viscosity_m2_s.is_finite() && self.simulation.vertical_viscosity_m2_s >= 0.0,
            "simulation.vertical_viscosity_m2_s は0以上の有限値にしてください");
        ensure!(self.simulation.bottom_drag_coefficient.is_finite() && (0.0..=0.1).contains(&self.simulation.bottom_drag_coefficient),
            "simulation.bottom_drag_coefficient は0..=0.1の有限値にしてください");
        ensure!(self.simulation.pressure_max_sweeps >= 1 && self.simulation.pressure_max_sweeps <= 4096,
            "simulation.pressure_max_sweeps は1..=4096にしてください");
        ensure!(self.simulation.pressure_tolerance.is_finite() && self.simulation.pressure_tolerance > 0.0,
            "simulation.pressure_tolerance は正の有限値にしてください");
        ensure!(self.simulation.river_velocity_cap_m_s.is_finite() && self.simulation.river_velocity_cap_m_s >= 0.0,
            "simulation.river_velocity_cap_m_s は0以上の有限値にしてください");
        for (i, r) in self.simulation.rivers.iter().enumerate() {
            ensure!(!r.id.trim().is_empty(), "simulation.rivers[{i}].id は空にできません");
            ensure!(r.longitude.is_finite() && r.latitude.is_finite(),
                "simulation.rivers[{i}].longitude/latitude は有限値にしてください");
            ensure!(r.flow_m3_s.is_finite() && r.flow_m3_s >= 0.0,
                "simulation.rivers[{i}].flow_m3_s は0以上の有限値にしてください");
            ensure!(r.temperature_c.is_finite(),
                "simulation.rivers[{i}].temperature_c は有限値にしてください");
            ensure!(r.salinity_psu.is_finite() && r.salinity_psu >= 0.0,
                "simulation.rivers[{i}].salinity_psu は0以上の有限値にしてください");
            ensure!(r.estuary_volume_m3.is_finite() && r.estuary_volume_m3 > 0.0,
                "simulation.rivers[{i}].estuary_volume_m3 は正の有限値にしてください");
        }
        ensure!(self.render.contour_interval_m.is_finite() && self.render.contour_interval_m > 0.0,
            "render.contour_interval_m は正の有限値にしてください");
        ensure!(self.render.flow_line_count > 0, "render.flow_line_count は1以上にしてください");
        ensure!(self.render.particle_trail_points >= 2, "render.particle_trail_points は2以上にしてください");
        ensure!(self.render.particle_speed_multiplier.is_finite() && self.render.particle_speed_multiplier >= 0.0,
            "render.particle_speed_multiplier は0以上の有限値にしてください");
        ensure!(self.render.particle_disappear_speed_mps.is_finite() && self.render.particle_disappear_speed_mps >= 0.0,
            "render.particle_disappear_speed_mps は0以上の有限値にしてください");
        ensure!(self.render.seed_stride_x > 0 && self.render.seed_stride_y > 0,
            "render.seed_stride_x / seed_stride_y は1以上にしてください");
        Ok(())
    }
}

fn find_workspace_root(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        let manifest = ancestor.join("Cargo.toml");
        if let Ok(text) = fs::read_to_string(manifest) {
            if text.contains("[workspace]") {
                return Some(ancestor.to_path_buf());
            }
        }
    }
    None
}

#[cfg(test)]
mod pressure_config_tests {
    use super::Config;

    const MINIMAL: &str = r#"{
        "name": "test",
        "input": { "netcdf": { "region": {
            "longitude_min": 137.5, "longitude_max": 139.4,
            "latitude_min": 33.9, "latitude_max": 35.3 } } },
        "grid": { "depth_interval_m": 250.0, "deep_velocity_decay_scale_m": 1200.0,
            "terrain_vertical_scale": 5.0, "world_scale": 100000.0 },
        "simulation": { "dt_seconds": 0.01, "duration_seconds": 60.0, "steps_per_frame": 1,
            "steps_per_checkpoint": 600, "use_metal": true, "kuroshio_inflow": true },
        "render": { "enabled": true, "show_ocean_surface": true, "show_bathymetry_contours": true,
            "contour_interval_m": 100.0, "particle_trail_points": 48, "particle_speed_multiplier": 10.0,
            "seed_stride_x": 1, "seed_stride_y": 1 },
        "output": { "root": "runs/test", "save_checkpoints": false, "save_final": false }
    }"#;

    #[test]
    fn pressure_solver_defaults_apply_when_absent() {
        let config: Config = serde_json::from_str(MINIMAL).unwrap();
        assert_eq!(config.simulation.pressure_max_sweeps, 96);
        assert!((config.simulation.pressure_tolerance - 1.0e-4).abs() < 1.0e-12);
        config.validate().unwrap();
    }

    #[test]
    fn pressure_solver_validation_rejects_out_of_range() {
        let mut json: serde_json::Value = serde_json::from_str(MINIMAL).unwrap();
        json["simulation"]["pressure_max_sweeps"] = serde_json::json!(0);
        let bad: Config = serde_json::from_value(json).unwrap();
        assert!(bad.validate().is_err());
        let mut json2: serde_json::Value = serde_json::from_str(MINIMAL).unwrap();
        json2["simulation"]["pressure_tolerance"] = serde_json::json!(0.0);
        let bad2: Config = serde_json::from_value(json2).unwrap();
        assert!(bad2.validate().is_err());
    }
}

#[cfg(test)]
mod study_tests {
    use super::StudyConfig;

    #[test]
    fn each_study_goal_requests_the_required_hycom_fields() {
        assert_eq!(StudyConfig { goal: "kuroshio_transport".into() }.requested_fields().unwrap(), vec!["u", "v", "w", "temperature", "salinity"]);
        assert_eq!(StudyConfig { goal: "full_ocean_state".into() }.requested_fields().unwrap(), vec!["u", "v", "w", "temperature", "salinity"]);
        assert_eq!(StudyConfig { goal: "current_field".into() }.requested_fields().unwrap(), vec!["u", "v"]);
        assert_eq!(StudyConfig { goal: "temperature_distribution".into() }.requested_fields().unwrap(), vec!["u", "v", "temperature"]);
        assert_eq!(StudyConfig { goal: "salinity_distribution".into() }.requested_fields().unwrap(), vec!["u", "v", "salinity"]);
        assert_eq!(StudyConfig { goal: "water_mass".into() }.requested_fields().unwrap(), vec!["u", "v", "temperature", "salinity"]);
    }

    #[test]
    fn unknown_study_goal_is_rejected() {
        assert!(StudyConfig { goal: "not_a_goal".into() }.requested_fields().is_err());
    }
}

#[cfg(test)]
mod observations_tests {
    use super::{ChlorophyllInputConfig, Config, ObservationsConfig};

    const MINIMAL: &str = r#"{
        "name": "test",
        "input": { "netcdf": { "region": {
            "longitude_min": 137.5, "longitude_max": 139.4,
            "latitude_min": 33.9, "latitude_max": 35.3 } } },
        "grid": { "depth_interval_m": 250.0, "deep_velocity_decay_scale_m": 1200.0,
            "terrain_vertical_scale": 5.0, "world_scale": 100000.0 },
        "simulation": { "dt_seconds": 0.01, "duration_seconds": 60.0, "steps_per_frame": 1,
            "steps_per_checkpoint": 600, "use_metal": true, "kuroshio_inflow": true },
        "render": { "enabled": true, "show_ocean_surface": true, "show_bathymetry_contours": true,
            "contour_interval_m": 100.0, "particle_trail_points": 48, "particle_speed_multiplier": 10.0,
            "seed_stride_x": 1, "seed_stride_y": 1 },
        "output": { "root": "runs/test", "save_checkpoints": false, "save_final": false }
    }"#;

    fn config_with_chlorophyll(chl: serde_json::Value) -> Config {
        let mut json: serde_json::Value = serde_json::from_str(MINIMAL).unwrap();
        json["input"]["observations"] = serde_json::json!({ "chlorophyll": chl });
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn absent_observations_section_keeps_legacy_glob_behavior() {
        let config: Config = serde_json::from_str(MINIMAL).unwrap();
        assert!(config.input.observations.chlorophyll.is_none());
        assert!(config.chlorophyll().is_none());
        config.validate().unwrap();
    }

    #[test]
    fn chlorophyll_defaults_match_the_documented_anchor() {
        let parsed: ObservationsConfig = serde_json::from_str(r#"{ "chlorophyll": {} }"#).unwrap();
        let chl = parsed.chlorophyll.unwrap();
        assert!(chl.enabled);
        assert!(chl.erddap_url.contains("erdMH1chla8day"));
        assert_eq!(chl.variable, "chlorophyll");
        assert!((chl.background_mg_m3 - 0.10).abs() < 1.0e-12);
        assert!((chl.nearest_radius_deg - 0.75).abs() < 1.0e-12);
        assert!((chl.c_chl_g_g - 50.0).abs() < 1.0e-12);
        assert!(chl.time.is_none(), "time must be explicit for fetching");
    }

    #[test]
    fn disabled_chlorophyll_is_not_used() {
        let config = config_with_chlorophyll(serde_json::json!({ "enabled": false }));
        config.validate().unwrap();
        assert!(config.input.observations.chlorophyll.is_some());
        assert!(config.chlorophyll().is_none(), "enabled=false must disable loading");
    }

    #[test]
    fn chlorophyll_validation_rejects_bad_url_and_nonpositive_assumptions() {
        let bad_url = config_with_chlorophyll(serde_json::json!({ "erddap_url": "ftp://example.com" }));
        assert!(bad_url.validate().is_err());
        let bad_c_chl = config_with_chlorophyll(serde_json::json!({ "c_chl_g_g": 0.0 }));
        assert!(bad_c_chl.validate().is_err());
        let bad_radius = config_with_chlorophyll(serde_json::json!({ "nearest_radius_deg": -1.0 }));
        assert!(bad_radius.validate().is_err());
        let bad_time = config_with_chlorophyll(serde_json::json!({ "time": "2019-09-02" }));
        assert!(bad_time.validate().is_err());
        let ok = config_with_chlorophyll(serde_json::json!({ "time": "2019-09-02T00:00:00Z" }));
        ok.validate().unwrap();
    }

    #[test]
    fn chlorophyll_region_expands_netcdf_region_by_margin() {
        let config = config_with_chlorophyll(serde_json::json!({ "margin_deg": 0.05 }));
        let chl = config.chlorophyll().unwrap();
        let (lon0, lon1, lat0, lat1) = config.chlorophyll_region(chl).unwrap();
        assert!((lon0 - 137.45).abs() < 1.0e-9);
        assert!((lon1 - 139.45).abs() < 1.0e-9);
        assert!((lat0 - 33.85).abs() < 1.0e-9);
        assert!((lat1 - 35.35).abs() < 1.0e-9);
        // 明示 region は margin より優先される。
        let explicit = config_with_chlorophyll(serde_json::json!({
            "region": { "longitude_min": 130.0, "longitude_max": 140.0,
                "latitude_min": 30.0, "latitude_max": 36.0 },
            "margin_deg": 5.0
        }));
        let chl = explicit.chlorophyll().unwrap();
        assert_eq!(explicit.chlorophyll_region(chl).unwrap(), (130.0, 140.0, 30.0, 36.0));
    }

    #[test]
    fn chlorophyll_output_path_defaults_under_output_root_and_honors_override() {
        let config = config_with_chlorophyll(serde_json::json!({ "time": "2019-09-02T00:00:00Z" }));
        let chl = config.chlorophyll().unwrap();
        let path = config.chlorophyll_output_path(chl);
        assert_eq!(path.to_string_lossy(), "runs/test/observations/chl_erdMH1chla8day_2019-09-02.csv");
        let overridden = config_with_chlorophyll(serde_json::json!({ "file": "custom/obs.csv" }));
        let chl = overridden.chlorophyll().unwrap();
        assert_eq!(overridden.chlorophyll_output_path(chl).to_string_lossy(), "custom/obs.csv");
        let _ = ChlorophyllInputConfig::default();
    }
}
