use anyhow::{Context, Result, ensure};
use s_field::Coordinates;
use s_renderer::{
    FlowDisplayOptions, GeoBounds, GeoConverter, GeoRegion, GpuFlowMesh, HeightMap, Renderer, SectionColor, TerrainMesh, TerrainVertex,
    build_plankton_particle_vertices, build_section_fill_vertices,
    build_section_scalar_fill_vertices, build_section_vertices,
    camera_controller::CameraController, contour::generate_bathymetry_contours_with_scale,
    flow::{FlowVertex},
    flow_display::{detritus_color, nutrient_color, plankton_color, silicate_color},
    flow_generator::{FlowParticleSystem, Seafloor}, terrain::OceanSurfaceMesh,
    upwelling::{build_hotspot_vertices, find_hotspots_within, vertical_w_profile_within},
};
use s_bio::{BioGrid, BioModel, BioParams};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};
use winit::{
    event::{ElementState, Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    window::WindowAttributes,
};

use crate::{
    config::Config,
    dataset::TerrainData,
    engine::SimulationEngine,
    history::{HistoryOptions, HistoryStore, RAM_WINDOW_MEMORY_BUDGET_BYTES, snapshot_interval_steps},
    river_channel::{self, RiverChannelFile},
    time_finder::TimeFinder,
    view_state::{
        ChlObservationInfo, PanelStats, PlanktonSource, Playback, RiverChannelInfo, RiverInfo,
        SECTION_DETRITUS_REFERENCE_MMOL, SECTION_NUTRIENT_REFERENCE_MMOL, SECTION_SILICATE_REFERENCE_MMOL,
        SurfaceSalinityStats, TimelineInfo, ViewMode, ViewState,
        playback_after_seek, replay_particle_speed, resolve_seek_target,
    },
};

struct SimulationSnapshot {
    step: u64,
    time_seconds: f64,
    field: s_field::OceanField,
    finished: bool,
    published_at: Instant,
}

enum SimulationCommand {
    Finish,
}

fn simulation_worker(
    mut engine: SimulationEngine,
    steps_per_batch: usize,
    snapshot_tx: mpsc::Sender<SimulationSnapshot>,
    command_rx: mpsc::Receiver<SimulationCommand>,
) {
    let mut last_publish = Instant::now() - Duration::from_millis(100);
    let publish_interval = Duration::from_millis(100);
    loop {
        let mut should_stop = false;
        while let Ok(command) = command_rx.try_recv() {
            match command {
                SimulationCommand::Finish => {
                    if let Err(error) = engine.finish_early() {
                        eprintln!("Final save error: {error:#}");
                    }
                    should_stop = true;
                    break;
                }
            }
        }
        if should_stop {
            break;
        }

        if !engine.is_finished() {
            if let Err(error) = engine.advance(steps_per_batch) {
                eprintln!("Simulation error: {error:#}");
                if let Err(save_error) = engine.finish_early() {
                    eprintln!("Could not save partial state: {save_error:#}");
                }
            }
        }

        if last_publish.elapsed() >= publish_interval {
            let snapshot = SimulationSnapshot {
                step: engine.step(),
                time_seconds: engine.time_seconds(),
                field: engine.snapshot(),
                finished: engine.is_finished(),
                published_at: Instant::now(),
            };
            if snapshot_tx.send(snapshot).is_err() {
                break;
            }
            last_publish = Instant::now();
        }

        if engine.is_finished() {
            thread::sleep(Duration::from_millis(10));
        } else {
            thread::yield_now();
        }
    }
}

#[allow(deprecated)] // winit 0.30 legacy bootstrap; migration to ApplicationHandler is a separate refactor.
pub async fn run(config: Config, mut engine: SimulationEngine) -> Result<()> {
    println!("[5/7] リアルタイム表示システムを起動します");
    let terrain = engine.terrain().clone();
    let bounds = bounds_of(&terrain);
    let heightmap = HeightMap::new(terrain.width, terrain.height, terrain.bathymetry.clone());

    // 粒子を描画地形の水柱に拘束するための海底サンプラー。
    let seafloor = Seafloor::from_axes(&terrain.longitude, &terrain.latitude, &terrain.bathymetry)
        .context("地形データから海底サンプラーを構築できません")?;

    let event_loop = EventLoop::new()?;
    let window = Arc::new(event_loop.create_window(
        WindowAttributes::default().with_title("Suruga Ocean Simulator — Live Simulation"),
    )?);
    let time_window = Arc::new(
        event_loop.create_window(
            WindowAttributes::default()
                .with_title("SOS コントロールパネル")
                .with_inner_size(winit::dpi::LogicalSize::new(920.0, 700.0)),
        )?,
    );
    time_window.set_visible(true);
    let mut time_finder = pollster::block_on(TimeFinder::new(time_window.clone()))?;
    let main_window_id = window.id();
    let time_window_id = time_window.id();

    let coordinates = engine
        .field()
        .velocity()
        .coordinates()
        .context("初期海流場に座標がありません")?
        .clone();
    let max_depth_m = coordinates.depth().iter().copied().fold(0.0_f32, f32::max).max(1.0);

    // 表層プランクトン NPZ モデル（表示専用・海流に駆動される診断）。
    // 海底は描画地形（GEBCO）を HYCOM 水柱中心でサンプルして使い、
    // 粒子の水槽拘束と同じ陸海マスクにする。ソルバー・データは不変。
    let mut bio_seabed = Vec::with_capacity(coordinates.width() * coordinates.height());
    for &lat in coordinates.latitude() {
        for &lon in coordinates.longitude() {
            bio_seabed.push(seafloor.elevation_at(lon, lat));
        }
    }
    let bio_grid = BioGrid::new(
        coordinates.longitude().to_vec(),
        coordinates.latitude().to_vec(),
        coordinates.depth().to_vec(),
        bio_seabed,
    );
    let bio_len = bio_grid.len();
    let mut bio = BioModel::new(bio_grid, BioParams::default());
    // 生物時計の基準を HYCOM 快照の日付に合わせる（季節・PAR 日周期が
    // 実日付から進む）。日付情報がなければ s-bio の既定（夏の正午）。
    let bio_start_epoch = config.input.netcdf.as_ref()
        .and_then(|n| n.hycom_time.as_deref())
        .and_then(crate::river_series::parse_iso8601_to_epoch);
    if let Some(epoch) = bio_start_epoch {
        bio.set_start_epoch(epoch);
        println!(
            "[プランクトン] 生物時計の基準: {} UTC（HYCOM 快照の日付・季節と昼夜が実日付から進む）",
            s_bio::date_string_from_epoch(epoch)
        );
    }
    // 河川栄養塩ソース（表示専用の診断モデルへの N・Si 施肥）。
    // 海洋エンジンと同じ河口マッピング・交換率 f = Q·dt/V_est を使う。
    // 濃度は設定ファイルの平年値（仮定）。ソルバーには影響しない。
    let river_nutrient_sources: Vec<s_bio::RiverNutrientSource> = config.simulation.rivers.iter()
        .filter(|river| river.enabled)
        .filter_map(|river| {
            let cells = bio.river_cells(river.longitude, river.latitude, river.spread_cells, river.depth_layers);
            if cells.is_empty() {
                return None;
            }
            Some(s_bio::RiverNutrientSource {
                flow_per_cell_m3_s: river.flow_m3_s / cells.len() as f64,
                cells,
                nitrate_mmol_m3: river.nitrate_mmol_m3,
                silicate_mmol_m3: river.silicate_mmol_m3,
                estuary_volume_m3: river.estuary_volume_m3,
            })
        })
        .collect();
    if !river_nutrient_sources.is_empty() {
        println!(
            "[プランクトン] 河川栄養塩の施肥: {} 河川（N・Si は平年値の仮定・表示専用）",
            river_nutrient_sources.len()
        );
    }
    // 表層 P の初期場を衛星クロロフィル観測でアンカーする（表示専用）。
    // 取得・読み込みは HYCOM と同じく設定ファイル駆動:
    // input.observations.chlorophyll.file（明示パス）→ runs/<case>/observations/chl_*.csv。
    // 換算係数・背景値・最近傍半径も設定から供給される（すべて仮定）。
    let anchor_options = config.chlorophyll().map(|chl| s_bio::AnchorOptions {
        mg_to_mmol_n: s_bio::chl_conversion_from_c_chl(chl.c_chl_g_g),
        background_mg_m3: chl.background_mg_m3,
        nearest_radius_deg: chl.nearest_radius_deg,
    }).unwrap_or_default();
    let c_chl_ratio = config.chlorophyll().map(|chl| chl.c_chl_g_g).unwrap_or(50.0);
    let chl_observation = load_chl_observation(&config);
    let mut chl_info: Option<ChlObservationInfo> = None;
    if let Some((obs, file)) = &chl_observation {
        let report = bio.anchor_surface_chl_with(obs, coordinates.longitude(), coordinates.latitude(), anchor_options);
        let fraction = if report.water_columns > 0 {
            report.anchored_columns as f32 / report.water_columns as f32
        } else {
            0.0
        };
        println!("[プランクトン] 衛星クロロフィル観測で表層 P をアンカー: {}", obs.source);
        println!(
            "          時刻 {} / 期間 {} / アンカー {}/{} 水柱 ({:.0}%)",
            obs.time, obs.window, report.anchored_columns, report.water_columns, fraction * 100.0
        );
        println!(
            "          観測平均 {:.2} / 最大 {:.2} mg/m³。以深は仮定プロファイル・N/Z はモデル値。ファイル: {}",
            report.mean_chl_mg_m3, report.max_chl_mg_m3, file
        );
        chl_info = Some(ChlObservationInfo {
            source: obs.source.clone(),
            time: obs.time.clone(),
            window: obs.window.clone(),
            file: file.clone(),
            anchored_fraction: fraction,
            mean_chl_mg_m3: report.mean_chl_mg_m3,
            max_chl_mg_m3: report.max_chl_mg_m3,
            mg_to_mmol_n: anchor_options.mg_to_mmol_n as f32,
            c_chl_g_g: c_chl_ratio as f32,
        });
    } else {
        println!("[プランクトン] 観測ファイルなし（input.observations.chlorophyll.file または runs/<case>/observations/chl_*.csv）。\
            `cargo run -p simulator -- get --chlorophyll` で取得できます。純 NPZ モデル値を表示します。");
    }
    // 毎フレームの f32→f64 変換用バッファ（再確保を避ける）。
    let mut bio_u = vec![0.0_f64; bio_len];
    let mut bio_v = vec![0.0_f64; bio_len];
    let mut bio_w = vec![0.0_f64; bio_len];

    // コントロールパネルと共有する表示状態（すべて表示のみ）。
    let mut view = ViewState::new(
        max_depth_m,
        (bounds.lon_min, bounds.lon_max),
        (bounds.lat_min, bounds.lat_max),
        config.render.particle_trail_points,
        config.render.show_ocean_surface,
        config.render.show_bathymetry_contours,
    );
    let mut stats = PanelStats::default();
    // 描画地形（GEBCO）の最大水深を記録（地形のみビューの auto_depth に使う）。
    let seabed_max_depth = heightmap
        .data
        .iter()
        .filter(|&&e| e.is_finite() && e < 0.0)
        .map(|&e| -e)
        .fold(0.0_f32, f32::max)
        .max(1.0);
    view.set_seabed_max_depth(seabed_max_depth);
    // 観測が無ければ純 NPZ へフォールバック（パネルの選択肢も無効化される）。
    if chl_observation.is_none() {
        view.plankton_source = PlanktonSource::Npz;
    }
    stats.chl = chl_info;
    // 河川流入の設定情報（パネルの「河川」タブに表示・読み取り専用）。
    stats.rivers = config.simulation.rivers.iter().map(RiverInfo::from_config).collect();
    // 陸地に描く実河道（OSM 中心線・表示専用）。未取得ならビーコンのみ。
    let river_channels = load_river_channels(&config);
    if let Some(file) = &river_channels {
        for info in &mut stats.rivers {
            if let Some(channel) = file.rivers.iter().find(|c| c.id == info.id) {
                info.channel = Some(RiverChannelInfo {
                    length_km: channel.length_km() as f32,
                    points: channel.point_count(),
                    paths: channel.paths.len(),
                    width_m: channel.width_m as f32,
                });
            }
        }
    }
    let mut last_plankton_source = view.plankton_source;

    let terrain_mesh = TerrainMesh::from_heightmap_with_scale(
        &heightmap,
        bounds,
        config.grid.terrain_vertical_scale,
        config.grid.world_scale,
    );
    let ocean_mesh = OceanSurfaceMesh::new_with_scale(&bounds, &heightmap, config.grid.world_scale);
    println!(
        "Terrain mesh: {} vertices / {} indices",
        terrain_mesh.vertex_count(),
        terrain_mesh.index_count()
    );

    let mut renderer = Renderer::new(
        window.clone(),
        include_str!("../../../crates/s-renderer/src/terrain.wgsl"),
        &[TerrainVertex::layout()],
    )
    .await?;
    let gpu_terrain = terrain_mesh.upload(renderer.device());
    let gpu_ocean = ocean_mesh.upload(renderer.device());

    let contour_vertices = if config.render.show_bathymetry_contours {
        generate_bathymetry_contours_with_scale(
            &heightmap,
            bounds,
            config.grid.terrain_vertical_scale,
            config.render.contour_interval_m,
            config.grid.world_scale,
        )
    } else {
        Vec::new()
    };
    let gpu_contours = GpuFlowMesh::from_flow_vertices(renderer.device(), &contour_vertices);
    println!("Bathymetry contours: {} vertices", contour_vertices.len());

    let converter = GeoConverter::new(bounds, config.grid.world_scale);
    let river_meshes = create_river_meshes(
        renderer.device(),
        &config.simulation.rivers,
        river_channels.as_ref(),
        &converter,
        &seafloor,
        config.grid.terrain_vertical_scale,
    );
    if let Some(ref markers) = river_meshes.markers_with_channels {
        println!("River markers: {} vertices", markers.vertex_count());
    }
    if let Some(ref fill) = river_meshes.channel_fill {
        println!("River channel ribbons: {} vertices", fill.vertex_count());
    }
    let all_seeds = generate_seeds(
        &coordinates,
        &bounds,
        &terrain,
        config.render.seed_stride_x,
        config.render.seed_stride_y,
    );
    ensure!(
        !all_seeds.is_empty(),
        "海底地形と海流格子が重なる領域に粒子の開始点がありません"
    );
    let seed_points = select_seed_subset(&all_seeds, config.render.flow_line_count);
    let mut active_seeds = band_seeds(&seed_points, view.flow_fraction, view.depth_band, coordinates.depth(), view.region());
    let mut particles = make_particles(&active_seeds, &config, &seafloor, view.region());
    particles.set_max_trail_points(view.trail_points);
    let mut last_revision = view.particles_revision;
    let mut last_trail = view.trail_points;

    let initial_step = engine.step();
    let initial_time = engine.time_seconds();
    let initial_field = engine.snapshot();
    // 履歴 = 保存データ（チェックポイント）+ 直近 RAM バッファ。
    // 計算エンジンは steps_per_checkpoint ごとに runs/<name>/checkpoints/ へ
    // 保存している。過去を見たければその保存データを読み込む。
    // RAM は直近の細快照だけで、過去はディスクが覆う（再生可能範囲は縮まない）。
    let history_options = HistoryOptions {
        output_root: config.output_root(),
        run_name: config.name.clone(),
        dt_seconds: config.simulation.dt_seconds,
        steps_per_checkpoint: config.simulation.steps_per_checkpoint.max(1),
        checkpoints_enabled: config.output.save_checkpoints,
        ram_budget_bytes: RAM_WINDOW_MEMORY_BUDGET_BYTES,
    };
    let mut history = HistoryStore::new(&initial_field, initial_step, history_options)?;
    // t=0 アンカー: HYCOM 初期場を固定保持（再開 run でも ⏮ 先頭は必ず t=0）。
    let start_field = engine.initial_field().clone();
    history.pin_start(0, 0.0, &start_field);
    history.push(initial_step, initial_time, &initial_field);
    let mut displayed_field = initial_field.clone();
    let mut displayed_step = initial_step;
    let mut displayed_time = initial_time;
    // 起動直後から流線が見えるように軌跡を育てる（表示専用・時刻は進めない）。
    warm_up_particles(
        &mut particles,
        &displayed_field,
        &converter,
        displayed_time,
        view.trail_points,
        &config,
        &view.flow_options(),
        &bio.p_f32(),
    );
    // 現在の表示フレームがディスクの保存データ由来か（パネルのバッジ用）。
    let mut displayed_from_disk = false;
    // 表示前線（遅延キューを通った表示可能な最新 = 計算の約3秒前）。
    // 計算・履歴の記録は表示状態に関係なく常に進む。ライブ表示はこれに追従し、
    // 過去シーク・再生はこの前線までにクランプされる。
    let mut live_field = initial_field;
    let mut live_step = initial_step;
    let mut live_time = initial_time;
    let mut live_revision = 0_u64;
    let mut displayed_follows_live = true;
    let mut shown_live_revision = 0_u64;
    // ▶ 再生のプレイヘッド（シミュレーション秒）。停止中は displayed_time に同期。
    let mut replay_time = initial_time;
    let mut latest_computed_step = initial_step;
    let mut latest_computed_time = initial_time;
    let mut latest_computed_finished = engine.is_finished();
    let mut delay_queue: VecDeque<SimulationSnapshot> = VecDeque::new();
    let (snapshot_tx, snapshot_rx) = mpsc::channel();
    let (command_tx, command_rx) = mpsc::channel();
    let steps_per_batch = config.simulation.steps_per_frame.max(1);
    let mut worker_handle = Some(
        thread::Builder::new()
            .name("sos-simulation-worker".into())
            .spawn(move || {
                simulation_worker(engine, steps_per_batch, snapshot_tx, command_rx);
            })
            .context("シミュレーション計算スレッドを起動できません")?,
    );
    // 直近 RAM の快照間隔。保存が有効なら過去はディスクが覆うので細いままでよい。
    // 保存が無効のときだけ全履歴 RAM 予算から間隔を逆算する（フォールバック）。
    let base_interval = config.simulation.steps_per_frame.max(1) as u64 * 10;
    let max_steps =
        (config.simulation.duration_seconds / config.simulation.dt_seconds as f64).ceil() as u64;
    let snapshot_interval = if config.output.save_checkpoints {
        base_interval
    } else {
        snapshot_interval_steps(base_interval, max_steps, history.bytes_per_entry())
    };
    let render_delay = Duration::from_secs(3);
    let max_vertices = seed_points.len() * ((config.render.particle_trail_points.max(96) - 1) * 2 + 6);
    let mut gpu_flow = GpuFlowMesh::with_capacity(renderer.device(), max_vertices);
    let gpu_particle_dots = GpuFlowMesh::with_capacity(renderer.device(), seed_points.len());
    let mut gpu_section = GpuFlowMesh::with_capacity(renderer.device(), 8192);
    let mut gpu_section_fill = GpuFlowMesh::with_capacity(renderer.device(), 16384);
    let mut gpu_plankton_particles = GpuFlowMesh::with_capacity(renderer.device(), 32768);
    let mut gpu_hotspots = GpuFlowMesh::with_capacity(renderer.device(), 4096);
    let mut camera_controller = CameraController::new();
    println!(
        "Flow seeds: {} / configured maximum: {}, depth levels: {}",
        active_seeds.len(),
        config.render.flow_line_count,
        coordinates.depth_levels()
    );
    println!("[6/7] 計算スレッドと描画を分離して起動します（描画遅延3秒 / 最大100 FPS）");
    println!("      コントロールパネル: タブ（観測 / 範囲・深度 / 河川 / 解析 / 地形・保存）・ワンクリック観察（淡水プルーム / 湧昇 / プランクトン / 黒潮流速）・タイムライン");
    if config.output.save_checkpoints {
        println!(
            "      タイムライン: 過去 = 保存データ（{} step ごと ≈ {:.1} s に {} へ保存・現在 {} 点）+ 直近 RAM {} 点（≈ {:.2} s ごと）",
            config.simulation.steps_per_checkpoint,
            config.simulation.steps_per_checkpoint as f64 * config.simulation.dt_seconds as f64,
            history.checkpoint_dir().display(),
            history.checkpoint_count(),
            history.ram_len(),
            snapshot_interval as f64 * config.simulation.dt_seconds as f64
        );
    } else {
        println!(
            "      タイムライン: チェックポイント保存が無効 → 全期間 RAM 保持（快照 {} step ごと ≈ {:.2} s）",
            snapshot_interval,
            snapshot_interval as f64 * config.simulation.dt_seconds as f64
        );
    }
    println!("      シークは表示だけ。過去を指すと停止 → ▶再生でその地点から再生 → ⏭ライブ（End）で最新（3秒遅延前線）へ");
    println!("      ショートカット（メイン窓）: 1-7 観測モード / 0 湧昇解除 / B 地形のみ / F PNG保存 / R 全域 / P 停止・再生");

    let mut last_frame = Instant::now();
    let mut next_frame = Instant::now();
    let frame_interval = Duration::from_millis(10);
    let mut report_elapsed = 0.0_f32;
    let mut report_frames = 0_u64;
    let mut title_elapsed = 0.0_f32;
    // パネル／キー F からの PNG 保存要求（メイン描画で消費）。
    let mut pending_capture = false;

    event_loop.run(move |event, target| {
        match event {
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
            } if window_id == main_window_id => {
                let _ = command_tx.send(SimulationCommand::Finish);
                if let Some(handle) = worker_handle.take() {
                    let _ = handle.join();
                }
                target.exit();
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
            } if window_id == time_window_id => {
                // パネルを閉じても補助窓を隠すだけ。シミュレーションは続く。
                time_window.set_visible(false);
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::Resized(size),
            } if window_id == main_window_id => renderer.resize(size),
            Event::WindowEvent {
                window_id,
                event: WindowEvent::Resized(size),
            } if window_id == time_window_id => time_finder.resize(size),
            Event::AboutToWait => {
                let now = Instant::now();
                if now >= next_frame {
                    window.request_redraw();
                    if time_window.is_visible().unwrap_or(false) {
                        time_window.request_redraw();
                    }
                    next_frame = now + frame_interval;
                }
                target.set_control_flow(ControlFlow::WaitUntil(next_frame));
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::RedrawRequested,
            } if window_id == time_window_id => {
                let timeline = TimelineInfo {
                    history_len: history.len(),
                    start_time: history.first_time().unwrap_or(0.0),
                    end_time: live_time,
                    displayed_time,
                    max_time: config.simulation.duration_seconds.max(1.0),
                    delay_seconds: render_delay.as_secs_f32(),
                    dt_seconds: config.simulation.dt_seconds,
                    snapshot_interval_steps: snapshot_interval,
                    history_bytes: history.memory_bytes() as u64,
                    displayed_step,
                    computed_time: latest_computed_time,
                    start_epoch: bio_start_epoch,
                    checkpoint_count: history.checkpoint_count(),
                    checkpoint_interval_steps: history.checkpoint_interval_steps(),
                    checkpoint_times: history.checkpoint_times(),
                    checkpoint_bytes: history.checkpoint_bytes(),
                    checkpoint_dir: history
                        .checkpoints_enabled()
                        .then(|| history.checkpoint_dir().display().to_string()),
                    ram_len: history.ram_len(),
                    ram_start_time: history.ram_start_time(),
                    displayed_from_disk,
                };
                let actions = time_finder.draw(&mut view, &stats, &timeline);

                // PNG 保存要求はメイン描画フレームで処理する。
                if actions.capture_png {
                    pending_capture = true;
                }

                // 深度バンド・流線本数・表示領域の変更 → 粒子を再構築。
                if view.particles_revision != last_revision {
                    active_seeds = band_seeds(&seed_points, view.flow_fraction, view.depth_band, coordinates.depth(), view.region());
                    particles = make_particles(&active_seeds, &config, &seafloor, view.region());
                    // 再構築の最初のフレームから流線が見えるように軌跡を育てる。
                    warm_up_particles(
                        &mut particles,
                        &displayed_field,
                        &converter,
                        displayed_time,
                        view.trail_points,
                        &config,
                        &view.flow_options(),
                        &bio.p_f32(),
                    );
                    last_revision = view.particles_revision;
                    last_trail = usize::MAX; // 軌跡長も再適用する
                }
                if view.trail_points != last_trail {
                    particles.set_max_trail_points(view.trail_points);
                    last_trail = view.trail_points;
                }

                // タイムラインシーク = 表示だけの操作。ソルバーと履歴の記録は
                // 裏で続き（計算前線は進み続ける）。過去を指したら既定は停止（Paused）。
                // ▶ 再生でその地点から履歴を前へ再生し、表示前線に追いつくとライブに戻る。
                // ⏭ ライブ（End）で表示前線（計算の約3秒前）への追従を再開する。
                if actions.seek_latest {
                    view.go_live();
                    displayed_follows_live = false; // メインループで前線を再表示
                } else if let Some(index) =
                    resolve_seek_target(history.times(), displayed_time, &actions, &timeline)
                {
                    let from_disk = history.is_disk(index);
                    if let (Some((step, time)), Some(field)) =
                        (history.meta(index), history.reconstruct(index))
                    {
                        displayed_field = field;
                        displayed_step = step;
                        displayed_time = time;
                        displayed_from_disk = from_disk;
                        replay_time = time;
                        displayed_follows_live = false;
                        // 粒子はシーク先の流場で仕切り直し、その瞬間から流線が
                        // 見えるように軌跡を育てる（表示専用・時刻は進めない）。
                        particles = make_particles(&active_seeds, &config, &seafloor, view.region());
                        warm_up_particles(
                            &mut particles,
                            &displayed_field,
                            &converter,
                            displayed_time,
                            view.trail_points,
                            &config,
                            &view.flow_options(),
                            &bio.p_f32(),
                        );
                        view.playback = playback_after_seek(time, timeline.end_time, false);
                        // 生物場は快照に含まれず、巻き戻さない。停止・再生中は
                        // 一時停止し、ライブ復帰で続きから再開する（表示専用診断）。
                        println!(
                            "Time Finder: view step={} t={:.3}s ({} / {} / 計算は t={:.3}s まで)",
                            step, time, view.playback.label(),
                            if from_disk { "保存データから読込" } else { "RAM" },
                            latest_computed_time
                        );
                    }
                }

                // パネルの「生物をリセット」ボタン（アンカー済みなら観測初期場へ戻る）。
                if actions.bio_reset {
                    bio.reset();
                    stats.bio_history.clear();
                    stats.bio = bio.stats();
                }

                // プランクトンのデータソース切替（初期場を再構築）。
                if view.plankton_source != last_plankton_source {
                    match view.plankton_source {
                        PlanktonSource::Npz => bio.clear_anchor(),
                        PlanktonSource::Observation | PlanktonSource::NpzAnchored => {
                            if let Some((obs, _)) = &chl_observation {
                                let report = bio.anchor_surface_chl_with(
                                    obs,
                                    coordinates.longitude(),
                                    coordinates.latitude(),
                                    anchor_options,
                                );
                                if let Some(info) = stats.chl.as_mut() {
                                    info.anchored_fraction = if report.water_columns > 0 {
                                        report.anchored_columns as f32 / report.water_columns as f32
                                    } else {
                                        0.0
                                    };
                                }
                            } else {
                                bio.clear_anchor();
                                view.plankton_source = PlanktonSource::Npz;
                            }
                        }
                    }
                    stats.bio_history.clear();
                    stats.bio = bio.stats();
                    last_plankton_source = view.plankton_source;
                }
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::RedrawRequested,
            } if window_id == main_window_id => {
                let now = Instant::now();
                let wall_dt = now.duration_since(last_frame).as_secs_f32();
                last_frame = now;

                while let Ok(snapshot) = snapshot_rx.try_recv() {
                    latest_computed_step = snapshot.step;
                    latest_computed_time = snapshot.time_seconds;
                    latest_computed_finished = snapshot.finished;
                    let should_push = snapshot.step > 0
                        && snapshot.step / snapshot_interval
                            > history.last_step().map(|step| step / snapshot_interval).unwrap_or(0);
                    if should_push {
                        // 直近 RAM リングへ追記。溢れた細点はディスクの保存点が覆う。
                        history.push(snapshot.step, snapshot.time_seconds, &snapshot.field);
                    }
                    delay_queue.push_back(snapshot);
                    while delay_queue.len() > 45 {
                        delay_queue.pop_front();
                    }
                }
                // 遅延キューは表示状態に関係なく常に流す。3秒経過した快照を
                // 表示前線（live_*）へ取り込む。計算と履歴の記録は裏で継続。
                while delay_queue
                    .front()
                    .map(|snapshot| snapshot.published_at.elapsed() >= render_delay)
                    .unwrap_or(false)
                {
                    if let Some(snapshot) = delay_queue.pop_front() {
                        live_step = snapshot.step;
                        live_time = snapshot.time_seconds;
                        live_field = snapshot.field;
                        live_revision += 1;
                    }
                }

                // 表示はプレイヤー型の状態機械。計算はどの状態でも止まらない。
                match view.playback {
                    Playback::Live => {
                        // 表示前線に追従。前線が更新されたとき（または復帰時）だけ複製。
                        if !displayed_follows_live || shown_live_revision != live_revision {
                            displayed_field = live_field.clone();
                            displayed_step = live_step;
                            displayed_time = live_time;
                            displayed_from_disk = false;
                            shown_live_revision = live_revision;
                        }
                        displayed_follows_live = true;
                        replay_time = live_time;
                    }
                    Playback::Replaying => {
                        displayed_follows_live = false;
                        // 停止地点から履歴を前へ再生（実時間 × 再生速度）。
                        replay_time +=
                            wall_dt.min(0.05) as f64 * view.replay_speed.max(0.0) as f64;
                        if replay_time >= live_time - 1.0e-6 {
                            // 表示前線に追いついたらライブ追従へ戻る。
                            view.playback = Playback::Live;
                        } else if let Some((step, from_disk)) =
                            history.sample_into(replay_time, &mut displayed_field)
                        {
                            displayed_step = step;
                            displayed_time = replay_time;
                            displayed_from_disk = from_disk;
                        }
                    }
                    Playback::Paused => {
                        // 過去を指した既定。その時刻で凍結（計算は裏で継続）。
                        displayed_follows_live = false;
                        replay_time = displayed_time;
                    }
                }

                let terrain_only = view.terrain_only();
                view.sync_bathymetry_depth();
                renderer.set_terrain_style(view.terrain_style());
                renderer.set_background(view.scene_background());

                let temperature_slice = displayed_field.temperature().field().as_slice();

                // 地形のみモードでは動的オーバーレイ（流線・粒子・断面・プランクトン）を
                // 描かない。計算スレッドは裏で継続する。
                let mut flow_vertices_len = 0usize;
                let mut section_arg: Option<&GpuFlowMesh> = None;
                let mut section_fill_arg: Option<&GpuFlowMesh> = None;
                let mut hotspot_arg: Option<&GpuFlowMesh> = None;
                if !terrain_only {
                // NPZD+Si プランクトンモデルを表示中の海流・実水温・実塩分で
                // 進める（表示専用）。生物時間 = 実時間 × 加速倍率。
                // 停止・再生中は生物時間も止める（巻き戻さない）。
                // 「衛星観測（固定）」ソースでは時間発展させない（スナップショット表示）。
                // 成長スライダーは珪藻 Vmax。鞭毛藻は既定比（×0.6）で追従させ、
                // 「大型・速い成長 / 小型・低栄養塩に強い」の群特性を保つ。
                bio.params.reaction.p1_vmax_per_day = view.bio_growth_per_day as f64;
                bio.params.reaction.p2_vmax_per_day = view.bio_growth_per_day as f64 * 0.6;
                bio.params.reaction.gmax_per_day = view.bio_grazing_per_day as f64;
                bio.params.sink_m_per_day = view.bio_sink_m_per_day as f64;
                bio.params.reaction.salinity_stress = view.bio_salinity_stress;
                bio.params.plume_turbidity = view.bio_plume_turbidity;
                bio.params.diurnal_light = view.bio_diurnal_light;
                bio.params.photoacclimation = view.bio_photoacclimation;
                bio.params.benthic_return = view.bio_benthic_return;
                if view.plankton_source != PlanktonSource::Observation
                    && view.bio_enabled
                    && view.playback.follows_live()
                    && view.bio_time_scale > 0.0
                {
                    let velocity = displayed_field.velocity();
                    let (us, vs, ws) = (
                        velocity.u().as_slice(),
                        velocity.v().as_slice(),
                        velocity.w().as_slice(),
                    );
                    let salinity_slice = displayed_field.salinity().field().as_slice();
                    if us.len() == bio_len && vs.len() == bio_len && ws.len() == bio_len
                        && temperature_slice.len() == bio_len && salinity_slice.len() == bio_len
                    {
                        for i in 0..bio_len {
                            bio_u[i] = us[i] as f64;
                            bio_v[i] = vs[i] as f64;
                            bio_w[i] = ws[i] as f64;
                        }
                        let dt_bio = wall_dt.min(0.05) as f64 * view.bio_time_scale as f64;
                        // 河川施肥 → 反応・移流（実 T/S 駆動）の順で進める。
                        if view.bio_river_nutrients {
                            bio.apply_river_nutrients(dt_bio, &river_nutrient_sources);
                        }
                        bio.step_with_env(dt_bio, &bio_u, &bio_v, &bio_w, temperature_slice, salinity_slice);
                    }
                }
                let plankton_field = bio.p_f32();
                particles.set_plankton(&plankton_field);
                particles.set_salinity(displayed_field.salinity().field().as_slice());
                // プランクトン沈降速度を設定（表示専用・m/day → m/s 変換）
                // 珪藻: 1 m/day ≈ 1.16e-5 m/s、微細鞭毛藻: 0.1 m/day
                // 沈降速度は表示のみで、物理モデルには影響しない
                particles.set_plankton_sink_speed(view.bio_sink_m_per_day as f64 / 86400.0);

                // 流線（トレーサー）はどの表示状態でも「表示中の流場」で流れる。
                // 時刻停止（Paused）でもその時刻の流線が見え、流れ続ける。
                // 再生中は再生速度に連動。完全に止めるのは明示的な流線凍結
                // （view.tracer_freeze・PNG 撮影用）だけ。
                if view.tracers_flowing() {
                    particles.update_styled(
                        displayed_field.velocity(),
                        temperature_slice,
                        &converter,
                        wall_dt.min(0.05),
                        config.render.particle_speed_multiplier
                            * replay_particle_speed(view.playback, view.replay_speed),
                        displayed_time,
                        config.render.particle_disappear_speed_mps,
                        &view.flow_options(),
                    );
                }
                let flow_vertices = particles.vertices();
                flow_vertices_len = flow_vertices.len();
                if !gpu_flow.update_vertices(renderer.device(), renderer.queue(), &flow_vertices) {
                    eprintln!(
                        "Flow vertex capacity exceeded: {} > {}",
                        flow_vertices.len(),
                        max_vertices
                    );
                }

                // 鉛直断面カーテン（湧昇観察用の表示オーバーレイ）。
                // 背景ヒートマップ（半透明の面）と流向矢印を重ねて描く。
                section_arg = if view.section.enabled {
                    let section_options = view.section_options();
                    let section_vertices = build_section_vertices(
                        displayed_field.velocity(),
                        temperature_slice,
                        &converter,
                        Some(&seafloor),
                        config.grid.terrain_vertical_scale,
                        displayed_time,
                        &section_options,
                    );
                    gpu_section.update_vertices(renderer.device(), renderer.queue(), &section_vertices);
                    if section_vertices.is_empty() { None } else { Some(&gpu_section) }
                } else {
                    None
                };

                // 半透明 TriangleList オーバーレイ: 断面背景ヒートマップと
                // プランクトン P ヒートマップ（単一層 / ボリューム）を同じバッファ・パスで描く。
                let mut fill_vertices = Vec::new();
                if view.section.enabled && view.section.fill {
                    let section_options = view.section_options();
                    // 生物スカラー背景（P/D/N/Si）はモデル場を直接カーテン化。
                    // 矢印は w（湧昇との対応）。それ以外は流速ベースの従来塗り。
                    let bio_fill = match view.section.color {
                        SectionColor::Plankton => {
                            let r = view.plankton_reference_mmol.max(0.01);
                            Some(build_section_scalar_fill_vertices(
                                &plankton_field, &coordinates, &converter, Some(&seafloor),
                                config.grid.terrain_vertical_scale, &section_options,
                                move |v| plankton_color(v, r),
                            ))
                        }
                        SectionColor::Detritus => Some(build_section_scalar_fill_vertices(
                            &bio.d_f32(), &coordinates, &converter, Some(&seafloor),
                            config.grid.terrain_vertical_scale, &section_options,
                            |v| detritus_color(v, SECTION_DETRITUS_REFERENCE_MMOL),
                        )),
                        SectionColor::Nutrient => Some(build_section_scalar_fill_vertices(
                            &bio.n_f32(), &coordinates, &converter, Some(&seafloor),
                            config.grid.terrain_vertical_scale, &section_options,
                            |v| nutrient_color(v, SECTION_NUTRIENT_REFERENCE_MMOL),
                        )),
                        SectionColor::Silicate => Some(build_section_scalar_fill_vertices(
                            &bio.si_f32(), &coordinates, &converter, Some(&seafloor),
                            config.grid.terrain_vertical_scale, &section_options,
                            |v| silicate_color(v, SECTION_SILICATE_REFERENCE_MMOL),
                        )),
                        _ => None,
                    };
                    match bio_fill {
                        Some(vertices) => fill_vertices.extend(vertices),
                        None => fill_vertices.extend(build_section_fill_vertices(
                            displayed_field.velocity(),
                            temperature_slice,
                            &converter,
                            Some(&seafloor),
                            config.grid.terrain_vertical_scale,
                            displayed_time,
                            &section_options,
                        )),
                    }
                }
                if view.show_plankton_map {
                    // プランクトンを粒子（PointList）で描画。
                    // FlowParticleSystem の粒子を RK4 で正確に流し、
                    // 現在位置だけを点として描画する。これにより粒子が
                    // 実際の流場で流される（固定された格子点ではない）。
                    // 色は粒子が通過した地点のプランクトン濃度で決まる。
                    let reference = view.plankton_reference_mmol.max(0.01);
                    let plankton_particles = particles.plankton_point_vertices(reference);
                    if !plankton_particles.is_empty() {
                        gpu_plankton_particles.update_vertices(renderer.device(), renderer.queue(), &plankton_particles);
                    }
                }
                section_fill_arg = if fill_vertices.is_empty() {
                    None
                } else {
                    gpu_section_fill.update_vertices(renderer.device(), renderer.queue(), &fill_vertices);
                    Some(&gpu_section_fill)
                };

                // 湧昇中心の 3D マーカー（深海から上がる矢印柱）。
                hotspot_arg = if view.show_hotspots && !stats.hotspots.is_empty() {
                    let hotspot_vertices = build_hotspot_vertices(
                        &stats.hotspots,
                        &converter,
                        config.grid.terrain_vertical_scale,
                        view.depth_band.0,
                        view.vertical_reference_mm_s.max(0.01) * 1.0e-3,
                    );
                    gpu_hotspots.update_vertices(renderer.device(), renderer.queue(), &hotspot_vertices);
                    if hotspot_vertices.is_empty() { None } else { Some(&gpu_hotspots) }
                } else {
                    None
                };
                } // !terrain_only

                camera_controller.update_with_dt(renderer.camera_mut(), wall_dt.min(0.05));
                let camera = renderer.camera_mut();
                let world_scale = config.grid.world_scale.max(1.0);
                let inside_terrain = camera.position.x >= 0.0
                    && camera.position.x <= world_scale
                    && camera.position.z >= 0.0
                    && camera.position.z <= world_scale;
                if inside_terrain && terrain.width > 0 && terrain.height > 0 {
                    let tx = ((camera.position.x / world_scale)
                        * (terrain.width.saturating_sub(1)) as f32)
                        .round() as usize;
                    let ty = ((camera.position.z / world_scale)
                        * (terrain.height.saturating_sub(1)) as f32)
                        .round() as usize;
                    let seabed_y = terrain.bathymetry
                        [ty.min(terrain.height - 1) * terrain.width + tx.min(terrain.width - 1)]
                        * config.grid.terrain_vertical_scale;
                    camera.position.y = camera.position.y.max(seabed_y + 250.0);
                }

                report_elapsed += wall_dt;
                report_frames += 1;
                title_elapsed += wall_dt;
                if title_elapsed >= 0.5 {
                    let state = if latest_computed_finished {
                        "完了"
                    } else {
                        "計算中"
                    };
                    window.set_title(&format!(
                        "Suruga Ocean Simulator | {} | step {} | t={:.2}/{:.2}s",
                        state,
                        latest_computed_step,
                        latest_computed_time,
                        config.simulation.duration_seconds
                    ));
                    title_elapsed = 0.0;

                    // 鉛直流の最大値（表示用の診断）。
                    let w = displayed_field.velocity().w().as_slice();
                    let mut max_up = 0.0_f32;
                    let mut max_down = 0.0_f32;
                    for &value in w {
                        if value.is_finite() {
                            if value > max_up { max_up = value; }
                            if value < max_down { max_down = value; }
                        }
                    }
                    stats.max_up_mm_s = max_up * 1000.0;
                    stats.max_down_mm_s = max_down * 1000.0;

                    // 湧昇中心と鉛直プロファイル（表示用の診断・約0.5秒ごと）。
                    // 表示領域内の水柱だけを集計する。
                    stats.hotspots = find_hotspots_within(
                        displayed_field.velocity(),
                        Some(&seafloor),
                        view.depth_band,
                        view.hotspot_count.clamp(1, 24),
                        0.15,
                        view.region(),
                    );
                    stats.w_profile =
                        vertical_w_profile_within(displayed_field.velocity(), Some(&seafloor), view.region());

                    // 表層塩分のサマリ（淡水プルーム診断・表示専用）。
                    stats.surface_salinity =
                        surface_salinity_stats(&displayed_field, &seafloor, view.region());

                    // NPZ 統計と表層平均 P の時系列（表示用の診断）。
                    // 生物時間が進むライブ中だけ記録する（停止・再生中は凍結）。
                    stats.bio = bio.stats();
                    stats.bio_profile = bio.layer_profile();
                    if view.playback.follows_live() {
                        stats.bio_history.push(stats.bio.surface_mean_p);
                        if stats.bio_history.len() > 240 {
                            stats.bio_history.remove(0);
                        }
                    }
                }
                stats.displayed_step = displayed_step;
                stats.computed_step = latest_computed_step;
                stats.computed_time = latest_computed_time;
                stats.finished = latest_computed_finished;
                stats.flow_vertices = flow_vertices_len;
                stats.band_seed_count = active_seeds.len();
                if report_elapsed >= 2.0 {
                    stats.fps = report_frames as f32 / report_elapsed;
                    println!(
                        "FPS: {:.1} | step: {} | sim t: {:.2}s / {:.2}s | flow vertices: {}",
                        stats.fps,
                        displayed_step,
                        displayed_time,
                        config.simulation.duration_seconds,
                        flow_vertices_len
                    );
                    report_elapsed = 0.0;
                    report_frames = 0;
                }

                let ocean = if !terrain_only && config.render.show_ocean_surface && view.show_ocean_surface {
                    Some(&gpu_ocean)
                } else {
                    None
                };
                let contours = if terrain_only {
                    if view.bathymetry.show_contour_lines { Some(&gpu_contours) } else { None }
                } else if config.render.show_bathymetry_contours && view.show_contours {
                    Some(&gpu_contours)
                } else {
                    None
                };
                // プランクトン粒子がオンのときは、流線（トレーサーの線＋十字マーカー）を
                // 非表示にする。プランクトン粒子自体が海流で流されるので、流線は冗長。
                // これにより「プランクトンを押すと謎の線が出る」問題を解消する。
                let show_flow_lines = !terrain_only
                    && !(view.show_plankton_map && gpu_plankton_particles.vertex_count() > 0)
                    && view.mode != ViewMode::Plankton;
                let flow_arg = if show_flow_lines { Some(&gpu_flow) } else { None };
                // プランクトン粒子を粒子ドットパイプラインで描画。
                // 流線トレーサー（gpu_particle_dots）とプランクトン粒子を同じパイプラインで
                // 描画するため、プランクトン表示がオンのときは plankton_particles を渡し、
                // オフのときは空の gpu_particle_dots を渡す。
                let plankton_arg = if !terrain_only && view.show_plankton_map && gpu_plankton_particles.vertex_count() > 0 {
                    Some(&gpu_plankton_particles)
                } else {
                    None
                };
                let dots_arg = if terrain_only { None } else { plankton_arg.or(Some(&gpu_particle_dots)) };

                // 河川表示（実河道オン/オフはパネルの「河川」タブで切替）。
                let (river_lines_arg, river_fill_arg) = if view.show_river_channels {
                    (
                        river_meshes.markers_with_channels.as_ref(),
                        river_meshes.channel_fill.as_ref(),
                    )
                } else {
                    (
                        river_meshes.beacons_only.as_ref().or(river_meshes.markers_with_channels.as_ref()),
                        None,
                    )
                };

                // PNG 保存（スライド用）。オフスクリーンへ同一シーンを描いて読み戻す。
                if pending_capture {
                    pending_capture = false;
                    match renderer.capture_rgba(
                        &gpu_terrain, ocean, contours, flow_arg, dots_arg,
                        section_fill_arg, section_arg, hotspot_arg, river_lines_arg, river_fill_arg, None,
                    ) {
                        Ok((w, h, rgba)) => match save_capture_png(&config, displayed_step, w, h, &rgba) {
                            Ok(path) => println!("PNG 保存: {} ({}×{})", path.display(), w, h),
                            Err(error) => eprintln!("PNG 書き込みエラー: {error:#}"),
                        },
                        Err(error) => eprintln!("キャプチャエラー: {error:#}"),
                    }
                }

                if let Err(error) = renderer.render_with_overlays(
                    &gpu_terrain,
                    ocean,
                    contours,
                    flow_arg,
                    dots_arg,
                    section_fill_arg,
                    section_arg,
                    hotspot_arg,
                    river_lines_arg,
                    river_fill_arg,
                    None,
                ) {
                    eprintln!("Render error: {error:#}");
                }
            }
            Event::WindowEvent { window_id, ref event } if window_id == time_window_id => {
                time_finder.handle_event(event);
            }
            Event::WindowEvent { window_id, ref event } if window_id == main_window_id => {
                // メイン窓のキーボードショートカット（表示のみ）。
                if let WindowEvent::KeyboardInput { event: key_event, .. } = event {
                    if key_event.state == ElementState::Pressed && !key_event.repeat {
                        match key_event.physical_key {
                            PhysicalKey::Code(KeyCode::Digit1) => view.set_mode(ViewMode::Neutral),
                            PhysicalKey::Code(KeyCode::Digit2) => view.set_mode(ViewMode::Temperature),
                            PhysicalKey::Code(KeyCode::Digit3) => view.set_mode(ViewMode::Upwelling),
                            PhysicalKey::Code(KeyCode::Digit4) => view.set_mode(ViewMode::Speed),
                            PhysicalKey::Code(KeyCode::Digit5) => view.set_mode(ViewMode::Origin),
                            PhysicalKey::Code(KeyCode::Digit6) => view.set_mode(ViewMode::Plankton),
                            PhysicalKey::Code(KeyCode::Digit7) => view.set_mode(ViewMode::Salinity),
                            PhysicalKey::Code(KeyCode::Digit0) => view.release_upwelling(),
                            PhysicalKey::Code(KeyCode::KeyB) => view.set_bathymetry_enabled(!view.bathymetry.enabled),
                            PhysicalKey::Code(KeyCode::KeyF) => pending_capture = true,
                            PhysicalKey::Code(KeyCode::KeyR) => view.reset_region(),
                            PhysicalKey::Code(KeyCode::KeyP) => view.toggle_playback(),
                            _ => {}
                        }
                    }
                }
                camera_controller.process(event);
            }
            _ => {}
        }
    })?;
    Ok(())
}

