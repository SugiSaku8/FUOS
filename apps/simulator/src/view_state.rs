//! ビューワーの表示状態（コントロールパネルと共有）。
//!
//! ここにある設定はすべて「表示のみ」。ソルバー・入力データは変更しない。
//! egui に依存しない純粋な状態として持ち、単体テストで検証できるようにする。

use s_renderer::{
    BathymetryPalette, FlowColorMode, FlowDisplayOptions, GeoRegion, LandStyle, SectionAxis,
    SectionColor, SectionOptions, TerrainStyle,
};
use s_renderer::upwelling::{LayerWStat, UpwellingHotspot};

/// 観測モード（流線・粒子の色分け）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// 流向トレーサー（シアン一色）。
    Neutral,
    /// 水温偏差＋上昇/下降ハイライト。
    Temperature,
    /// 湧昇（鉛直流 w）の発散カラー。
    Upwelling,
    /// 水平流速の大きさ。
    Speed,
    /// 水塊の起源深度（浅い起源=黄 / 深い起源=紫）。
    Origin,
    /// 表層プランクトン（植物プランクトン P）の濃度。
    /// 低い=暗青緑 → 高い=黄緑。湧昇域のブルームと表層流の対応を見る。
    Plankton,
    /// 塩分濃度 (PSU)。
    /// 低い=青 → 高い=赤。河川流入による淡水プルームの拡散を観察する。
    Salinity,
}

impl ViewMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Neutral => "海流",
            Self::Temperature => "水温",
            Self::Upwelling => "湧昇",
            Self::Speed => "流速",
            Self::Origin => "起源",
            Self::Plankton => "プランクトン",
            Self::Salinity => "塩分",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Neutral => "流向をシアン一色のトレーサーで表示します。",
            Self::Temperature => "水温偏差で色分けします（緑=上昇 / 橙=下降 / 暖色=暖水 / 寒色=冷水）。",
            Self::Upwelling => "鉛直流 w で色分けします（暖色=上昇 / 寒色=下降）。深海から上がる湧昇の観察用。",
            Self::Speed => "水平流速の大きさで色分けします（青=遅い → 赤=速い）。",
            Self::Origin => "粒子の起源深度で色分けします（黄=浅い起源 / 紫=深い起源）。深い起源の水が浅い層に見えれば湧昇の証拠です。",
            Self::Plankton => "植物プランクトン濃度で色分けします（暗青緑=少ない → 黄緑=ブルーム）。粒子は自身の深さの濃度で色付き、表層だけではありません。ボリューム表示・鉛直断面（P/D/N/Si）・鉛直プロファイルで 3次元構造を観察できます。初期場は衛星観測アンカー（以深は仮定）、時間発展は NPZD+Si モデル（実水温・実塩分・太陽光・河川栄養塩・海底再鉱化に駆動）です。",
            Self::Salinity => "塩分濃度で色分けします（青=淡水 / 赤=高塩分）。河川流入による淡水プルームの拡散を観察します。",
        }
    }

    /// モードのアクセント色（バッジ・凡例用）。
    pub fn accent(self) -> [f32; 3] {
        match self {
            Self::Neutral => [0.0, 0.75, 0.86],
            Self::Temperature => [0.95, 0.55, 0.15],
            Self::Upwelling => [1.0, 0.42, 0.10],
            Self::Speed => [0.55, 0.75, 0.25],
            Self::Origin => [0.62, 0.35, 0.95],
            Self::Plankton => [0.35, 0.85, 0.30],
            Self::Salinity => [0.2, 0.5, 0.9],
        }
    }

    fn flow_color_mode(self) -> FlowColorMode {
        match self {
            Self::Neutral => FlowColorMode::Neutral,
            Self::Temperature => FlowColorMode::Temperature,
            Self::Upwelling => FlowColorMode::Vertical,
            Self::Speed => FlowColorMode::Speed,
            Self::Origin => FlowColorMode::OriginDepth,
            Self::Plankton => FlowColorMode::Plankton,
            Self::Salinity => FlowColorMode::Salinity,
        }
    }
}

/// コントロールパネルのタブ（情報整理: 何を見る / どこを見る / 河川 / 詳細解析 / 地形）。
/// 長い一本スクロールを避け、「やりたいこと」ごとに設定をまとめる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelTab {
    /// 観測モードと流線の見た目。
    Observe,
    /// 深度バンドと表示領域。
    Area,
    /// 河川流入と淡水プルーム。
    Rivers,
    /// 湧昇抽出・w(z)・断面・プランクトンモデル。
    Analysis,
    /// 海底地形ビューと PNG 保存。
    Terrain,
}

impl PanelTab {
    pub const ALL: [PanelTab; 5] = [
        Self::Observe, Self::Area, Self::Rivers, Self::Analysis, Self::Terrain,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Observe => "観測",
            Self::Area => "範囲・深度",
            Self::Rivers => "河川",
            Self::Analysis => "解析",
            Self::Terrain => "地形・保存",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Observe => "色分けモードと流線の見た目",
            Self::Area => "深度バンドと経度・緯度の切り出し",
            Self::Rivers => "河川流入の状態と淡水プルームの観察",
            Self::Analysis => "湧昇抽出・w(z)・鉛直断面・プランクトンモデル",
            Self::Terrain => "海底地形ビューと PNG 書き出し",
        }
    }
}

/// 表示の再生状態（ビデオプレイヤー型のタイムファインダー）。
///
/// 計算スレッドはこの状態に関係なく**always 進む**。表示だけがこの状態に従う:
/// - [`Live`](Playback::Live): 遅延キュー前線（計算の約3秒前）に追従。
/// - [`Paused`](Playback::Paused): 過去を指したときの既定。**時刻だけ**停止。
///   流線（トレーサー）はその時刻の流場で流れ続けるので、シークした瞬間から
///   その時の海流が見える。完全に止めたいときは [`ViewState::tracer_freeze`]。
/// - [`Replaying`](Playback::Replaying): 停止地点から履歴を前へ再生。前線に追いつくと Live。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Playback {
    /// 遅延キュー前線（表示可能な最新 = 計算の約3秒前）に追従するライブ表示。
    Live,
    /// 時刻を停止（過去シークの既定・⏸ 停止）。流線はその時刻の流場で
    /// 流れ続ける（表示専用）。計算は裏で継続。
    Paused,
    /// 停止地点から履歴を前へ再生（▶ 再生）。表示前線に追いつくと自動で Live。
    /// 計算と履歴の記録は裏で続き、再生は保存データ＋直近RAMを読むだけ。
    Replaying,
}

impl Playback {
    pub fn label(self) -> &'static str {
        match self {
            Self::Live => "ライブ",
            Self::Paused => "停止",
            Self::Replaying => "再生",
        }
    }

    /// 遅延キュー前線に追従するライブ表示かどうか。
    pub fn follows_live(self) -> bool {
        matches!(self, Self::Live)
    }
}

/// 再生速度の選択肢（実時間1秒あたりに進めるシミュレーション秒）。
pub const REPLAY_SPEEDS: [f32; 6] = [0.5, 1.0, 2.0, 4.0, 8.0, 16.0];

/// 鉛直断面の生物スカラー背景の基準濃度 [mmol/m³]（表示用固定スケール）。
/// 砕屑物 D は表層ブルーム由来で ~0–2、栄養塩 N は深層 ~30、
/// ケイ酸 Si は深層 ~90 が目安（s-bio の初期プロファイルに対応）。
pub const SECTION_DETRITUS_REFERENCE_MMOL: f32 = 2.0;
pub const SECTION_NUTRIENT_REFERENCE_MMOL: f32 = 30.0;
pub const SECTION_SILICATE_REFERENCE_MMOL: f32 = 90.0;

/// ▶ 再生中の粒子（トレーサー）の見た目速度倍率。
///
/// 再生速度に合わせて流線も速く／遅く進める（表示専用・物理は不変）。
/// ライブ・停止は基準速度（×1）。粒子の歩幅は `speed_multiplier` で決まる
/// （dt ではなく格子幅基準の見た目歩幅）ので、この倍率をそこへ掛ける。
pub fn replay_particle_speed(playback: Playback, replay_speed: f32) -> f32 {
    match playback {
        Playback::Replaying => replay_speed.max(0.0),
        _ => 1.0,
    }
}

/// プランクトン場のデータソース。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanktonSource {
    /// 衛星観測スナップショットを固定表示（時間発展なし）。
    Observation,
    /// 衛星観測で初期場をアンカーした NPZ モデル（既定）。
    NpzAnchored,
    /// 純 NPZ モデル（観測なし・従来の挙動）。
    Npz,
}

impl PlanktonSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Observation => "衛星観測（固定）",
            Self::NpzAnchored => "観測初期化モデル",
            Self::Npz => "モデルのみ",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Observation => "衛星クロロフィル観測のスナップショットをそのまま表示します。時間発展はありません。表層のみ観測で、以深は仮定プロファイルです。",
            Self::NpzAnchored => "初期場は衛星クロロフィル観測でアンカー。その後の時間発展は NPZD+Si モデル（観測ではない）。栄養塩 N・ケイ酸 Si・動物プランクトン Z・砕屑物 D はモデル値です。",
            Self::Npz => "観測を使わない純粋な NPZD+Si モデル値です。湧昇→栄養塩供給→ブルームの過程をゼロから育てます。",
        }
    }
}

/// 読み込んだ衛星クロロフィル観測のメタ情報（パネル表示用）。
#[derive(Clone, Debug, Default)]
pub struct ChlObservationInfo {
    pub source: String,
    pub time: String,
    pub window: String,
    pub file: String,
    /// 海域水柱のうち観測でアンカーできた割合 0..1。
    pub anchored_fraction: f32,
    pub mean_chl_mg_m3: f32,
    pub max_chl_mg_m3: f32,
    /// アンカーに使った換算係数 [mmol N/m³ per mg/m³]（設定由来の仮定）。
    pub mg_to_mmol_n: f32,
    /// 換算に使った C:Chl 比 [g/g]（設定由来の仮定）。
    pub c_chl_g_g: f32,
}

/// 鉛直断面カーテンの設定。
#[derive(Clone, Debug)]
pub struct SectionState {
    pub enabled: bool,
    pub axis: SectionAxis,
    pub position_deg: f64,
    pub color: SectionColor,
    pub horizontal_samples: usize,
    /// 背景ヒートマップ（wなどの面内分布を半透明の面で表示）。
    pub fill: bool,
}