/// 表示領域内の表層塩分サマリ（パネル診断用・表示専用）。
///
/// 海底サンプラーで陸地を除外し、海域水柱の表層（z=0）だけを集計する。
/// 淡水の影響（塩分 33 PSU 未満の割合）も数える。ソルバー・データは不変。
fn surface_salinity_stats(
    field: &s_field::OceanField,
    seafloor: &Seafloor,
    region: GeoRegion,
) -> Option<SurfaceSalinityStats> {
    let coordinates = field.velocity().coordinates()?;
    let nx = coordinates.width();
    let ny = coordinates.height();
    if nx == 0 || ny == 0 {
        return None;
    }
    let salinity = field.salinity().field().as_slice();
    if salinity.len() < nx * ny {
        return None;
    }
    let mut min = f32::INFINITY;
    let mut max = f32::NEG_INFINITY;
    let mut sum = 0.0_f64;
    let mut count = 0_usize;
    let mut fresh = 0_usize;
    for y in 0..ny {
        let Some(lat) = coordinates.latitude_at(y) else { continue };
        for x in 0..nx {
            let Some(lon) = coordinates.longitude_at(x) else { continue };
            if !region.contains(lon, lat) {
                continue;
            }
            if seafloor.elevation_at(lon, lat) >= 0.0 {
                continue; // 陸地
            }
            let value = salinity[y * nx + x];
            if !value.is_finite() {
                continue;
            }
            min = min.min(value);
            max = max.max(value);
            sum += value as f64;
            count += 1;
            if value < 33.0 {
                fresh += 1;
            }
        }
    }
    if count == 0 {
        return None;
    }
    Some(SurfaceSalinityStats {
        min_psu: min,
        mean_psu: (sum / count as f64) as f32,
        max_psu: max,
        fresh_fraction: fresh as f32 / count as f32,
        water_cells: count,
    })
}

/// 現在のメインビューを PNG として保存する（スライド用）。
///
/// 保存先は <output.root>/captures/sos_step<step>_<unixmillis>.png。
/// RGBA8 をそのまま PNG に書く（BGRA サーフェスは capture_rgba 側で変換済み）。
fn save_capture_png(config: &Config, step: u64, width: u32, height: u32, rgba: &[u8]) -> Result<PathBuf> {
    let dir = config.output_root().join("captures");
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("キャプチャ保存ディレクトリを作成できません: {}", dir.display()))?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("sos_step{step}_{millis}.png"));
    let file = std::fs::File::create(&path)
        .with_context(|| format!("PNG ファイルを作成できません: {}", path.display()))?;
    let writer = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().context("PNG ヘッダを書けません")?;
    writer.write_image_data(rgba).context("PNG 画素データを書けません")?;
    Ok(path)
}

/// 衛星クロロフィル観測を読み込む（設定ファイル駆動）。
///
/// 1. `input.observations.chlorophyll.enabled=false` なら読み込まない。
/// 2. `file`（明示パス）が設定されていればそれを優先する。
///    欠落・破損時は警告を出して自動探索へフォールバックする。
/// 3. 出力ディレクトリの `observations/chl_*.csv` を名前順で探索し、
///    最初に解析できたものを使う（従来の挙動）。
fn load_chl_observation(config: &Config) -> Option<(s_bio::ChlObservation, String)> {
    if let Some(chl) = config.input.observations.chlorophyll.as_ref() {
        if !chl.enabled {
            println!("[プランクトン] 設定で観測読み込みが無効です（input.observations.chlorophyll.enabled=false）。");
            return None;
        }
        if let Some(file) = &chl.file {
            let path = config.resolve(file);
            if path.is_file() {
                match std::fs::read_to_string(&path) {
                    Ok(text) => match s_bio::ChlObservation::from_sos_csv(&text) {
                        Ok(obs) => return Some((obs, path.display().to_string())),
                        Err(error) => eprintln!("警告: 設定された観測ファイルを解析できません {}: {error}", path.display()),
                    },
                    Err(error) => eprintln!("警告: 設定された観測ファイルを読めません {}: {error}", path.display()),
                }
            } else {
                eprintln!(
                    "警告: 設定された観測ファイルがありません: {}。`cargo run -p simulator -- get --chlorophyll` で取得できます。",
                    path.display()
                );
            }
        }
    }
    let dir = config.output_root().join("observations");
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension().map(|ext| ext == "csv").unwrap_or(false)
                && path
                    .file_name()
                    .map(|name| name.to_string_lossy().starts_with("chl"))
                    .unwrap_or(false)
        })
        .collect();
    candidates.sort();
    for path in candidates {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        match s_bio::ChlObservation::from_sos_csv(&text) {
            Ok(obs) => return Some((obs, path.display().to_string())),
            Err(error) => eprintln!("警告: 観測ファイルを解析できません {}: {error}", path.display()),
        }
    }
    None
}