/// 海底地形のみビュー（スライド作成用・表示専用）。
///
/// 有効にすると流線・粒子・海面・プランクトン・断面などの動的オーバーレイを
/// 隠し、海底地形を深度別カラー＋陰影起伏で描く。地形データは変更しない。
#[derive(Clone, Debug)]
pub struct BathymetryState {
    /// 地形のみモードを有効にする。
    pub enabled: bool,
    /// 深度カラーパレット。
    pub palette: BathymetryPalette,
    /// カラーランプの深い端 [m]（正・下向き）。
    pub depth_max_m: f32,
    /// データの最大水深から深い端を自動設定する。
    pub auto_depth: bool,
    /// 陰影起伏の強さ 0..1。
    pub hillshade: f32,
    /// 等深線バンド（深度ごとの subtle な暗線）。
    pub contour_bands: bool,
    /// 等深線バンドの間隔 [m]。
    pub contour_interval_m: f32,
    /// 陸地の描画方法。
    pub land: LandStyle,
    /// 明色背景（スライド・印刷向き）。
    pub light_background: bool,
    /// 等深線（ライン）を重ねて描く。
    pub show_contour_lines: bool,
    /// 光源方位 [度]（0=東, 90=南, 225=北西）。
    pub sun_azimuth_deg: f32,
    /// 光源仰角 [度]。
    pub sun_elevation_deg: f32,
}

impl BathymetryState {
    fn new() -> Self {
        Self {
            enabled: false,
            palette: BathymetryPalette::DeepBlue,
            depth_max_m: 4000.0,
            auto_depth: true,
            hillshade: 0.65,
            contour_bands: true,
            contour_interval_m: 250.0,
            land: LandStyle::Neutral,
            light_background: false,
            show_contour_lines: true,
            sun_azimuth_deg: 225.0,
            sun_elevation_deg: 45.0,
        }
    }
}

/// コントロールパネルが編集し、描画ループが読む表示状態。
#[derive(Clone, Debug)]
pub struct ViewState {
    pub mode: ViewMode,
    /// コントロールパネルのタブ（情報整理）。
    pub panel_tab: PanelTab,
    pub max_depth_m: f32,
    /// 描画する深度帯 (浅い側, 深い側) [m]。
    pub depth_band: (f32, f32),
    /// 鉛直移動の表示強調倍率。
    pub vertical_boost: f32,
    /// 湧昇抽出しきい値 [mm/s]。0 でオフ。
    pub gate_mm_s: f32,
    pub upward_only: bool,
    /// 鉛直流カラーの基準 [mm/s]。
    pub vertical_reference_mm_s: f32,
    /// 流速カラーの基準 [m/s]。
    pub speed_reference_mps: f32,
    /// 流線本数の割合（0.05–1.0）。
    pub flow_fraction: f32,
    pub trail_points: usize,
    pub show_ocean_surface: bool,
    pub show_contours: bool,
    pub section: SectionState,
    /// 海底地形のみビュー（スライド作成用）。
    pub bathymetry: BathymetryState,
    /// 描画地形（GEBCO）の最大水深 [m]。auto_depth の深い端に使う。
    pub seabed_max_depth_m: f32,
    /// 湧昇中心の 3D マーカーを表示する。
    pub show_hotspots: bool,
    /// 表示する湧昇中心の数（1–24）。
    pub hotspot_count: usize,
    pub playback: Playback,
    /// 再生速度（実時間1秒あたりに進めるシミュレーション秒）。▶ 再生で使う。
    pub replay_speed: f32,
    /// 流線（トレーサー）を完全に凍結する（PNG 撮影用の明示オプション）。
    /// 既定は false。時刻停止（Paused）でも流線は流れ続けるのが既定で、
    /// 「その瞬間の流線が見えない」を防ぐ。表示専用・物理は不変。
    pub tracer_freeze: bool,
    pub lon_range: (f64, f64),
    pub lat_range: (f64, f64),
    /// 表示領域（この経度帯・緯度帯だけ表示）。既定は計算領域全体。
    /// 表示専用で、ソルバーの計算領域は変わらない。
    pub display_lon: (f64, f64),
    pub display_lat: (f64, f64),
    /// 粒子の再構築が必要な変更（深度バンド・流線本数・表示領域）で増える世代番号。
    pub particles_revision: u64,
    // ---- 表層プランクトン（観測アンカー / NPZ モデル・表示専用） ----
    /// プランクトン場のデータソース（観測固定 / 観測初期化 NPZ / 純 NPZ）。
    pub plankton_source: PlanktonSource,
    /// NPZ モデルを動かすか。
    pub bio_enabled: bool,
    /// 生物時間の加速倍率（実時間 1 秒あたりの生物秒）。0 で生物時間停止。
    pub bio_time_scale: f32,
    /// 珪藻の最大摂取率 Vmax [/day]。微細鞭毛藻は自動で ×0.6。
    pub bio_growth_per_day: f32,
    /// 動物プランクトン最大摂食率 Gmax [/day]。
    pub bio_grazing_per_day: f32,
    /// 植物プランクトン沈降速度 [m/day]。
    pub bio_sink_m_per_day: f32,
    /// P ヒートマップを 3D 表示するか。
    pub show_plankton_map: bool,
    /// ヒートマップをボリューム（深度バンド内の全層カーテン）で描くか。
    /// false なら単一層（plankton_map_depth_m）。true なら亜表層・中層の
    /// ブルームも実際の深さに描く（低濃度セルは透明）。
    pub plankton_map_volume: bool,
    /// ヒートマップの深さ [m]（最近傍モデル層を選ぶ・単一層モード）。
    pub plankton_map_depth_m: f32,
    /// プランクトンカラーの基準濃度 [mmol/m³]。
    pub plankton_reference_mmol: f32,
    /// ブルーム抽出しきい値 [mmol/m³]。0 でオフ。
    pub plankton_gate_mmol: f32,
    /// 塩分カラー範囲の下限 [PSU]（淡水側=青）。
    pub salinity_min_psu: f32,
    /// 塩分カラー範囲の上限 [PSU]（海水側=赤）。
    pub salinity_max_psu: f32,
    /// 塩分抽出しきい値 [PSU]。この濃度以下の線分だけ描く（淡水プルーム観察用）。0 でオフ。
    pub salinity_gate_psu: f32,
    /// 陸地に実河道（OSM 中心線）を描く。オフなら河口ビーコンのみ。
    pub show_river_channels: bool,
    // ---- プランクトン × 環境カップリング（表示専用の診断モデル） ----
    /// 塩分耐性（珪藻=海洋性・鞭毛藻=広塩性）を有効にする。
    pub bio_salinity_stress: bool,
    /// 淡水プルームの濁度による光減衰を有効にする。
    pub bio_plume_turbidity: bool,
    /// PAR の日周期（地方時・夜は成長ゼロ）を有効にする。
    pub bio_diurnal_light: bool,
    /// 光順応（実効 I_opt が経験光に追従）を有効にする。
    pub bio_photoacclimation: bool,
    /// 河川栄養塩（N・Si）の河口施肥を有効にする。
    pub bio_river_nutrients: bool,
    /// 海底再鉱化（沈降した有機物・珪酸殻を底層の N・Si へ戻す）を有効にする。
    /// 3次元の栄養塩循環を閉じる（オフで従来どおり埋没は損失）。
    pub bio_benthic_return: bool,
}

impl ViewState {
    pub fn new(
        max_depth_m: f32,
        lon_range: (f64, f64),
        lat_range: (f64, f64),
        trail_points: usize,
        show_ocean_surface: bool,
        show_contours: bool,
    ) -> Self {
        let max_depth_m = max_depth_m.max(1.0);
        Self {
            mode: ViewMode::Neutral,
            panel_tab: PanelTab::Observe,
            max_depth_m,
            depth_band: (0.0, max_depth_m),
            vertical_boost: 1.0,
            gate_mm_s: 0.0,
            upward_only: false,
            vertical_reference_mm_s: 2.0,
            speed_reference_mps: 1.0,
            flow_fraction: 1.0,
            trail_points: trail_points.max(2),
            show_ocean_surface,
            show_contours,
            section: SectionState {
                enabled: false,
                axis: SectionAxis::Longitude,
                position_deg: (lon_range.0 + lon_range.1) * 0.5,
                color: SectionColor::Vertical,
                horizontal_samples: 24,
                fill: true,
            },
            show_hotspots: false,
            hotspot_count: 8,
            playback: Playback::Live,
            replay_speed: 1.0,
            tracer_freeze: false,
            lon_range,
            lat_range,
            display_lon: lon_range,
            display_lat: lat_range,
            particles_revision: 0,
            bathymetry: BathymetryState::new(),
            seabed_max_depth_m: max_depth_m,
            plankton_source: PlanktonSource::NpzAnchored,
            bio_enabled: true,
            bio_time_scale: 20_000.0,
            bio_growth_per_day: 2.0,
            bio_grazing_per_day: 0.9,
            bio_sink_m_per_day: 1.0,
            show_plankton_map: false,
            plankton_map_volume: false,
            plankton_map_depth_m: 0.0,
            plankton_reference_mmol: 1.0,
            plankton_gate_mmol: 0.0,
            salinity_min_psu: 30.0,
            salinity_max_psu: 34.5,
            salinity_gate_psu: 0.0,
            show_river_channels: true,
            bio_salinity_stress: true,
            bio_plume_turbidity: true,
            bio_diurnal_light: true,
            bio_photoacclimation: true,
            bio_river_nutrients: true,
            bio_benthic_return: true,
        }
    }

    /// 観測モードを切り替える。湧昇モード初回は鉛直強調を自動で持ち上げる。
    pub fn set_mode(&mut self, mode: ViewMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        if mode == ViewMode::Upwelling && self.vertical_boost < 2.0 {
            self.vertical_boost = 50.0;
        }
    }

    /// 深度バンドを設定する。浅い側 ≦ 深い側 にクランプし、変更時のみ世代を進める。
    pub fn set_band(&mut self, shallow: f32, deep: f32) {
        let mut shallow = shallow.clamp(0.0, self.max_depth_m);
        let mut deep = deep.clamp(0.0, self.max_depth_m);
        if shallow > deep {
            std::mem::swap(&mut shallow, &mut deep);
        }
        if (self.depth_band.0 - shallow).abs() > 1.0e-3
            || (self.depth_band.1 - deep).abs() > 1.0e-3
        {
            self.depth_band = (shallow, deep);
            self.particles_revision += 1;
        }
    }

    /// 深度バンドのプリセット。
    pub fn apply_band_preset(&mut self, preset: BandPreset) {
        let (shallow, deep) = match preset {
            BandPreset::All => (0.0, self.max_depth_m),
            BandPreset::Surface => (0.0, 200.0_f32.min(self.max_depth_m)),
            BandPreset::Middle => (200.0_f32.min(self.max_depth_m), 1000.0_f32.min(self.max_depth_m)),
            BandPreset::Deep => (1000.0_f32.min(self.max_depth_m), self.max_depth_m),
        };
        self.set_band(shallow, deep);
    }

    /// 流線本数の割合を設定する（変更時のみ粒子を再構築）。
    pub fn set_fraction(&mut self, fraction: f32) {
        let fraction = fraction.clamp(0.05, 1.0);
        if (self.flow_fraction - fraction).abs() > 1.0e-4 {
            self.flow_fraction = fraction;
            self.particles_revision += 1;
        }
    }