/// 描画地形の水柱と表示領域に拘束した粒子システムを生成する。
fn make_particles(seeds: &[[f32; 3]], config: &Config, seafloor: &Seafloor, region: GeoRegion) -> FlowParticleSystem {
    FlowParticleSystem::new_with_vertical_scale(
        seeds,
        config.render.particle_trail_points,
        config.grid.terrain_vertical_scale,
    )
    .with_seafloor(seafloor.clone())
    .with_region(region)
}

/// 粒子（再）構築直後に軌跡を育てるウォームアップ（表示専用）。
///
/// シーク・深度バンド変更・起動の最初のフレームから流線が見えるように、
/// 表示中の流場で軌跡長ぶんだけ見た目ステップを進める。時刻は進めない
/// （物理・入力データは不変。あくまでトレーサーの見た目だけ）。
fn warm_up_particles(
    particles: &mut FlowParticleSystem,
    field: &s_field::OceanField,
    converter: &GeoConverter,
    time: f64,
    trail_points: usize,
    config: &Config,
    options: &FlowDisplayOptions,
    plankton: &[f32],
) {
    particles.set_max_trail_points(trail_points);
    particles.set_plankton(plankton);
    particles.set_salinity(field.salinity().field().as_slice());
    let temperature = field.temperature().field().as_slice();
    for _ in 0..trail_points.clamp(8, 96) {
        particles.update_styled(
            field.velocity(),
            temperature,
            converter,
            1.0 / 60.0,
            config.render.particle_speed_multiplier,
            time,
            config.render.particle_disappear_speed_mps,
            options,
        );
    }
}