    /// ▶/⏸ ボタン（P キー）のトグル。
    ///
    /// ライブ中は⏸で時刻を停止（Paused）。流線はその時刻の流場で流れ続ける。
    /// 停止中は▶でその地点から時刻を前へ進める（Replaying）。再生中は⏸で
    /// 再び時刻停止。計算は常に裏で進む。
    /// 最新（表示前線）へ戻るのは [`go_live`](Self::go_live)（⏭ ライブ / End）。
    pub fn toggle_playback(&mut self) {
        self.playback = match self.playback {
            Playback::Live => Playback::Paused,
            Playback::Paused => Playback::Replaying,
            Playback::Replaying => Playback::Paused,
        };
    }

    /// 表示前線（計算の約3秒前）へのライブ追従に戻る（⏭ ライブ / End）。
    pub fn go_live(&mut self) {
        self.playback = Playback::Live;
    }

    /// 流線（トレーサー）を流すか。表示専用の「流線凍結」（PNG 撮影用）の
    /// ときだけ止める。時刻停止（Paused）・再生（Replaying）・ライブの
    /// どの状態でも、流線は**表示中の流場**で流れ続ける。
    pub fn tracers_flowing(&self) -> bool {
        !self.tracer_freeze
    }

    /// 表示領域を設定する。計算領域内にクランプ・順序整理し、
    /// 極端に狭い帯は最小幅 0.05° に広げる。変更時のみ粒子を再構築する。
    pub fn set_region(&mut self, lon0: f64, lon1: f64, lat0: f64, lat1: f64) {
        let lon = ordered_span(lon0, lon1, self.lon_range, 0.05);
        let lat = ordered_span(lat0, lat1, self.lat_range, 0.05);
        if (self.display_lon.0 - lon.0).abs() > 1.0e-6
            || (self.display_lon.1 - lon.1).abs() > 1.0e-6
            || (self.display_lat.0 - lat.0).abs() > 1.0e-6
            || (self.display_lat.1 - lat.1).abs() > 1.0e-6
        {
            self.display_lon = lon;
            self.display_lat = lat;
            self.particles_revision += 1;
            self.clamp_section_position();
        }
    }

    /// 表示領域を計算領域全体へ戻す。
    pub fn reset_region(&mut self) {
        self.set_region(self.lon_range.0, self.lon_range.1, self.lat_range.0, self.lat_range.1);
    }

    /// 計算領域の中央半分だけを表示するプリセット。
    pub fn apply_region_center_half(&mut self) {
        let lon_center = (self.lon_range.0 + self.lon_range.1) * 0.5;
        let lon_quarter = (self.lon_range.1 - self.lon_range.0) * 0.25;
        let lat_center = (self.lat_range.0 + self.lat_range.1) * 0.5;
        let lat_quarter = (self.lat_range.1 - self.lat_range.0) * 0.25;
        self.set_region(
            lon_center - lon_quarter,
            lon_center + lon_quarter,
            lat_center - lat_quarter,
            lat_center + lat_quarter,
        );
    }

    /// 表示領域が計算領域より狭いか。
    pub fn region_active(&self) -> bool {
        (self.display_lon.0 - self.lon_range.0).abs() > 1.0e-6
            || (self.display_lon.1 - self.lon_range.1).abs() > 1.0e-6
            || (self.display_lat.0 - self.lat_range.0).abs() > 1.0e-6
            || (self.display_lat.1 - self.lat_range.1).abs() > 1.0e-6
    }

    /// 現在の表示領域（表示フィルタ・断面・診断で共有）。
    pub fn region(&self) -> GeoRegion {
        GeoRegion {
            lon: (self.display_lon.0 as f32, self.display_lon.1 as f32),
            lat: (self.display_lat.0 as f32, self.display_lat.1 as f32),
        }
    }

    /// 湧昇観察を解除して通常の表示へ戻す（キー 0）。
    ///
    /// プリセットが変えた設定（モード・鉛直強調・抽出・中心マーカー・
    /// 断面）だけを戻す。深度バンド・表示領域・流線本数など
    /// ユーザーの独立した設定は保持する。
    pub fn release_upwelling(&mut self) {
        self.mode = ViewMode::Neutral;
        self.vertical_boost = 1.0;
        self.gate_mm_s = 0.0;
        self.upward_only = false;
        self.show_hotspots = false;
        self.section.enabled = false;
    }

    /// 断面の向きを切り替え、位置を表示領域の中央へ戻す。
    pub fn set_section_axis(&mut self, axis: SectionAxis) {
        if self.section.axis == axis {
            return;
        }
        self.section.axis = axis;
        self.section.position_deg = match axis {
            SectionAxis::Longitude => (self.display_lon.0 + self.display_lon.1) * 0.5,
            SectionAxis::Latitude => (self.display_lat.0 + self.display_lat.1) * 0.5,
        };
    }

    /// 断面位置を表示領域内にクランプする。
    pub fn clamp_section_position(&mut self) {
        let range = match self.section.axis {
            SectionAxis::Longitude => self.display_lon,
            SectionAxis::Latitude => self.display_lat,
        };
        self.section.position_deg = self.section.position_deg.clamp(range.0, range.1);
    }

    /// 指定した地点に断面を合わせる（現在の軸の位置だけを変える）。
    pub fn focus_section_on(&mut self, longitude: f64, latitude: f64) {
        self.section.enabled = true;
        self.section.position_deg = match self.section.axis {
            SectionAxis::Longitude => longitude,
            SectionAxis::Latitude => latitude,
        };
        self.clamp_section_position();
    }

    /// 湧昇観察のワンクリックプリセット（すべて表示のみ）。
    ///
    /// 湧昇モード＋鉛直強調＋データ依存の抽出しきい値＋中心マーカー＋
    /// 最強中心への断面を一度に設定する。しきい値は現在の最大上昇の
    /// 30%（0.05–5 mm/s にクランプ）なので、弱い湧昇でも流線が消えない。
    pub fn apply_upwelling_preset(&mut self, max_up_mm_s: f32, hotspot: Option<&UpwellingHotspot>) {
        self.set_mode(ViewMode::Upwelling);
        if self.vertical_boost < 50.0 {
            self.vertical_boost = 50.0;
        }
        self.gate_mm_s = (max_up_mm_s.max(0.0) * 0.3).clamp(0.05, 5.0);
        self.upward_only = true;
        self.show_hotspots = true;
        self.section.enabled = true;
        self.section.fill = true;
        self.section.color = SectionColor::Vertical;
        if let Some(hotspot) = hotspot {
            self.focus_section_on(hotspot.longitude, hotspot.latitude);
        }
        self.panel_tab = PanelTab::Analysis;
    }

    /// プランクトン観察のワンクリックプリセット（すべて表示のみ・3次元）。
    ///
    /// プランクトンモード＋P ボリューム表示（全層カーテン）＋鉛直断面
    /// （P 背景・w 矢印）＋NPZ 起動＋時間加速を一度に設定し、全層バンドへ
    /// 切り替える。表層だけでなく亜表層・中層のブルーム、砕屑物の沈降、
    /// 深層栄養塩の蓄積を立体的に観察する。データソースは観測初期化 NPZ
    /// （観測ファイルが無ければ描画側が純 NPZ へフォールバック）。
    pub fn apply_plankton_preset(&mut self) {
        self.set_mode(ViewMode::Plankton);
        self.show_plankton_map = true;
        self.plankton_map_volume = true;
        self.plankton_source = PlanktonSource::NpzAnchored;
        self.bio_enabled = true;
        if self.bio_time_scale < 1_000.0 {
            self.bio_time_scale = 20_000.0;
        }
        self.apply_band_preset(BandPreset::All);
        // 鉛直断面で P の鉛直構造（亜表層極大・沈降）を見る。矢印は w。
        self.section.enabled = true;
        self.section.fill = true;
        self.section.color = SectionColor::Plankton;
        self.panel_tab = PanelTab::Analysis;
    }

    /// 塩分カラー範囲を設定する（表示専用）。0–40 PSU にクランプし、
    /// 順序を整え、最小幅 0.2 PSU を確保する。
    pub fn set_salinity_range(&mut self, min_psu: f32, max_psu: f32) {
        let mut lo = min_psu.clamp(0.0, 40.0);
        let mut hi = max_psu.clamp(0.0, 40.0);
        if lo > hi {
            std::mem::swap(&mut lo, &mut hi);
        }
        if hi - lo < 0.2 {
            let center = ((lo + hi) * 0.5).clamp(0.1, 39.9);
            lo = center - 0.1;
            hi = center + 0.1;
            // f32 の丸めで幅が 0.2 をわずかに下回ることがあるため、
            // 1 ulp ずつ持ち上げて最小幅を確実に保証する（即座に収束）。
            while hi - lo < 0.2 {
                hi = hi.next_up();
            }
        }
        self.salinity_min_psu = lo;
        self.salinity_max_psu = hi;
    }

    /// 現在の表層塩分の実測最小・最大から色範囲を自動調整する。
    /// 上下に 0.25 PSU の余白をとり、最小幅 0.5 PSU を確保する。
    pub fn auto_salinity_range(&mut self, data_min_psu: f32, data_max_psu: f32) {
        if !data_min_psu.is_finite() || !data_max_psu.is_finite() {
            return;
        }
        let mut lo = data_min_psu.min(data_max_psu) - 0.25;
        let mut hi = data_min_psu.max(data_max_psu) + 0.25;
        if hi - lo < 0.5 {
            let center = (lo + hi) * 0.5;
            lo = center - 0.25;
            hi = center + 0.25;
            while hi - lo < 0.5 {
                hi = hi.next_up();
            }
        }
        self.set_salinity_range(lo, hi);
    }

    /// 淡水プルーム観察のワンクリックプリセット（すべて表示のみ）。
    ///
    /// 塩分モード＋表層バンド＋プルームが見やすい色範囲（30–34.5 PSU）に
    /// 一度に設定する。湧昇抽出・中心マーカー・断面はオフにして
    /// プルーム観察に集中する。表示領域はユーザー設定を保持する。
    pub fn apply_salinity_preset(&mut self) {
        self.set_mode(ViewMode::Salinity);
        self.apply_band_preset(BandPreset::Surface);
        self.set_salinity_range(30.0, 34.5);
        self.salinity_gate_psu = 0.0;
        self.vertical_boost = 1.0;
        self.gate_mm_s = 0.0;
        self.upward_only = false;
        self.show_hotspots = false;
        self.section.enabled = false;
        self.panel_tab = PanelTab::Rivers;
    }

    /// 特定の河口に注目してプルームを観察する。表示領域を河口周辺の
    /// ボックス（±0.18° 経度 / ±0.15° 緯度）に切り出す（領域内にクランプ）。
    pub fn apply_river_preset(&mut self, longitude: f64, latitude: f64) {
        self.apply_salinity_preset();
        self.set_region(longitude - 0.18, longitude + 0.18, latitude - 0.15, latitude + 0.15);
    }

    /// 河口のブルーム（河川施肥 × プランクトン）を観察するプリセット。
    ///
    /// プランクトン観察設定に加えて表示領域を河口周辺に切り出し、
    /// 河川栄養塩の施肥を有効にする。河口の施肥 → プルーム縁での
    /// ブルーム（塩分耐性で珪藻は淡水コアを避ける）を観察する。
    pub fn apply_estuary_bloom_preset(&mut self, longitude: f64, latitude: f64) {
        self.apply_plankton_preset();
        self.set_region(longitude - 0.18, longitude + 0.18, latitude - 0.15, latitude + 0.15);
        self.bio_river_nutrients = true;
        self.panel_tab = PanelTab::Analysis;
    }