/// 表示領域内で深度バンド内のシードを選び、流線本数の割合を適用する。
/// バンド内にモデル層が無い場合は、最近傍層の水平分布をバンド中央深度へ
/// 写して使う（流速はトリリニア補間されるため表示として正当）。
fn band_seeds(
    all: &[[f32; 3]],
    fraction: f32,
    band: (f32, f32),
    model_depths: &[f32],
    region: GeoRegion,
) -> Vec<[f32; 3]> {
    if all.is_empty() {
        return Vec::new();
    }
    // 表示領域内のシードだけに絞り込む（狭い領域でも密度を保つため）。
    let in_region: Vec<[f32; 3]> = all
        .iter()
        .copied()
        .filter(|seed| region.contains(seed[0] as f64, seed[1] as f64))
        .collect();
    if in_region.is_empty() {
        return Vec::new();
    }
    let mut pool: Vec<[f32; 3]> = in_region
        .iter()
        .copied()
        .filter(|seed| seed[2] >= band.0 && seed[2] <= band.1)
        .collect();
    if pool.is_empty() {
        let center = ((band.0 + band.1) * 0.5).clamp(band.0, band.1);
        let level = model_depths
            .iter()
            .copied()
            .min_by(|a, b| (a - center).abs().total_cmp(&(b - center).abs()))
            .unwrap_or(center);
        pool = in_region
            .iter()
            .filter(|seed| (seed[2] - level).abs() < 0.5)
            .map(|seed| [seed[0], seed[1], center])
            .collect();
        if pool.is_empty() {
            pool = in_region.iter().map(|seed| [seed[0], seed[1], center]).collect();
        }
    }
    let desired = ((pool.len() as f32 * fraction.clamp(0.05, 1.0)).round() as usize)
        .clamp(1, pool.len());
    select_seed_subset(&pool, desired)
}