    /// 黒潮・流速観察のワンクリックプリセット（すべて表示のみ）。
    /// 流速モード＋表層バンド＋黒潮が見やすい基準流速に設定する。
    pub fn apply_speed_preset(&mut self) {
        self.set_mode(ViewMode::Speed);
        self.apply_band_preset(BandPreset::Surface);
        self.speed_reference_mps = 1.5;
        self.vertical_boost = 1.0;
        self.gate_mm_s = 0.0;
        self.upward_only = false;
        self.show_hotspots = false;
        self.section.enabled = false;
        self.panel_tab = PanelTab::Observe;
    }

    /// 表示設定を既定へ戻す（ソルバー・入力データは変更しない）。
    /// 流線本数・軌跡長・生物パラメータなどユーザーの独立設定は保持する。
    pub fn reset_display(&mut self) {
        self.mode = ViewMode::Neutral;
        self.apply_band_preset(BandPreset::All);
        self.reset_region();
        self.vertical_boost = 1.0;
        self.gate_mm_s = 0.0;
        self.upward_only = false;
        self.vertical_reference_mm_s = 2.0;
        self.speed_reference_mps = 1.0;
        self.show_hotspots = false;
        self.section.enabled = false;
        self.set_salinity_range(30.0, 34.5);
        self.salinity_gate_psu = 0.0;
        self.plankton_gate_mmol = 0.0;
        self.show_plankton_map = false;
        self.plankton_map_volume = false;
        self.bathymetry.enabled = false;
        self.tracer_freeze = false;
        self.panel_tab = PanelTab::Observe;
    }

    /// 流線・粒子の表示スタイル。
    pub fn flow_options(&self) -> FlowDisplayOptions {
        FlowDisplayOptions {
            color_mode: self.mode.flow_color_mode(),
            depth_band: self.depth_band,
            vertical_gate_mps: self.gate_mm_s.max(0.0) * 1.0e-3,
            upward_only: self.upward_only,
            vertical_boost: self.vertical_boost,
            speed_reference_mps: self.speed_reference_mps,
            vertical_reference_mps: self.vertical_reference_mm_s.max(0.01) * 1.0e-3,
            origin_reference_depth_m: self.max_depth_m,
            plankton_reference_mmol: self.plankton_reference_mmol.max(0.01),
            plankton_gate_mmol: self.plankton_gate_mmol.max(0.0),
            salinity_min_psu: self.salinity_min_psu,
            salinity_max_psu: self.salinity_max_psu,
            salinity_gate_psu: self.salinity_gate_psu,
            region: self.region(),
        }
    }

    /// 地形のみモード（動的オーバーレイを隠して海底だけを描く）。
    pub fn terrain_only(&self) -> bool {
        self.bathymetry.enabled
    }

    /// 地形のみモードの ON/OFF。
    pub fn set_bathymetry_enabled(&mut self, enabled: bool) {
        self.bathymetry.enabled = enabled;
        if enabled {
            self.sync_bathymetry_depth();
        }
    }

    /// 描画地形の最大水深を記録する（起動時に一度）。
    pub fn set_seabed_max_depth(&mut self, depth_m: f32) {
        self.seabed_max_depth_m = depth_m.max(1.0);
        self.sync_bathymetry_depth();
    }

    /// auto_depth が有効ならカラーランプの深い端をデータの最大水深に合わせる。
    pub fn sync_bathymetry_depth(&mut self) {
        if self.bathymetry.auto_depth {
            self.bathymetry.depth_max_m = self.seabed_max_depth_m.max(1.0);
        }
    }

    /// 地形の表示スタイル（深度別カラー・陰影起伏）。無効時は従来配色。
    pub fn terrain_style(&self) -> TerrainStyle {
        if !self.bathymetry.enabled {
            return TerrainStyle::legacy();
        }
        TerrainStyle::bathymetric(
            self.bathymetry.palette,
            self.bathymetry.land,
            0.0,
            self.bathymetry.depth_max_m.max(1.0),
            self.bathymetry.hillshade,
            self.bathymetry.contour_bands,
            self.bathymetry.contour_interval_m,
            0.35,
            self.bathymetry.sun_azimuth_deg.to_radians(),
            self.bathymetry.sun_elevation_deg.to_radians(),
        )
    }

    /// シーンの背景（クリア）色。通常モードは従来の濃紺。
    pub fn scene_background(&self) -> [f32; 3] {
        if !self.bathymetry.enabled {
            [0.02, 0.08, 0.15]
        } else if self.bathymetry.light_background {
            [0.93, 0.95, 0.97]
        } else {
            [0.02, 0.06, 0.11]
        }
    }

    /// 鉛直断面の表示スタイル。
    pub fn section_options(&self) -> SectionOptions {
        SectionOptions {
            axis: self.section.axis,
            position_deg: self.section.position_deg,
            color: self.section.color,
            horizontal_samples: self.section.horizontal_samples,
            vertical_boost: self.vertical_boost,
            vertical_reference_mps: self.vertical_reference_mm_s.max(0.01) * 1.0e-3,
            speed_reference_mps: self.speed_reference_mps,
            depth_band: self.depth_band,
            region: self.region(),
        }
    }
}

/// 範囲を領域内にクランプ・順序整理し、最小幅を確保する。
fn ordered_span(a: f64, b: f64, domain: (f64, f64), min_span: f64) -> (f64, f64) {
    let mut a = a.clamp(domain.0, domain.1);
    let mut b = b.clamp(domain.0, domain.1);
    if a > b {
        std::mem::swap(&mut a, &mut b);
    }
    if b - a < min_span {
        let center = (a + b) * 0.5;
        a = (center - min_span * 0.5).max(domain.0);
        b = (a + min_span).min(domain.1);
        a = (b - min_span).max(domain.0);
    }
    (a, b)
}

/// 深度バンドのプリセット。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandPreset {
    All,
    Surface,
    Middle,
    Deep,
}

impl BandPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "全層",
            Self::Surface => "表層 0–200m",
            Self::Middle => "中層 200–1000m",
            Self::Deep => "深層 1000m–",
        }
    }
}

/// 描画ループが毎フレーム更新する統計（パネル表示用・読み取り専用）。
#[derive(Clone, Debug, Default)]
pub struct PanelStats {
    pub fps: f32,
    pub displayed_step: u64,
    pub computed_step: u64,
    pub computed_time: f64,
    pub finished: bool,
    pub flow_vertices: usize,
    pub band_seed_count: usize,
    pub max_up_mm_s: f32,
    pub max_down_mm_s: f32,
    /// 現在の深度バンド内の湧昇中心（強い順）。
    pub hotspots: Vec<UpwellingHotspot>,
    /// 各モデル層の鉛直流統計（w(z) チャート用）。
    pub w_profile: Vec<LayerWStat>,
    /// NPZ モデルの統計（表層 P・ブルーム面積率・総量・生物時間・3D 診断）。
    pub bio: s_bio::BioStats,
    /// 層ごとの生物プロファイル（P/D/N/Si の鉛直チャート用・約0.5秒ごと更新）。
    pub bio_profile: Vec<s_bio::BioLayerStat>,
    /// 表層平均 P の時系列（スパークライン用・約0.5秒ごとに追記）。
    pub bio_history: Vec<f32>,
    /// 衛星クロロフィル観測のメタ情報（読み込めた場合のみ）。
    pub chl: Option<ChlObservationInfo>,
    /// 河川流入の設定情報（パネル表示用・起動時に設定から読む）。
    pub rivers: Vec<RiverInfo>,
    /// 表示領域内の表層塩分サマリ（淡水プルーム診断用・約0.5秒ごと更新）。
    pub surface_salinity: Option<SurfaceSalinityStats>,
}

/// 河川流量のデータソース（設定由来・パネル表示用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiverSource {
    /// 平年値（固定値）。
    Normal,
    /// 実観測時系列 CSV。
    TimeSeries,
    /// リアルタイム水文 API（取得してキャッシュ）。
    Api,
}

impl RiverSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "平年値",
            Self::TimeSeries => "時系列CSV",
            Self::Api => "リアルタイムAPI",
        }
    }
}

/// 河川の実河道データ（OSM 中心線・表示専用）の概要。
#[derive(Clone, Debug)]
pub struct RiverChannelInfo {
    /// 本流の概算延長 [km]。
    pub length_km: f32,
    /// 中心線の点数（全流路）。
    pub points: usize,
    /// 中心線の本数（1=本流のみ、2以上=分流・側流路あり）。
    pub paths: usize,
    /// 河口付近の代表河道幅 [m]。
    pub width_m: f32,
}

/// 河川流入の設定情報（パネル表示用・読み取り専用）。
#[derive(Clone, Debug)]
pub struct RiverInfo {
    pub id: String,
    /// 表示名（既知の河川は日本語名）。
    pub name: String,
    pub enabled: bool,
    pub longitude: f64,
    pub latitude: f64,
    pub flow_m3_s: f64,
    pub temperature_c: f64,
    pub salinity_psu: f64,
    /// 河川の硝酸塩濃度 [mmol N/m³]（平年値の仮定・表示専用施肥）。
    pub nitrate_mmol_m3: f64,
    /// 河川の溶存ケイ酸濃度 [mmol Si/m³]（平年値の仮定）。
    pub silicate_mmol_m3: f64,
    pub depth_layers: usize,
    pub source: RiverSource,
    /// 実河道データ（OSM）の概要。未取得・未照合なら None。
    pub channel: Option<RiverChannelInfo>,
}

impl RiverInfo {
    pub fn from_config(cfg: &crate::config::RiverConfig) -> Self {
        let source = if cfg.api_url.is_some() {
            RiverSource::Api
        } else if cfg.time_series_file.is_some() {
            RiverSource::TimeSeries
        } else {
            RiverSource::Normal
        };
        Self {
            id: cfg.id.clone(),
            name: river_display_name(&cfg.id),
            enabled: cfg.enabled,
            longitude: cfg.longitude,
            latitude: cfg.latitude,
            flow_m3_s: cfg.flow_m3_s,
            temperature_c: cfg.temperature_c,
            salinity_psu: cfg.salinity_psu,
            nitrate_mmol_m3: cfg.nitrate_mmol_m3,
            silicate_mmol_m3: cfg.silicate_mmol_m3,
            depth_layers: cfg.depth_layers,
            source,
            channel: None,
        }
    }
}

/// 既知の河川 ID → 日本語名。未知の ID は読みやすく整形して返す。
fn river_display_name(id: &str) -> String {
    let lower = id.to_ascii_lowercase();
    for (key, name) in [
        ("fuji", "富士川"),
        ("abe", "安倍川"),
        ("ooi", "大井川"),
        ("kano", "狩野川"),
        ("tenryu", "天竜川"),
    ] {
        if lower.contains(key) {
            return name.to_owned();
        }
    }
    id.trim_end_matches("_river").replace('_', " ")
}

/// 表示領域内の表層塩分サマリ（パネル診断用・表示専用）。
#[derive(Clone, Copy, Debug, Default)]
pub struct SurfaceSalinityStats {
    pub min_psu: f32,
    pub mean_psu: f32,
    pub max_psu: f32,
    /// 塩分 33 PSU 未満の海域セルの割合 0..1（淡水の影響）。
    pub fresh_fraction: f32,
    pub water_cells: usize,
}

/// タイムライン上の位置の状態（全範囲スライダーのゾーン表示・ツールチップ用）。
///
/// スライダーは常にシミュレーション全体 [0, max_time] を表す。
/// 過去は保存データ（チェックポイント）から読み込むので、計算済み範囲は
/// まるごとシークできる。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineZone {
    /// 表示前線以下（シーク可能・過去は保存データから読み込んで再生）。
    Seekable,
    /// 計算済みだが3秒遅延バッファ内でまだ表示前線に届いていない（シーク不可 → 前線へ）。
    ComputedPending,
    /// まだ計算していない未来（シーク不可 → 前線へ）。
    Uncomputed,
}

/// タイムライン表示用の情報。
///
/// 3つの時計の構造をパネルに明示するためのデータ:
/// - **ソルバー時計**: `dt_seconds` × step → `computed_time`（計算済み最新）。
///   計算は表示状態に関係なく常に進む。
/// - **履歴 = 保存データ**: `checkpoint_interval_steps` ごとにディスクへ保存
///   （`checkpoint_dir`）。過去へのシーク・再生は保存データから読み込む。
///   RAM は直近の細バッファ（`ram_len` / `ram_start_time`）だけ。
/// - **表示時計**: 遅延キュー（`delay_seconds`）を通った表示前線 [`end_time`]
///   （= 計算の約3秒前）。ライブ表示はこれに追従。過去を指すと停止（Paused）、
///   ▶再生でその地点から履歴を前へ再生し、前線に追いつくとライブに戻る。
///   [`displayed_time`] は現在の表示時刻（再生中は連続的なプレイヘッド）。
/// 生物時計（加速された別時計）は `PanelStats.bio` 側が持つ。
#[derive(Clone, Debug, Default)]
pub struct TimelineInfo {
    /// シーク可能な点数（保存点 + 直近 RAM + t=0 アンカーの統合）。
    pub history_len: usize,
    pub start_time: f64,
    /// 表示前線（遅延キューを通った表示可能な最新時刻 = 計算の約3秒前）。
    /// シーク・再生はこの時刻までにクランプされる。橙の計算前線はこれより先行する。
    pub end_time: f64,
    pub displayed_time: f64,
    pub max_time: f64,
    pub delay_seconds: f32,
    /// ソルバーの時間刻み [s]。
    pub dt_seconds: f32,
    /// 直近 RAM 快照の間隔 [ステップ]。
    pub snapshot_interval_steps: u64,
    /// 履歴のおおよその RAM 使用量 [bytes]（直近リング + 読込キャッシュ）。
    pub history_bytes: u64,
    /// 表示中のステップ番号。
    pub displayed_step: u64,
    /// 計算済みの最新時刻 [s]（表示より先行する）。
    pub computed_time: f64,
    /// HYCOM 快照の日付（Unix エポック秒）。日付情報なしなら None。
    pub start_epoch: Option<f64>,
    /// 索引しているディスク保存点（チェックポイント）の数。
    pub checkpoint_count: usize,
    /// チェックポイントの保存間隔 [ステップ]。
    pub checkpoint_interval_steps: u64,
    /// 保存点の時刻一覧（タイムラインのティック表示用）。
    pub checkpoint_times: Vec<f64>,
    /// 保存点のディスク使用量合計 [bytes]。
    pub checkpoint_bytes: u64,
    /// 保存ディレクトリ（保存が無効なら None = 全期間 RAM 保持）。
    pub checkpoint_dir: Option<String>,
    /// 直近 RAM リングの点数。
    pub ram_len: usize,
    /// 直近 RAM リングの最古時刻（これより過去は保存データから読む）。
    pub ram_start_time: Option<f64>,
    /// 現在の表示フレームがディスクの保存データから読み込まれたものか。
    pub displayed_from_disk: bool,
}

impl TimelineInfo {
    /// シミュレーション全体 [0, `max_time`] での時刻 t の位置（0–1）。
    pub fn total_fraction(&self, t: f64) -> f32 {
        (t / self.max_time.max(1.0e-9)).clamp(0.0, 1.0) as f32
    }

    /// 時刻 t に対応するステップ番号の概算（ホバー表示用）。
    /// 実際のシークは最近傍のスナップショットにスナップする。
    pub fn estimate_step(&self, t: f64) -> u64 {
        if self.dt_seconds <= 0.0 {
            return 0;
        }
        (t / self.dt_seconds as f64).round().max(0.0) as u64
    }

    /// 計算済み最新時刻の全体進捗（0–1）。スライダーの橙前線に使う。
    pub fn computed_fraction(&self) -> f32 {
        self.total_fraction(self.computed_time)
    }

    /// 時刻 t を再生可能範囲 [start_time, end_time] にクランプする。
    /// 過去は保存データ（チェックポイント）が覆うので、未計算ゾーンへの
    /// ドラッグだけが計算前線（最新快照）にスナップする。
    pub fn clamp_to_seekable(&self, t: f64) -> f64 {
        let hi = self.end_time.max(self.start_time);
        t.clamp(self.start_time, hi)
    }

    /// 全範囲スライダーの位置（0–1）に対応する時刻 [s]。
    pub fn time_at_total_fraction(&self, fraction: f32) -> f64 {
        fraction.clamp(0.0, 1.0) as f64 * self.max_time.max(1.0e-9)
    }

    /// 目標時刻を、再生可能範囲へクランプした全範囲スライダーの
    /// seek fraction（0–1）に変換する。
    pub fn seek_fraction_for_time(&self, t: f64) -> f32 {
        (self.clamp_to_seekable(t) / self.max_time.max(1.0e-9)).clamp(0.0, 1.0) as f32
    }

    /// 時刻 t がスライダーのどのゾーンにあるか（ホバー説明用）。
    /// 表示前線以下はシーク可能。前線〜計算前線は3秒遅延バッファ（表示待ち）。
    pub fn zone_at(&self, t: f64) -> TimelineZone {
        if t <= self.end_time {
            TimelineZone::Seekable
        } else if t <= self.computed_time {
            TimelineZone::ComputedPending
        } else {
            TimelineZone::Uncomputed
        }
    }
}

/// 目標時刻に最も近いスナップショットの添字（履歴が空なら None）。
/// 同距離なら古い側の添字を返す（安定したシーク）。
pub fn nearest_snapshot_index(times: &[f64], target: f64) -> Option<usize> {
    times
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (**a - target).abs().total_cmp(&(**b - target).abs()))
        .map(|(index, _)| index)
}

/// パネル操作のうち、描画ループ側の処理が必要なアクション。
///
/// シーク系はすべて「表示のみ」。ソルバー・履歴は変更しない。
#[derive(Clone, Debug, Default)]
pub struct UiActions {
    /// シミュレーション全体 [0, max_time] の位置（0–1）へシークする。
    /// パネル側でシーク可能窓にクランプ済み。描画側も時刻に変換して
    /// 最近傍のスナップショットへ表示を切り替える（計算は継続）。
    pub seek_fraction: Option<f32>,
    /// 計算済みの最新時点へ進み、ライブ追従を再開する。
    pub seek_latest: bool,
    /// 履歴の先頭時点へ戻る（過去表示・計算は継続）。
    pub seek_start: bool,
    /// 現在表示中のスナップショットから相対移動（±1 = 1スナップショット）。
    pub seek_relative: Option<i32>,
    /// NPZ モデルを初期状態へ戻す。
    pub bio_reset: bool,
    /// 現在のメインビューを PNG として保存する（スライド用）。
    pub capture_png: bool,
}

/// 表示前線 `end_time` 以下の最後の快照添字（シーク可能な上限）。
/// 履歴には計算前線までの点が入るが、表示できるのは遅延キュー前線まで。
pub fn seekable_last_index(times: &[f64], end_time: f64) -> usize {
    // times は昇順。end_time 以下の最後の点（なければ 0）。
    times.partition_point(|&t| t <= end_time).saturating_sub(1)
}

/// パネルのシーク操作を履歴スナップショットの添字に解決する（表示専用）。
///
/// 計算と履歴は一切変更しない。計算中に巻き戻してもソルバーは進み続け、
/// シークは「表示する快照」だけを切り替える。過去は保存データから読む。
/// 移動先は表示前線（`timeline.end_time`）までにクランプされる。
/// - `seek_latest` → 表示前線の快照（ライブ復帰）
/// - `seek_start` → 最古快照（計算開始時点）
/// - `seek_relative` → 表示中時刻から ±n（最近傍から数える）
/// - `seek_fraction` → 全範囲スライダー位置 → 再生可能範囲へクランプ → 最近傍
///
/// 移動先がない（履歴が空・相対移動が端に張り付く）場合は None。
pub fn resolve_seek_target(
    times: &[f64],
    displayed_time: f64,
    actions: &UiActions,
    timeline: &TimelineInfo,
) -> Option<usize> {
    if times.is_empty() {
        return None;
    }
    let last = seekable_last_index(times, timeline.end_time);
    if actions.seek_latest {
        return Some(last);
    }
    if actions.seek_start {
        return Some(0);
    }
    if let Some(delta) = actions.seek_relative {
        let current = nearest_snapshot_index(times, displayed_time).unwrap_or(last).min(last);
        let target = (current as i64 + delta as i64).clamp(0, last as i64) as usize;
        return if target != current { Some(target) } else { None };
    }
    actions.seek_fraction.map(|fraction| {
        let target = timeline.clamp_to_seekable(timeline.time_at_total_fraction(fraction));
        nearest_snapshot_index(times, target).unwrap_or(0).min(last)
    })
}