fn select_seed_subset(seeds: &[[f32; 3]], desired: usize) -> Vec<[f32; 3]> {
    if seeds.is_empty() || desired == 0 {
        return Vec::new();
    }
    if desired >= seeds.len() {
        return seeds.to_vec();
    }
    (0..desired)
        .map(|i| {
            let index = i.saturating_mul(seeds.len() - 1) / desired.saturating_sub(1).max(1);
            seeds[index]
        })
        .collect()
}

fn bounds_of(terrain: &TerrainData) -> GeoBounds {
    let lon_min = terrain.longitude.iter().copied().fold(f32::INFINITY, f32::min) as f64;
    let lon_max = terrain.longitude.iter().copied().fold(f32::NEG_INFINITY, f32::max) as f64;
    let lat_min = terrain.latitude.iter().copied().fold(f32::INFINITY, f32::min) as f64;
    let lat_max = terrain.latitude.iter().copied().fold(f32::NEG_INFINITY, f32::max) as f64;
    GeoBounds::new(lon_min, lon_max, lat_min, lat_max)
}

fn generate_seeds(
    coordinates: &Coordinates,
    bounds: &GeoBounds,
    terrain: &TerrainData,
    stride_x: usize,
    stride_y: usize,
) -> Vec<[f32; 3]> {
    let mut seeds = Vec::new();
    let stride_x = stride_x.max(1);
    let stride_y = stride_y.max(1);

    for &depth in coordinates.depth() {
        for y in (0..coordinates.height()).step_by(stride_y) {
            for x in (0..coordinates.width()).step_by(stride_x) {
                let (Some(lon), Some(lat)) =
                    (coordinates.longitude_at(x), coordinates.latitude_at(y))
                else {
                    continue;
                };
                push_seed_if_wet(&mut seeds, lon, lat, depth, bounds, terrain);
            }
        }

        if coordinates.width() > 1 && coordinates.height() > 1 {
            for y in 0..coordinates.height() - 1 {
                let (Some(lat0), Some(lat1)) =
                    (coordinates.latitude_at(y), coordinates.latitude_at(y + 1))
                else {
                    continue;
                };
                let lat = (lat0 + lat1) * 0.5;
                for x in 0..coordinates.width() - 1 {
                    let (Some(lon0), Some(lon1)) =
                        (coordinates.longitude_at(x), coordinates.longitude_at(x + 1))
                    else {
                        continue;
                    };
                    let lon = (lon0 + lon1) * 0.5;
                    push_seed_if_wet(&mut seeds, lon, lat, depth, bounds, terrain);
                }
            }
        }
    }
    seeds
}