/// シーク後の再生状態。表示前線への到達（または明示的なライブ復帰）なら Live、
/// それ以外（過去を指した）は **Paused（停止）** が既定。▶ 再生でその地点から
/// 履歴を前へ再生できる。どちらの場合も計算は裏で継続する。
pub fn playback_after_seek(target_time: f64, end_time: f64, seek_latest: bool) -> Playback {
    if seek_latest || target_time >= end_time - 1.0e-6 {
        Playback::Live
    } else {
        Playback::Paused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ViewState {
        ViewState::new(3750.0, (137.5, 139.4), (33.9, 35.3), 48, true, true)
    }

    #[test]
    fn band_is_ordered_and_clamped_and_bumps_revision_only_on_change() {
        let mut view = state();
        assert_eq!(view.particles_revision, 0);
        view.set_band(1500.0, 300.0); // 逆順 → 入れ替え
        assert_eq!(view.depth_band, (300.0, 1500.0));
        assert_eq!(view.particles_revision, 1);
        view.set_band(300.0, 1500.0); // 同じ → 世代は進まない
        assert_eq!(view.particles_revision, 1);
        view.set_band(-100.0, 99999.0); // 範囲外 → クランプ
        assert_eq!(view.depth_band, (0.0, 3750.0));
        assert_eq!(view.particles_revision, 2);
    }

    #[test]
    fn presets_stay_inside_the_model_depth_range() {
        let mut view = state();
        for preset in [BandPreset::All, BandPreset::Surface, BandPreset::Middle, BandPreset::Deep] {
            view.apply_band_preset(preset);
            assert!(view.depth_band.0 <= view.depth_band.1);
            assert!(view.depth_band.0 >= 0.0);
            assert!(view.depth_band.1 <= view.max_depth_m);
        }
    }

    #[test]
    fn fraction_is_clamped_and_rebuilds_only_on_change() {
        let mut view = state();
        view.set_fraction(0.5);
        assert_eq!(view.particles_revision, 1);
        view.set_fraction(0.5);
        assert_eq!(view.particles_revision, 1);
        view.set_fraction(0.0);
        assert_eq!(view.flow_fraction, 0.05);
        assert_eq!(view.particles_revision, 2);
    }

    #[test]
    fn upwelling_mode_auto_boosts_vertical_motion_once() {
        let mut view = state();
        view.set_mode(ViewMode::Upwelling);
        assert_eq!(view.vertical_boost, 50.0);
        view.vertical_boost = 10.0; // ユーザーが下げたら尊重する
        view.set_mode(ViewMode::Neutral);
        view.set_mode(ViewMode::Upwelling);
        assert_eq!(view.vertical_boost, 10.0);
    }

    #[test]
    fn section_axis_switch_recenters_position() {
        let mut view = state();
        view.set_section_axis(SectionAxis::Latitude);
        assert!((view.section.position_deg - (33.9 + 35.3) * 0.5).abs() < 1.0e-9);
        view.section.position_deg = 999.0;
        view.clamp_section_position();
        assert_eq!(view.section.position_deg, 35.3);
    }

    #[test]
    fn flow_options_translate_units_correctly() {
        let mut view = state();
        view.gate_mm_s = 1.5;
        view.vertical_reference_mm_s = 2.0;
        view.mode = ViewMode::Upwelling;
        let options = view.flow_options();
        assert!((options.vertical_gate_mps - 0.0015).abs() < 1.0e-9);
        assert!((options.vertical_reference_mps - 0.002).abs() < 1.0e-9);
        assert_eq!(options.color_mode, FlowColorMode::Vertical);
    }

    #[test]
    fn origin_mode_maps_to_origin_depth_coloring() {
        let mut view = state();
        view.set_mode(ViewMode::Origin);
        let options = view.flow_options();
        assert_eq!(options.color_mode, FlowColorMode::OriginDepth);
        assert!((options.origin_reference_depth_m - 3750.0).abs() < 1.0e-3);
    }

    #[test]
    fn upwelling_preset_configures_observation() {
        let mut view = state();
        let hotspot = UpwellingHotspot {
            longitude: 138.62,
            latitude: 34.31,
            depth_m: 620.0,
            w_mps: 0.0024,
        };
        view.apply_upwelling_preset(2.4, Some(&hotspot));
        assert_eq!(view.mode, ViewMode::Upwelling);
        assert!(view.vertical_boost >= 50.0);
        assert!((view.gate_mm_s - 0.72).abs() < 1.0e-3, "gate adapts to 30% of max upwelling");
        assert!(view.upward_only);
        assert!(view.show_hotspots);
        assert!(view.section.enabled);
        assert!(view.section.fill);
        assert_eq!(view.section.color, SectionColor::Vertical);
        assert!((view.section.position_deg - 138.62).abs() < 1.0e-9);
    }

    #[test]
    fn preset_gate_clamps_for_weak_and_strong_fields() {
        let mut view = state();
        view.apply_upwelling_preset(0.0, None);
        assert!((view.gate_mm_s - 0.05).abs() < 1.0e-6);
        view.apply_upwelling_preset(100.0, None);
        assert!((view.gate_mm_s - 5.0).abs() < 1.0e-6);
    }

    #[test]
    fn focus_section_respects_axis_and_clamps() {
        let mut view = state();
        view.set_section_axis(SectionAxis::Latitude);
        view.focus_section_on(138.62, 34.31);
        assert!(view.section.enabled);
        assert!((view.section.position_deg - 34.31).abs() < 1.0e-9);
        view.focus_section_on(200.0, 99.0);
        assert_eq!(view.section.position_deg, 35.3);
    }

    #[test]
    fn region_is_ordered_clamped_and_bumps_revision_only_on_change() {
        let mut view = state();
        assert!(!view.region_active());
        view.set_region(139.0, 138.0, 35.0, 34.0); // 逆順 → 入れ替え
        assert_eq!(view.display_lon, (138.0, 139.0));
        assert_eq!(view.display_lat, (34.0, 35.0));
        assert_eq!(view.particles_revision, 1);
        assert!(view.region_active());
        view.set_region(138.0, 139.0, 34.0, 35.0); // 同じ → 世代は進まない
        assert_eq!(view.particles_revision, 1);
        view.set_region(0.0, 999.0, 0.0, 999.0); // 範囲外 → 計算領域へクランプ
        assert_eq!(view.display_lon, (137.5, 139.4));
        assert_eq!(view.display_lat, (33.9, 35.3));
        assert!(!view.region_active());
        // 極端に狭い帯は最小幅 0.05° に広げる。
        view.set_region(138.5, 138.5, 34.5, 34.5);
        assert!(view.display_lon.1 - view.display_lon.0 >= 0.05 - 1.0e-9);
        assert!(view.display_lat.1 - view.display_lat.0 >= 0.05 - 1.0e-9);
    }

    #[test]
    fn region_flows_into_display_and_section_options() {
        let mut view = state();
        view.set_region(138.0, 138.5, 34.0, 34.5);
        let flow = view.flow_options();
        assert_eq!(flow.region.lon, (138.0, 138.5));
        assert_eq!(flow.region.lat, (34.0, 34.5));
        let section = view.section_options();
        assert_eq!(section.region.lon, (138.0, 138.5));
        assert_eq!(section.region.lat, (34.0, 34.5));
    }

    #[test]
    fn section_position_clamps_to_display_region() {
        let mut view = state();
        view.set_region(138.0, 138.5, 34.0, 34.5);
        view.focus_section_on(139.0, 35.0); // 領域外 → 東端へクランプ
        assert!((view.section.position_deg - 138.5).abs() < 1.0e-9);
        view.set_section_axis(SectionAxis::Latitude);
        assert!((view.section.position_deg - 34.25).abs() < 1.0e-9, "recenter to region");
        // 領域を狭めると既存の断面位置も追従してクランプされる。
        view.section.position_deg = 34.4;
        view.set_region(138.0, 138.5, 34.0, 34.2);
        assert!((view.section.position_deg - 34.2).abs() < 1.0e-9);
    }

    #[test]
    fn center_half_preset_crops_the_middle() {
        let mut view = state();
        view.apply_region_center_half();
        assert!((view.display_lon.0 - 137.975).abs() < 1.0e-9);
        assert!((view.display_lon.1 - 138.925).abs() < 1.0e-9);
        assert!((view.display_lat.0 - 34.25).abs() < 1.0e-9);
        assert!((view.display_lat.1 - 34.95).abs() < 1.0e-9);
        view.reset_region();
        assert!(!view.region_active());
    }

    #[test]
    fn release_upwelling_restores_normal_display_but_keeps_user_settings() {
        let mut view = state();
        // ユーザーの独立設定（深度バンド・表示領域）は保持される。
        view.set_band(200.0, 1000.0);
        view.set_region(138.0, 138.5, 34.0, 34.5);
        let revision_before = view.particles_revision;
        view.apply_upwelling_preset(2.4, None);
        assert_eq!(view.mode, ViewMode::Upwelling);
        view.release_upwelling();
        assert_eq!(view.mode, ViewMode::Neutral);
        assert_eq!(view.vertical_boost, 1.0);
        assert_eq!(view.gate_mm_s, 0.0);
        assert!(!view.upward_only);
        assert!(!view.show_hotspots);
        assert!(!view.section.enabled);
        assert_eq!(view.depth_band, (200.0, 1000.0), "band is a separate user setting");
        assert_eq!(view.display_lon, (138.0, 138.5), "region is a separate user setting");
        assert_eq!(view.particles_revision, revision_before, "release must not rebuild particles");
        // 解除後に再度湧昇モードへ入ると自動強調が再び効く。
        view.set_mode(ViewMode::Upwelling);
        assert_eq!(view.vertical_boost, 50.0);
    }

    #[test]
    fn plankton_mode_maps_to_plankton_coloring_and_units() {
        let mut view = state();
        view.set_mode(ViewMode::Plankton);
        view.plankton_reference_mmol = 2.0;
        view.plankton_gate_mmol = 0.5;
        let options = view.flow_options();
        assert_eq!(options.color_mode, FlowColorMode::Plankton);
        assert!((options.plankton_reference_mmol - 2.0).abs() < 1.0e-6);
        assert!((options.plankton_gate_mmol - 0.5).abs() < 1.0e-6);
    }

    #[test]
    fn plankton_preset_configures_3d_observation() {
        let mut view = state();
        view.bio_time_scale = 0.0;
        view.apply_plankton_preset();
        assert_eq!(view.mode, ViewMode::Plankton);
        assert!(view.show_plankton_map);
        assert!(view.plankton_map_volume, "preset uses the volume (all-layer) map");
        assert!(view.bio_enabled);
        assert!(view.bio_time_scale >= 1_000.0, "time acceleration must be restored");
        assert_eq!(view.depth_band, (0.0, view.max_depth_m), "preset switches to the full-depth band");
        assert_eq!(view.plankton_source, PlanktonSource::NpzAnchored, "preset prefers the observation anchor");
        assert!(view.section.enabled, "preset opens a vertical section");
        assert_eq!(view.section.color, SectionColor::Plankton, "section background shows P");
    }

    #[test]
    fn plankton_source_defaults_to_observation_anchor() {
        let view = state();
        assert_eq!(view.plankton_source, PlanktonSource::NpzAnchored);
        assert!(PanelStats::default().chl.is_none(), "observation info is absent until loaded");
    }

    #[test]
    fn plankton_source_labels_are_distinct() {
        let labels = [
            PlanktonSource::Observation.label(),
            PlanktonSource::NpzAnchored.label(),
            PlanktonSource::Npz.label(),
        ];
        for (i, a) in labels.iter().enumerate() {
            for b in labels.iter().skip(i + 1) {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn bio_defaults_are_sane() {
        let view = state();
        assert!(view.bio_enabled);
        assert!(view.bio_time_scale > 0.0);
        assert!(view.bio_growth_per_day > 0.0);
        assert!(view.bio_sink_m_per_day >= 0.0);
        assert!(!view.show_plankton_map, "map is opt-in");
    }

    #[test]
    fn bathymetry_defaults_are_off_and_legacy() {
        let view = state();
        assert!(!view.terrain_only());
        assert_eq!(view.bathymetry.palette, BathymetryPalette::DeepBlue);
        assert_eq!(view.terrain_style().mode, 0, "disabled = legacy flat shading");
        assert_eq!(view.scene_background(), [0.02, 0.08, 0.15]);
    }

    #[test]
    fn bathymetry_enabled_produces_depth_style() {
        let mut view = state();
        view.set_seabed_max_depth(2500.0);
        view.set_bathymetry_enabled(true);
        assert!(view.terrain_only());
        let style = view.terrain_style();
        assert_eq!(style.mode, 1);
        assert_eq!(style.palette, BathymetryPalette::DeepBlue.index());
        assert!((style.depth_max - 2500.0).abs() < 1.0e-3, "auto depth follows seabed");
        assert!(style.hillshade > 0.0);
        assert_eq!(style.flags & 1, 1, "contour bands on by default");
    }

    #[test]
    fn bathymetry_manual_depth_disables_auto() {
        let mut view = state();
        view.set_seabed_max_depth(2500.0);
        view.set_bathymetry_enabled(true);
        view.bathymetry.auto_depth = false;
        view.bathymetry.depth_max_m = 1000.0;
        view.sync_bathymetry_depth();
        assert!((view.bathymetry.depth_max_m - 1000.0).abs() < 1.0e-3, "manual value is kept");
        assert!((view.terrain_style().depth_max - 1000.0).abs() < 1.0e-3);
    }

    #[test]
    fn bathymetry_light_background_for_slides() {
        let mut view = state();
        view.set_bathymetry_enabled(true);
        assert_eq!(view.scene_background(), [0.02, 0.06, 0.11]);
        view.bathymetry.light_background = true;
        assert_eq!(view.scene_background(), [0.93, 0.95, 0.97]);
        // 通常モードへ戻すと背景も従来へ。
        view.set_bathymetry_enabled(false);
        assert_eq!(view.scene_background(), [0.02, 0.08, 0.15]);
    }

    #[test]
    fn bathymetry_palette_and_land_map_to_style() {
        let mut view = state();
        view.set_bathymetry_enabled(true);
        view.bathymetry.palette = BathymetryPalette::Thermal;
        view.bathymetry.land = LandStyle::Hide;
        let style = view.terrain_style();
        assert_eq!(style.palette, BathymetryPalette::Thermal.index());
        assert_eq!(style.land, LandStyle::Hide.index());
    }

    #[test]
    fn salinity_range_is_ordered_clamped_and_min_span() {
        let mut view = state();
        view.set_salinity_range(35.0, 31.0); // 逆順 → 入れ替え
        assert!((view.salinity_min_psu - 31.0).abs() < 1.0e-6);
        assert!((view.salinity_max_psu - 35.0).abs() < 1.0e-6);
        view.set_salinity_range(-5.0, 99.0); // 範囲外 → クランプ
        assert_eq!(view.salinity_min_psu, 0.0);
        assert_eq!(view.salinity_max_psu, 40.0);
        view.set_salinity_range(34.0, 34.0); // 退化 → 最小幅
        assert!(view.salinity_max_psu - view.salinity_min_psu >= 0.2 - 1.0e-6);
    }

    #[test]
    fn auto_salinity_range_pads_data_and_keeps_min_span() {
        let mut view = state();
        view.auto_salinity_range(33.8, 34.4);
        assert!(view.salinity_min_psu <= 33.8);
        assert!(view.salinity_max_psu >= 34.4);
        assert!(view.salinity_max_psu - view.salinity_min_psu >= 0.5 - 1.0e-6);
        let before = view.salinity_min_psu;
        view.auto_salinity_range(f32::NAN, 34.0); // 無効値は無視
        assert!((view.salinity_min_psu - before).abs() < 1.0e-6);
    }

    #[test]
    fn salinity_preset_configures_plume_observation() {
        let mut view = state();
        view.apply_upwelling_preset(2.0, None); // 湧昇観察から切り替える
        view.apply_salinity_preset();
        assert_eq!(view.mode, ViewMode::Salinity);
        assert_eq!(view.depth_band, (0.0, 200.0));
        assert!((view.salinity_min_psu - 30.0).abs() < 1.0e-6);
        assert!((view.salinity_max_psu - 34.5).abs() < 1.0e-6);
        assert_eq!(view.salinity_gate_psu, 0.0);
        assert_eq!(view.gate_mm_s, 0.0, "湧昇抽出は解除される");
        assert!(!view.show_hotspots);
        assert!(!view.section.enabled);
        assert_eq!(view.panel_tab, PanelTab::Rivers);
    }

    #[test]
    fn river_preset_crops_region_around_the_mouth() {
        let mut view = state();
        view.apply_river_preset(138.30, 34.77);
        assert_eq!(view.mode, ViewMode::Salinity);
        assert!((view.display_lon.0 - 138.12).abs() < 1.0e-9);
        assert!((view.display_lon.1 - 138.48).abs() < 1.0e-9);
        assert!((view.display_lat.0 - 34.62).abs() < 1.0e-9);
        assert!((view.display_lat.1 - 34.92).abs() < 1.0e-9);
        // 領域端の河口でも計算領域内にクランプされる。
        view.apply_river_preset(137.5, 33.9);
        assert!(view.display_lon.0 >= 137.5);
        assert!(view.display_lat.0 >= 33.9);
    }

    #[test]
    fn speed_preset_configures_surface_kuroshio_view() {
        let mut view = state();
        view.apply_speed_preset();
        assert_eq!(view.mode, ViewMode::Speed);
        assert_eq!(view.depth_band, (0.0, 200.0));
        assert!((view.speed_reference_mps - 1.5).abs() < 1.0e-6);
        assert_eq!(view.panel_tab, PanelTab::Observe);
    }

    #[test]
    fn reset_display_restores_defaults_but_keeps_user_settings() {
        let mut view = state();
        view.set_fraction(0.5);
        view.trail_points = 24;
        view.apply_river_preset(138.30, 34.77);
        view.set_salinity_range(31.0, 33.0);
        view.bathymetry.enabled = true;
        view.tracer_freeze = true;
        view.reset_display();
        assert_eq!(view.mode, ViewMode::Neutral);
        assert_eq!(view.depth_band, (0.0, 3750.0));
        assert!(!view.region_active());
        assert_eq!(view.panel_tab, PanelTab::Observe);
        assert!(!view.bathymetry.enabled);
        assert!(!view.tracer_freeze, "流線凍結もリセットで解除");
        assert!((view.salinity_min_psu - 30.0).abs() < 1.0e-6);
        assert!((view.flow_fraction - 0.5).abs() < 1.0e-6, "流線本数は独立したユーザー設定");
        assert_eq!(view.trail_points, 24, "軌跡長は独立したユーザー設定");
    }

    #[test]
    fn flow_options_carry_salinity_range() {
        let mut view = state();
        view.set_mode(ViewMode::Salinity);
        view.set_salinity_range(31.0, 34.0);
        view.salinity_gate_psu = 33.5;
        let options = view.flow_options();
        assert_eq!(options.color_mode, FlowColorMode::Salinity);
        assert!((options.salinity_min_psu - 31.0).abs() < 1.0e-6);
        assert!((options.salinity_max_psu - 34.0).abs() < 1.0e-6);
        assert!((options.salinity_gate_psu - 33.5).abs() < 1.0e-6);
    }

    #[test]
    fn river_info_maps_japanese_names_and_data_sources() {
        let base = crate::config::RiverConfig {
            id: "ooi_river".to_string(), longitude: 138.30, latitude: 34.77,
            flow_m3_s: 70.0, temperature_c: 16.0, salinity_psu: 0.0,
            nitrate_mmol_m3: 80.0, silicate_mmol_m3: 200.0,
            spread_cells: 0, depth_layers: 2, time_series_file: None,
            api_url: None, cache_file: None,
            estuary_volume_m3: 1.0e6, enabled: true, osm_name: None,
        };
        let info = RiverInfo::from_config(&base);
        assert_eq!(info.name, "大井川");
        assert_eq!(info.source, RiverSource::Normal);
        assert!(info.channel.is_none(), "実河道情報は描画側が照合するまで None");
        assert!((info.flow_m3_s - 70.0).abs() < 1.0e-9);
        assert!((info.nitrate_mmol_m3 - 80.0).abs() < 1.0e-9);
        assert!((info.silicate_mmol_m3 - 200.0).abs() < 1.0e-9);
        let mut series = base.clone();
        series.time_series_file = Some(std::path::PathBuf::from("data/rivers/ooi.csv"));
        assert_eq!(RiverInfo::from_config(&series).source, RiverSource::TimeSeries);
        let mut api = base.clone();
        api.api_url = Some("https://example.com/api".to_string());
        assert_eq!(RiverInfo::from_config(&api).source, RiverSource::Api);
        let mut unknown = base.clone();
        unknown.id = "tenryu_river".to_string();
        assert_eq!(RiverInfo::from_config(&unknown).name, "天竜川");
        let mut custom = base;
        custom.id = "test_channel".to_string();
        assert_eq!(RiverInfo::from_config(&custom).name, "test channel");
    }

    #[test]
    fn panel_tab_labels_are_distinct() {
        let labels: Vec<&str> = PanelTab::ALL.iter().map(|t| t.label()).collect();
        for (i, a) in labels.iter().enumerate() {
            for b in labels.iter().skip(i + 1) {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn river_channels_default_on_and_toggleable() {
        let mut view = state();
        assert!(view.show_river_channels, "実河道描画は既定でオン");
        view.show_river_channels = false;
        let revision = view.particles_revision;
        assert_eq!(view.particles_revision, revision, "河道表示は粒子を再構築しない");
        // リセットはユーザーの河道表示設定を保持する。
        view.reset_display();
        assert!(!view.show_river_channels);
    }

    #[test]
    fn bio_environment_coupling_defaults_on() {
        let view = state();
        assert!(view.bio_salinity_stress);
        assert!(view.bio_plume_turbidity);
        assert!(view.bio_diurnal_light);
        assert!(view.bio_photoacclimation);
        assert!(view.bio_river_nutrients);
        // 成長スライダーは珪藻 Vmax の既定値（鞭毛藻は ×0.6 で自動追従）。
        assert!((view.bio_growth_per_day - 2.0).abs() < 1.0e-6);
    }

    #[test]
    fn estuary_bloom_preset_crops_region_and_enables_fertilization() {
        let mut view = state();
        view.bio_river_nutrients = false;
        view.apply_estuary_bloom_preset(138.2960, 34.7664);
        assert_eq!(view.mode, ViewMode::Plankton);
        assert!(view.show_plankton_map);
        assert!(view.bio_enabled);
        assert!(view.bio_river_nutrients, "施肥は自動でオン");
        assert_eq!(view.depth_band, (0.0, view.max_depth_m), "3D プリセットは全層バンド");
        assert_eq!(view.panel_tab, PanelTab::Analysis);
        assert!((view.display_lon.0 - 138.116).abs() < 1.0e-9);
        assert!((view.display_lon.1 - 138.476).abs() < 1.0e-9);
        assert!((view.display_lat.0 - 34.6164).abs() < 1.0e-9);
        assert!((view.display_lat.1 - 34.9164).abs() < 1.0e-9);
    }

    #[test]
    fn timeline_info_fractions_and_step_estimate() {
        let timeline = TimelineInfo {
            history_len: 12,
            start_time: 10.0,
            end_time: 20.0,
            displayed_time: 15.0,
            max_time: 100.0,
            delay_seconds: 3.0,
            dt_seconds: 0.01,
            snapshot_interval_steps: 10,
            history_bytes: 12 * 672_000,
            displayed_step: 1500,
            computed_time: 23.0,
            start_epoch: Some(1_567_630_800.0),
            ..Default::default()
        };
        assert!((timeline.total_fraction(15.0) - 0.15).abs() < 1.0e-6);
        assert!((timeline.total_fraction(23.0) - 0.23).abs() < 1.0e-6);
        assert_eq!(timeline.estimate_step(15.0), 1500);
        assert_eq!(timeline.estimate_step(0.005), 1); // 0.005/0.01 = 0.5 → 丸め 1
        assert_eq!(timeline.estimate_step(-1.0), 0);
    }

    #[test]
    fn timeline_seek_clamps_to_computed_window() {
        let timeline = TimelineInfo {
            history_len: 12,
            start_time: 0.0,
            end_time: 20.0,
            displayed_time: 15.0,
            max_time: 100.0,
            delay_seconds: 3.0,
            dt_seconds: 0.01,
            snapshot_interval_steps: 10,
            history_bytes: 12 * 672_000,
            displayed_step: 1500,
            computed_time: 23.0,
            start_epoch: None,
            ..Default::default()
        };
        // 全範囲スライダー: 右端は計算予定の総時間。履歴は全期間保持なので
        // 計算済み範囲（0–最新快照）はどこでもシークできる。
        assert_eq!(timeline.clamp_to_seekable(5.0), 5.0, "過去も破棄されずそのままシークできる");
        assert_eq!(timeline.clamp_to_seekable(0.0), 0.0, "計算開始時点も再生できる");
        assert_eq!(timeline.clamp_to_seekable(15.0), 15.0, "範囲内はそのまま");
        assert_eq!(timeline.clamp_to_seekable(90.0), 20.0, "未計算ゾーン → 最新快照");
        assert!((timeline.seek_fraction_for_time(90.0) - 0.20).abs() < 1.0e-6);
        assert!((timeline.seek_fraction_for_time(5.0) - 0.05).abs() < 1.0e-6);
        assert!((timeline.time_at_total_fraction(0.5) - 50.0).abs() < 1.0e-9);
        assert!((timeline.computed_fraction() - 0.23).abs() < 1.0e-6);
    }

    #[test]
    fn timeline_zones_explain_seekability() {
        let timeline = TimelineInfo {
            history_len: 12,
            start_time: 0.0,
            end_time: 20.0,
            displayed_time: 15.0,
            max_time: 100.0,
            delay_seconds: 3.0,
            dt_seconds: 0.01,
            snapshot_interval_steps: 10,
            history_bytes: 12 * 672_000,
            displayed_step: 1500,
            computed_time: 23.0,
            start_epoch: None,
            ..Default::default()
        };
        // 履歴は全期間保持。計算済み範囲はすべてシーク可能（破棄ゾーンなし）。
        assert_eq!(timeline.zone_at(0.0), TimelineZone::Seekable);
        assert_eq!(timeline.zone_at(5.0), TimelineZone::Seekable);
        assert_eq!(timeline.zone_at(20.0), TimelineZone::Seekable);
        assert_eq!(timeline.zone_at(22.0), TimelineZone::ComputedPending);
        assert_eq!(timeline.zone_at(50.0), TimelineZone::Uncomputed);
        // チェックポイント再開 runs では開始時点より前も最新側へクランプされる。
        let mut resumed = timeline.clone();
        resumed.start_time = 10.0;
        assert_eq!(resumed.clamp_to_seekable(2.0), 10.0, "再開 run の開始前 → 最古快照");
    }

    #[test]
    fn nearest_snapshot_index_picks_closest_time() {
        let times = [0.0, 1.0, 2.0, 3.0];
        assert_eq!(nearest_snapshot_index(&times, 2.4), Some(2));
        assert_eq!(nearest_snapshot_index(&times, 2.6), Some(3));
        assert_eq!(nearest_snapshot_index(&times, 2.5), Some(2), "同距離 → 古い側");
        assert_eq!(nearest_snapshot_index(&times, -10.0), Some(0));
        assert_eq!(nearest_snapshot_index(&times, 99.0), Some(3));
        assert_eq!(nearest_snapshot_index(&[], 1.0), None);
    }

    fn seek_timeline() -> TimelineInfo {
        TimelineInfo {
            history_len: 5,
            start_time: 10.0,
            end_time: 20.0,
            displayed_time: 15.0,
            max_time: 100.0,
            delay_seconds: 3.0,
            dt_seconds: 0.01,
            snapshot_interval_steps: 10,
            history_bytes: 5 * 672_000,
            displayed_step: 1500,
            computed_time: 23.0,
            start_epoch: None,
            ..Default::default()
        }
    }

    #[test]
    fn seek_resolution_is_display_only_and_clamps_to_window() {
        let timeline = seek_timeline();
        let times = [10.0, 12.5, 15.0, 17.5, 20.0];
        // 最新へのジャンプは末尾の快照（ライブ復帰）。
        let latest = UiActions { seek_latest: true, ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &latest, &timeline), Some(4));
        // 先頭へのジャンプは最古の快照。
        let start = UiActions { seek_start: true, ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &start, &timeline), Some(0));
        // 相対移動は表示中時刻の最近傍から ±1。
        let back = UiActions { seek_relative: Some(-1), ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &back, &timeline), Some(1));
        let forward = UiActions { seek_relative: Some(1), ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &forward, &timeline), Some(3));
        // 端に張り付いたら移動なし（None）。
        assert_eq!(resolve_seek_target(&times, 20.0, &forward, &timeline), None);
        assert_eq!(resolve_seek_target(&times, 10.0, &back, &timeline), None);
        // 表示時刻が快照間（ライブ表示）なら最近傍から数える。
        assert_eq!(resolve_seek_target(&times, 2.0, &forward, &timeline), Some(1));
        // スライダー位置は再生可能範囲にクランプされて最近傍へ。
        let future = UiActions { seek_fraction: Some(0.9), ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &future, &timeline), Some(4), "未計算 → 最新快照");
        let before_start = UiActions { seek_fraction: Some(0.02), ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &before_start, &timeline), Some(0), "開始前（再開 run）→ 最古");
        let middle = UiActions { seek_fraction: Some(0.13), ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &middle, &timeline), Some(1), "13 s → 12.5 s 快照");
        // 履歴が空なら何もしない。
        assert_eq!(resolve_seek_target(&[], 0.0, &latest, &timeline), None);
        assert_eq!(resolve_seek_target(&times, 15.0, &UiActions::default(), &timeline), None);
    }

    #[test]
    fn seek_into_past_defaults_to_paused_and_play_replays_forward() {
        // 過去を指したら既定は停止（Paused）。計算は裏で継続。
        assert_eq!(playback_after_seek(12.5, 20.0, false), Playback::Paused);
        assert_eq!(playback_after_seek(10.0, 20.0, false), Playback::Paused);
        // 表示前線への到達・明示的なライブ復帰は Live。
        assert_eq!(playback_after_seek(20.0, 20.0, false), Playback::Live);
        assert_eq!(playback_after_seek(12.5, 20.0, true), Playback::Live);
        // ▶/⏸ トグル: ライブ→停止→再生→停止。計算は常に進む。
        let mut view = state();
        assert_eq!(view.playback, Playback::Live);
        view.toggle_playback();
        assert_eq!(view.playback, Playback::Paused, "ライブで⏸ → そのフレームを凍結");
        view.toggle_playback();
        assert_eq!(view.playback, Playback::Replaying, "停止で▶ → その地点から再生");
        view.toggle_playback();
        assert_eq!(view.playback, Playback::Paused, "再生で⏸ → 再び凍結");
        // ⏭ ライブ（go_live）で表示前線への追従に戻る。
        view.go_live();
        assert_eq!(view.playback, Playback::Live);
        assert!(view.playback.follows_live());
        assert!(!Playback::Paused.follows_live());
        assert!(!Playback::Replaying.follows_live());
        // 流線はどの表示状態でも流れる（時刻停止でもその時刻の流線が見える）。
        // 完全に止めるのは PNG 撮影用の明示凍結だけ。
        assert!(view.tracers_flowing(), "ライブは流線が流れる");
        view.playback = Playback::Paused;
        assert!(view.tracers_flowing(), "時刻停止でも流線はその時刻の場で流れる");
        view.playback = Playback::Replaying;
        assert!(view.tracers_flowing(), "再生中も流線は流れる");
        view.tracer_freeze = true;
        assert!(!view.tracers_flowing(), "明示凍結（PNG用）だけ流線を止める");
        view.tracer_freeze = false;
        assert_eq!(Playback::Paused.label(), "停止");
        assert_eq!(Playback::Replaying.label(), "再生");
        // 既定の再生速度は ×1。
        assert!((view.replay_speed - 1.0).abs() < 1.0e-6);
    }

    #[test]
    fn seek_is_clamped_to_display_front_not_compute_front() {
        // 履歴には計算前線（23 s）までの点があるが、表示前線は 20 s。
        let timeline = seek_timeline();
        let times = [10.0, 12.5, 15.0, 17.5, 20.0, 22.5];
        assert_eq!(seekable_last_index(&times, 20.0), 4, "20 s 以下の最後の点");
        // 未来側へドラッグしても表示前線（20 s）で止まる。
        let future = UiActions { seek_fraction: Some(0.95), ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &future, &timeline), Some(4));
        // 次▶ を押しても前線を超えない。
        let forward = UiActions { seek_relative: Some(1), ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 20.0, &forward, &timeline), None);
        // seek_latest は計算前線ではなく表示前線の点を返す。
        let latest = UiActions { seek_latest: true, ..UiActions::default() };
        assert_eq!(resolve_seek_target(&times, 15.0, &latest, &timeline), Some(4));
    }

    #[test]
    fn replay_particle_speed_follows_replay_speed_only_while_replaying() {
        // 再生中だけ流線の見た目速度が再生速度に追従。ライブ・停止は基準×1。
        assert_eq!(replay_particle_speed(Playback::Live, 8.0), 1.0);
        assert_eq!(replay_particle_speed(Playback::Paused, 8.0), 1.0);
        assert_eq!(replay_particle_speed(Playback::Replaying, 8.0), 8.0);
        assert_eq!(replay_particle_speed(Playback::Replaying, 0.5), 0.5);
        assert_eq!(replay_particle_speed(Playback::Replaying, -1.0), 0.0, "負値は0に丸める");
    }
}