fn push_seed_if_wet(
    seeds: &mut Vec<[f32; 3]>,
    lon: f64,
    lat: f64,
    depth: f32,
    bounds: &GeoBounds,
    terrain: &TerrainData,
) {
    if lon < bounds.lon_min || lon > bounds.lon_max || lat < bounds.lat_min || lat > bounds.lat_max {
        return;
    }
    let tx = nearest_index(&terrain.longitude, lon as f32).min(terrain.width - 1);
    let ty = nearest_index(&terrain.latitude, lat as f32).min(terrain.height - 1);
    let elevation = terrain.bathymetry[ty * terrain.width + tx];
    if elevation < 0.0 && depth <= -elevation {
        seeds.push([lon as f32, lat as f32, depth]);
    }
}

fn nearest_index(values: &[f32], value: f32) -> usize {
    values
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (**a - value).abs().total_cmp(&(**b - value).abs()))
        .map(|(index, _)| index)
        .unwrap_or(0)
}

/// 実河道データ（OSM 中心線）を読み込む（表示専用）。
///
/// 設定 `render.river_channels_file`（既定 data/rivers/osm_channels.json）。
/// 未取得・破損時は警告を出して河口ビーコンのみの表示にフォールバックする。
fn load_river_channels(config: &Config) -> Option<RiverChannelFile> {
    let Some(path) = &config.render.river_channels_file else {
        println!("[河川] 河道描画は設定で無効です（render.river_channels_file=null）。河口ビーコンのみ表示します。");
        return None;
    };
    let path = config.resolve(path);
    match river_channel::load(&path) {
        Ok(file) => {
            println!(
                "[河川] 実河道（OSM）を読み込みました: {} 河川 / {}（{}）",
                file.rivers.len(), path.display(), file.source,
            );
            Some(file)
        }
        Err(error) => {
            eprintln!("警告: 実河道データを読み込めません {}: {error:#}", path.display());
            eprintln!("      `cargo run -p simulator -- get --river-channels` で取得できます。河口ビーコンのみ表示します。");
            None
        }
    }
}

/// 河川オーバーレイの GPU メッシュ（表示専用）。
struct RiverMeshes {
    /// 河口ビーコン＋（実河道データがあれば）河道岸線。
    markers_with_channels: Option<GpuFlowMesh>,
    /// ビーコンのみ（河道表示オフ用）。河道データが無ければ None。
    beacons_only: Option<GpuFlowMesh>,
    /// 実河道の半透明リボン（TriangleList）。
    channel_fill: Option<GpuFlowMesh>,
}

/// 河川オーバーレイを構築する（表示専用・ソルバー／入力データは不変）。
///
/// - 河口ビーコン: 赤い垂直線＋十字。位置は実河道の河口（OSM）を優先。
/// - 実河道: OSM の河道中心線（蛇行・分流を含む実データ）を地形標高に
///   ドレープした幅付きリボンと岸線で描く。直線的なスタイライズ線は廃止。
fn create_river_meshes(
    device: &wgpu::Device,
    rivers: &[crate::config::RiverConfig],
    channels: Option<&RiverChannelFile>,
    geo_converter: &GeoConverter,
    seafloor: &Seafloor,
    vertical_scale: f32,
) -> RiverMeshes {
    let beacons = river_beacon_vertices(rivers, channels, geo_converter, seafloor, vertical_scale);
    let meshes = channels.map(|file| {
        river_channel::build_channel_meshes(file, rivers, geo_converter, seafloor, vertical_scale)
    });
    let (banks, fill) = match meshes {
        Some(meshes) => (meshes.banks, meshes.fill),
        None => (Vec::new(), Vec::new()),
    };

    let mut with_channels = beacons.clone();
    with_channels.extend(banks);
    let markers_with_channels = if with_channels.is_empty() {
        None
    } else {
        Some(GpuFlowMesh::from_flow_vertices(device, &with_channels))
    };
    let has_channels = channels.is_some() && !fill.is_empty();
    let beacons_only = if has_channels && !beacons.is_empty() {
        Some(GpuFlowMesh::from_flow_vertices(device, &beacons))
    } else {
        None
    };
    let channel_fill = if fill.is_empty() {
        None
    } else {
        Some(GpuFlowMesh::from_flow_vertices(device, &fill))
    };
    RiverMeshes { markers_with_channels, beacons_only, channel_fill }
}

/// 有効な河口ごとに赤い垂直ビーコン（地表から立ち上がる線＋頂部の十字）。
/// 位置は実河道の河口（OSM 本流端点）を優先し、無ければ設定座標を使う。
fn river_beacon_vertices(
    rivers: &[crate::config::RiverConfig],
    channels: Option<&RiverChannelFile>,
    geo_converter: &GeoConverter,
    seafloor: &Seafloor,
    vertical_scale: f32,
) -> Vec<FlowVertex> {
    let mut vertices = Vec::new();
    let world_scale = geo_converter.scale().max(1.0);
    let lift = world_scale * 0.0006; // 地形面のわずかに上（Zファイティング防止）
    let beacon_height = world_scale * 0.03;
    let arm = world_scale * 0.004;
    let red = [1.0, 0.25, 0.2];

    for river in rivers {
        if !river.enabled {
            continue;
        }
        let (longitude, latitude) = channels
            .and_then(|file| file.rivers.iter().find(|c| c.id == river.id))
            .map(|channel| (channel.mouth[0], channel.mouth[1]))
            .unwrap_or((river.longitude, river.latitude));
        let ground = seafloor.elevation_at(longitude, latitude).max(0.0);
        let base = geo_converter.geo_to_world(longitude, latitude);
        let base_y = ground * vertical_scale + lift;
        let bottom = [base[0], base_y, base[2]];
        let top = [base[0], base_y + beacon_height, base[2]];

        vertices.push(FlowVertex { position: bottom, color: red });
        vertices.push(FlowVertex { position: top, color: red });
        for center in [top, bottom] {
            vertices.push(FlowVertex { position: [center[0] - arm, center[1], center[2]], color: red });
            vertices.push(FlowVertex { position: [center[0] + arm, center[1], center[2]], color: red });
            vertices.push(FlowVertex { position: [center[0], center[1], center[2] - arm], color: red });
            vertices.push(FlowVertex { position: [center[0], center[1], center[2] + arm], color: red });
        }
    }
    vertices
}
