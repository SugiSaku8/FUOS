use anyhow::{Context, Result, ensure};
use s_field::{
    BoundaryField, Field4D, Grid4D, Metadata, OceanField, SalinityField,
    TemperatureField, VelocityField,
};
use s_sof::{
    builder::SofPackageBuilder,
    grid::{GridData, GridReader},
    package::SofPackage,
    package_reader::SofPackageReader,
};
use std::{fs, path::Path};

use crate::source_bundle::{SourceBundle, SourceCoordinates};
use crate::grid_builder::GridBuilder;

use crate::config::Config;

#[derive(Clone, Debug)]
pub struct TerrainData {
    pub longitude: Vec<f32>,
    pub latitude: Vec<f32>,
    pub bathymetry: Vec<f32>,
    pub width: usize,
    pub height: usize,
}

impl TerrainData {
    pub fn from_grid(grid: GridData) -> Result<Self> {
        let width = grid.longitude.len();
        let height = grid.latitude.len();
        ensure!(width >= 2 && height >= 2, "地形格子は2×2以上必要です");
        ensure!(grid.bathymetry.len() == width * height,
            "bathymetry サイズ不一致: {} != {}", grid.bathymetry.len(), width * height);
        ensure!(grid.longitude.iter().chain(grid.latitude.iter()).chain(grid.bathymetry.iter()).all(|v| v.is_finite()),
            "地形データに NaN / Infinity が含まれています");
        Ok(Self {
            longitude: grid.longitude,
            latitude: grid.latitude,
            bathymetry: grid.bathymetry,
            width,
            height,
        })
    }

    pub fn max_depth_m(&self) -> f32 {
        self.bathymetry.iter().map(|v| (-*v).max(0.0)).fold(0.0, f32::max)
    }

    pub fn latitude_step(&self) -> f32 {
        average_step(&self.latitude).max(1.0e-6)
    }

    pub fn longitude_step(&self) -> f32 {
        average_step(&self.longitude).max(1.0e-6)
    }
}

#[derive(Debug)]
pub struct DatasetBundle {
    pub terrain: TerrainData,
    pub field: OceanField,
    pub depths: Vec<f32>,
}

/// Load an already-generated SOF package without regenerating inputs.
pub fn load_existing_sof(config: &Config) -> Result<DatasetBundle> {
    let input_package_path = config.output_root().join("input.sof");
    ensure!(input_package_path.is_dir(),
        "SOFパッケージがありません: {}。先に cargo run -p simulator -- generate を実行してください。",
        input_package_path.display());

    println!("SOFからシミュレーション入力を読み込みます: {}", input_package_path.display());
    let package = SofPackageReader::open(&input_package_path)
        .context("SOFパッケージを開けません")?;
    let mut field = package.read_initial()
        .context("SOFの initial.snc を読み込めません")?;
    // `simulate` reads an existing SOF directly, so sanitize legacy packages here too.
    // HYCOM's finite -30000 fill marker must never reach the solver/CFL estimator.
    let removed_missing = sanitize_missing_ocean_cells(&mut field);
    if removed_missing > 0 {
        println!("      HYCOM欠損セルを無効化: {removed_missing} cells (u/v/w/T/S)");
    }
    let depths = field.coordinates().depth().to_vec();
    ensure!(!depths.is_empty(), "SOFの初期場に深度座標がありません");

    let terrain_package = SofPackage::open(&input_package_path)
        .context("SOFパッケージの地形データを開けません")?;
    let terrain = TerrainData::from_grid(
        terrain_package.read_terrain().context("SOFの terrain.snc を読み込めません")?,
    )?;

    println!("SOF読み込み完了: grid={}×{}×{} (lon × lat × depth)",
        field.velocity().grid().width(), field.velocity().grid().height(), depths.len());
    report_surface_flow_regime(&field);
    Ok(DatasetBundle { terrain, field, depths })
}

pub fn build_from_validated(config: &Config) -> Result<DatasetBundle> {
    println!("[1/7] 設定・入力データを読み込みます");
    let terrain_source = config.input.terrain_output.as_ref()
        
        .ok_or_else(|| anyhow::anyhow!("input.terrain_output が必要です"))?;
    let terrain_path = config.resolve(terrain_source);
    let mut terrain_reader = GridReader::open(&terrain_path)
        .with_context(|| format!("地形SOFを開けません: {}", terrain_path.display()))?;
    let terrain = TerrainData::from_grid(
        terrain_reader.read().context("地形SOFの読み込みに失敗しました")?,
    )?;

    let source = load_source_bundle(config)?;
    let source_coordinates = source.coordinates;
    ensure!(strictly_increasing(&source_coordinates.depth), "元データの深度は昇順である必要があります");
    ensure!(strictly_increasing_f64(&source_coordinates.latitude), "元データの緯度は昇順である必要があります");
    ensure!(strictly_increasing_f64(&source_coordinates.longitude), "元データの経度は昇順である必要があります");

    let source_width = source_coordinates.longitude.len();
    let source_height = source_coordinates.latitude.len();
    let source_plane = source_width * source_height;
    let source_count = source_plane * source_coordinates.depth.len();
    // Missing fields are explicit initial defaults, not recovered observations.
    let mut source_u = source.velocity_u.unwrap_or_else(|| { println!("      注意: 速度データなし。u=0 m/s で初期化します。"); vec![0.0; source_count] });
    let mut source_v = source.velocity_v.unwrap_or_else(|| { println!("      注意: 速度データなし。v=0 m/s で初期化します。"); vec![0.0; source_count] });
    let mut source_w = source.velocity_w.unwrap_or_else(|| { println!("      注意: 鉛直流速 w がありません。w=0 m/s で初期化します（観測値ではありません）。"); vec![0.0; source_count] });
    let mut source_t = source.temperature.unwrap_or_else(|| { println!("      注意: 水温データなし。初期値15°Cで初期化します（観測値ではありません）。"); vec![15.0; source_count] });
    let mut source_s = source.salinity.unwrap_or_else(|| { println!("      注意: 塩分データなし。初期値35 PSUで初期化します（観測値ではありません）。"); vec![35.0; source_count] });
    for (name, values) in [
        ("u", &source_u), ("v", &source_v), ("w", &source_w),
        ("temperature", &source_t), ("salinity", &source_s),
    ] {
        ensure!(values.len() == source_count,
            "{} データの要素数が不正です: {} != {} (depth={} × lat={} × lon={})",
            name, values.len(), source_count, source_coordinates.depth.len(), source_height, source_width);
    }

    // HYCOM packed fill values (typically -30000) are finite, so ordinary
    // NaN/Infinity checks do not catch them. Mark the entire source cell dry
    // before vertical interpolation; otherwise -30000 contaminates adjacent
    // layers and produces enormous, non-physical CFL numbers.
    let sanitized_source_cells = sanitize_source_cells(
        &mut source_u, &mut source_v, &mut source_w, &mut source_t, &mut source_s,
    );
    if sanitized_source_cells > 0 {
        println!("      HYCOM欠損セルを無効化: {sanitized_source_cells} / {source_count}");
    }

    let generated_grid = GridBuilder::build(&terrain, &source_coordinates, config.grid.depth_interval_m)?;
    let grid = generated_grid.grid;
    let coordinates = generated_grid.coordinates;
    let depths = generated_grid.depths;
    let interval = config.grid.depth_interval_m;
    let depth_count = depths.len();

    println!("[2/7] GridBuilder: {} × {} × {} (lon × lat × depth)", source_width, source_height, depth_count);
    println!("      深度 0..{:.0}m / Δz={:.0}m / dx={:.1}m / dy={:.1}m",
        generated_grid.max_sim_depth_m, interval, generated_grid.dx_m, generated_grid.dy_m);

    let mut u = expand_profile(&source_u, &source_coordinates.depth, &depths, source_plane,
        config.grid.deep_velocity_decay_scale_m, true);
    let mut v = expand_profile(&source_v, &source_coordinates.depth, &depths, source_plane,
        config.grid.deep_velocity_decay_scale_m, true);
    let mut t = expand_profile(&source_t, &source_coordinates.depth, &depths, source_plane,
        config.grid.deep_velocity_decay_scale_m, false);
    let mut s = expand_profile(&source_s, &source_coordinates.depth, &depths, source_plane,
        config.grid.deep_velocity_decay_scale_m, false);
    let mut w = expand_profile(&source_w, &source_coordinates.depth, &depths, source_plane,
        config.grid.deep_velocity_decay_scale_m, true);

    // The source and terrain grids have different resolutions; map to the nearest terrain cell.
    let masked_cells = apply_bathymetry_mask(
        &mut u, &mut v, &mut w, &mut t, &mut s, &source_coordinates, &depths, &terrain,
    );
    let mut velocity = VelocityField::with_coordinates(grid.clone(), coordinates.clone());
    velocity.u_mut().replace(u);
    velocity.v_mut().replace(v);
    velocity.w_mut().replace(w);
    let temperature = TemperatureField::from_field(Field4D::from_vec(grid.clone(), t));
    let salinity = SalinityField::from_field(Field4D::from_vec(grid.clone(), s));

    let mut metadata = Metadata::new();
    metadata.set_dataset_name(config.name.clone());
    metadata.set_title("Suruga Bay ocean simulation initial state");
    metadata.set_institution("Suruga Ocean Simulator");
    let source_description = if let Some(netcdf) = &config.input.netcdf {
        format!("Public input terrain={}, HYCOM output={}", config.input.terrain_source.as_ref().or(netcdf.terrain_file.as_ref()).map(|p| p.display().to_string()).unwrap_or_else(|| "not set".into()), config.hycom_output_path(netcdf).display())
    } else {
        "Configured source bundle / raw velocity, temperature, salinity and bathymetry inputs".to_string()
    };
    metadata.set_source(source_description);
    metadata.set_history("Generated by apps/simulator dataset preparation");
    metadata.set_comment("Velocity below the deepest source layer is initialized using exponential attenuation; it is not source-observed deep data.");
    let boundary = derive_boundary_field(&velocity);
    let field = OceanField::new(
        coordinates, metadata, velocity, temperature, salinity, boundary,
    );
    println!("[5/7] 初期状態・境界条件・再開状態の元フィールドを構築しました。");

    let output_root = config.output_root();
    fs::create_dir_all(&output_root)
        .with_context(|| format!("出力先を作成できません: {}", output_root.display()))?;
    let input_package_path = output_root.join("input.sof");
    write_package(&input_package_path, &config.name, &field, &terrain, &depths, interval)?;
    println!("[6/7] SOFパッケージを生成: {}", input_package_path.display());

    // Use the serialized SOF as the actual simulation input.
    let package = SofPackageReader::open(&input_package_path)?;
    let field_from_sof = package.read_initial()
        .context("生成したSOFのinitial.sncを再読込できません")?;
    let terrain_package = SofPackage::open(&input_package_path)
        .context("生成したSOFパッケージを開けません")?;
    let terrain_from_sof = TerrainData::from_grid(
        terrain_package.read_terrain().context("生成したSOFのterrain.sncを再読込できません")?,
    )?;
    println!("[7/7] SOFを再読込して検証しました。");
    println!("      source grid={}×{}×{}, masked land/sub-bottom cells={}",
        source_width, source_height, depth_count, masked_cells);

    Ok(DatasetBundle { terrain: terrain_from_sof, field: field_from_sof, depths })
}

pub fn write_package(
    output: &Path,
    name: &str,
    field: &OceanField,
    terrain: &TerrainData,
    depths: &[f32],
    depth_interval: f32,
) -> Result<()> {
    write_result_package(output, name, field, field, terrain, depths, depth_interval)
}

/// Write a package that preserves the original initial state and stores the current
/// simulation state in restart.snc (and boundary.snc).
pub fn write_result_package(
    output: &Path,
    name: &str,
    initial_field: &OceanField,
    current_field: &OceanField,
    terrain: &TerrainData,
    depths: &[f32],
    depth_interval: f32,
) -> Result<()> {
    // SOF grid.snc must share the solver grid axes with initial.snc/restart.snc.
    // The high-resolution source terrain remains available as the configured render input;
    // a nearest-neighbour bathymetry sample is stored alongside the solver grid in SOF.
    let coordinates = current_field.coordinates();
    let solver_grid = *current_field.velocity().grid();
    let latitude = coordinates.latitude().iter().map(|v| *v as f32).collect::<Vec<_>>();
    let longitude = coordinates.longitude().iter().map(|v| *v as f32).collect::<Vec<_>>();
    ensure!((solver_grid.dz() - depth_interval).abs() < 1.0e-3,
        "SOFの鉛直格子間隔が設定値と一致しません: {} != {}", solver_grid.dz(), depth_interval);
    let bathymetry = resample_bathymetry(terrain, &latitude, &longitude);
    let plane = latitude.len() * longitude.len();
    let zeros = vec![0.0_f32; plane];
    let terrain_grid = Grid4D::new(
        [1, 1, terrain.height, terrain.width],
        [1.0, 1.0, terrain.latitude_step() * 110_540.0,
            terrain.longitude_step() * 111_320.0 * (terrain.latitude.iter().map(|v| *v as f64).sum::<f64>() / terrain.latitude.len() as f64).to_radians().cos().abs() as f32],
    );
    SofPackageBuilder::new(name)
        .grid(solver_grid, latitude, longitude, depths.to_vec(), bathymetry)
        .terrain(terrain_grid, terrain.latitude.clone(), terrain.longitude.clone(), vec![0.0], terrain.bathymetry.clone())
        .boundary(current_field.clone())
        .initial(initial_field.clone())
        .restart(current_field.clone())
        .forcing(zeros.clone(), zeros.clone(), zeros)
        .build(output)
        .with_context(|| format!("SOFパッケージを書き込めません: {}", output.display()))?;
    Ok(())
}

fn resample_bathymetry(terrain: &TerrainData, latitude: &[f32], longitude: &[f32]) -> Vec<f32> {
    let mut values = Vec::with_capacity(latitude.len() * longitude.len());
    for &lat in latitude {
        let ty = nearest_index(&terrain.latitude, lat).min(terrain.height - 1);
        for &lon in longitude {
            let tx = nearest_index(&terrain.longitude, lon).min(terrain.width - 1);
            values.push(terrain.bathymetry[ty * terrain.width + tx]);
        }
    }
    values
}


/// Extracts the four edge faces from the generated velocity field for boundary.snc.
/// Values are copied from the source-derived initial state; they are not a forecast.
fn derive_boundary_field(source: &VelocityField) -> BoundaryField {
    let grid = *source.grid();
    let nx = grid.width();
    let ny = grid.height();
    let nz = grid.depth();
    let plane = nx * ny;
    let count = grid.len();
    let su = source.u().as_slice();
    let sv = source.v().as_slice();
    let sw = source.w().as_slice();
    let mut west = VelocityField::new(grid.clone());
    let mut east = VelocityField::new(grid.clone());
    let mut north = VelocityField::new(grid.clone());
    let mut south = VelocityField::new(grid);
    let mut edge_data: [[Vec<f32>; 3]; 4] =
        std::array::from_fn(|_| std::array::from_fn(|_| vec![0.0_f32; count]));
    for z in 0..nz {
        for y in 0..ny {
            for x in 0..nx {
                let i = z * plane + y * nx + x;
                let values = [su[i], sv[i], sw[i]];
                if x == 0 { edge_data[0][0][i] = values[0]; edge_data[0][1][i] = values[1]; edge_data[0][2][i] = values[2]; }
                if x + 1 == nx { edge_data[1][0][i] = values[0]; edge_data[1][1][i] = values[1]; edge_data[1][2][i] = values[2]; }
                if y + 1 == ny { edge_data[2][0][i] = values[0]; edge_data[2][1][i] = values[1]; edge_data[2][2][i] = values[2]; }
                if y == 0 { edge_data[3][0][i] = values[0]; edge_data[3][1][i] = values[1]; edge_data[3][2][i] = values[2]; }
            }
        }
    }
    west.u_mut().replace(edge_data[0][0].clone());
    west.v_mut().replace(edge_data[0][1].clone());
    west.w_mut().replace(edge_data[0][2].clone());
    east.u_mut().replace(edge_data[1][0].clone());
    east.v_mut().replace(edge_data[1][1].clone());
    east.w_mut().replace(edge_data[1][2].clone());
    north.u_mut().replace(edge_data[2][0].clone());
    north.v_mut().replace(edge_data[2][1].clone());
    north.w_mut().replace(edge_data[2][2].clone());
    south.u_mut().replace(edge_data[3][0].clone());
    south.v_mut().replace(edge_data[3][1].clone());
    south.w_mut().replace(edge_data[3][2].clone());
    BoundaryField::new(west, east, north, south)
}

fn load_source_bundle(config: &Config) -> Result<SourceBundle> {
    if let Some(bundle_path) = &config.input.source_bundle {
        let path = config.resolve(bundle_path);
        if path.exists() {
            return SourceBundle::read(&path)
                .with_context(|| format!("ソースバンドルを読み込めません: {}", path.display()));
        }
        // A configured bundle is authoritative; do not silently fall back to stale raw files.
        anyhow::bail!("ソースバンドルがありません: {}。`cargo run -p simulator -- generate` を実行してください。", path.display());
    }
    let coordinates_path = config.input.source_coordinates.as_ref()
        .ok_or_else(|| anyhow::anyhow!("source_bundle または source_coordinates が必要です"))?;
    let coordinate_path = config.resolve(coordinates_path);
    let coordinate_bytes = fs::read(&coordinate_path)
        .with_context(|| format!("座標JSONを読めません: {}", coordinate_path.display()))?;
    let coordinates: SourceCoordinates = serde_json::from_slice(&coordinate_bytes)
        .with_context(|| format!("座標JSONが不正です: {}", coordinate_path.display()))?;
    let read_optional = |value: &Option<std::path::PathBuf>, name: &str| -> Result<Option<Vec<f32>>> {
        match value {
            Some(path) => Ok(Some(read_f32(config.resolve(path).as_path())?)),
            None => { println!("      注意: legacy 設定に {} がありません。デフォルト値を使用します。", name); Ok(None) }
        }
    };
    let u = read_optional(&config.input.velocity_u, "velocity_u")?;
    let v = read_optional(&config.input.velocity_v, "velocity_v")?;
    ensure!(u.is_some() == v.is_some(), "legacy 入力では u と v を両方指定してください");
    Ok(SourceBundle { coordinates, velocity_u: u, velocity_v: v, velocity_w: None,
        temperature: read_optional(&config.input.temperature, "temperature")?,
        salinity: read_optional(&config.input.salinity, "salinity")? })
}

fn read_f32(path: &Path) -> Result<Vec<f32>> {
    let bytes = fs::read(path).with_context(|| format!("バイナリを読めません: {}", path.display()))?;
    ensure!(bytes.len() % 4 == 0, "f32バイナリのサイズが4の倍数ではありません: {}", path.display());
    let values = bytes.chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect::<Vec<_>>();
    ensure!(values.iter().all(|v| v.is_finite()), "非有限値を含むバイナリです: {}", path.display());
    Ok(values)
}

/// Treat finite packed fill markers and physically impossible sentinel values as missing.
#[inline]
fn is_missing_hycom_value(value: f32) -> bool {
    !value.is_finite() || value.abs() >= 1_000.0
}

fn sanitize_source_cells(
    u: &mut [f32], v: &mut [f32], w: &mut [f32], t: &mut [f32], s: &mut [f32],
) -> usize {
    let count = u.len().min(v.len()).min(w.len()).min(t.len()).min(s.len());
    let mut removed = 0;
    for i in 0..count {
        // Sanitize each variable independently. A missing temperature value must
        // not erase otherwise-valid velocity components (and vice versa).
        let mut cell_changed = false;
        for value in [&mut u[i], &mut v[i], &mut w[i], &mut t[i], &mut s[i]] {
            if is_missing_hycom_value(*value) {
                *value = 0.0;
                cell_changed = true;
            }
        }
        if cell_changed {
            removed += 1;
        }
    }
    removed
}

/// Sanitize already-created SOF initial states as well as newly generated inputs.
/// This is needed because `simulate` loads `input.sof` without rerunning NetCDF preprocessing.
fn sanitize_missing_ocean_cells(field: &mut OceanField) -> usize {
    let mut u = field.velocity().u().as_slice().to_vec();
    let mut v = field.velocity().v().as_slice().to_vec();
    let mut w = field.velocity().w().as_slice().to_vec();
    let mut t = field.temperature().field().as_slice().to_vec();
    let mut s = field.salinity().field().as_slice().to_vec();
    let removed = sanitize_source_cells(&mut u, &mut v, &mut w, &mut t, &mut s);
    if removed > 0 {
        field.velocity_mut().u_mut().replace(u);
        field.velocity_mut().v_mut().replace(v);
        field.velocity_mut().w_mut().replace(w);
        field.temperature_mut().field_mut().as_mut_slice().copy_from_slice(&t);
        field.salinity_mut().field_mut().as_mut_slice().copy_from_slice(&s);
    }
    removed
}

/// Read-only diagnostic of the surface flow regime in the loaded snapshot.
///
/// The HYCOM GLBy0.08/expt_93.0 archive (through 2024-09) lies entirely inside
/// the 2017–2025 Kuroshio large-meander period, so a westward mean flow south
/// of Suruga Bay is the data-faithful recirculation, not a sign error. This
/// report only prints what the initial state contains; it never modifies it.
fn report_surface_flow_regime(field: &OceanField) {
    let velocity = field.velocity();
    let grid = *velocity.grid();
    let coordinates = field.coordinates();
    let Some(summary) = summarize_surface_flow(
        velocity.u().as_slice(),
        velocity.v().as_slice(),
        grid.width(),
        grid.height(),
        coordinates.latitude(),
        coordinates.longitude(),
    ) else {
        return;
    };
    if summary.active_cells == 0 && summary.max_speed <= 0.0 {
        println!("[流向レジーム] 表層に有効な流れがありません（全セルがマスク済みまたは停滞）。");
        return;
    }
    if summary.active_cells > 0 {
        println!(
            "[流向レジーム] 南側帯 lat {:.2}..{:.2}: 平均 u={:+.3} m/s, v={:+.3} m/s (有効{}セル) → {}",
            summary.band_lat_min, summary.band_lat_max,
            summary.mean_u, summary.mean_v, summary.active_cells,
            regime_label(summary.mean_u),
        );
    }
    if summary.max_speed > 0.0 {
        println!(
            "              表層最強流: lon={:.2}, lat={:.2}, |V|={:.3} m/s (u={:+.3}, v={:+.3})",
            summary.max_speed_lon, summary.max_speed_lat, summary.max_speed,
            summary.max_speed_u, summary.max_speed_v,
        );
    }
    println!("              入力快照の読み取り専用診断です。流向はデータが決定します（93.0アーカイブは2017–2025年の大蛇行期をカバー）。");
}

struct SurfaceFlowSummary {
    band_lat_min: f64,
    band_lat_max: f64,
    active_cells: usize,
    mean_u: f64,
    mean_v: f64,
    max_speed: f64,
    max_speed_lon: f64,
    max_speed_lat: f64,
    max_speed_u: f64,
    max_speed_v: f64,
}

/// Summarize the surface (z=0) layer. Masked land/missing cells carry exact
/// zeros and are excluded so they do not dilute the mean; the southern band
/// is the southern quarter of the domain, where the large-meander
/// recirculation south of Suruga Bay appears.
fn summarize_surface_flow(
    u: &[f32], v: &[f32], nx: usize, ny: usize,
    latitude: &[f64], longitude: &[f64],
) -> Option<SurfaceFlowSummary> {
    if nx == 0 || ny == 0 || latitude.len() != ny || longitude.len() != nx {
        return None;
    }
    let plane = nx * ny;
    if u.len() < plane || v.len() < plane {
        return None;
    }
    let lat_min = latitude.iter().copied().fold(f64::INFINITY, f64::min);
    let lat_max = latitude.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let band_lat_max = lat_min + (lat_max - lat_min) * 0.25;
    let mut sum_u = 0.0_f64;
    let mut sum_v = 0.0_f64;
    let mut active_cells = 0_usize;
    let mut max_speed = 0.0_f64;
    let mut max_at = (0_usize, 0_usize);
    let mut max_uv = (0.0_f64, 0.0_f64);
    for y in 0..ny {
        for x in 0..nx {
            let i = y * nx + x;
            let (ui, vi) = (u[i] as f64, v[i] as f64);
            if !ui.is_finite() || !vi.is_finite() || (ui == 0.0 && vi == 0.0) {
                continue;
            }
            let speed = ui.hypot(vi);
            if speed > max_speed {
                max_speed = speed;
                max_at = (x, y);
                max_uv = (ui, vi);
            }
            if latitude[y] <= band_lat_max {
                sum_u += ui;
                sum_v += vi;
                active_cells += 1;
            }
        }
    }
    let (mean_u, mean_v) = if active_cells > 0 {
        (sum_u / active_cells as f64, sum_v / active_cells as f64)
    } else {
        (0.0, 0.0)
    };
    Some(SurfaceFlowSummary {
        band_lat_min: lat_min,
        band_lat_max,
        active_cells,
        mean_u,
        mean_v,
        max_speed,
        max_speed_lon: longitude[max_at.0],
        max_speed_lat: latitude[max_at.1],
        max_speed_u: max_uv.0,
        max_speed_v: max_uv.1,
    })
}

fn regime_label(mean_u: f64) -> &'static str {
    if mean_u <= -0.02 {
        "西向き卓越（大蛇行期の還流と整合）"
    } else if mean_u >= 0.02 {
        "東向き卓越（通常流路の向き）"
    } else {
        "東西成分は弱い（判定保留）"
    }
}

fn expand_profile(
    source: &[f32], source_depths: &[f32], target_depths: &[f32], plane: usize,
    decay_scale: f32, attenuate_deep: bool,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(target_depths.len() * plane);
    let last_source_depth = *source_depths.last().unwrap_or(&0.0);
    for &depth in target_depths {
        if depth > last_source_depth {
            let last_offset = (source_depths.len() - 1) * plane;
            let factor = if attenuate_deep {
                (-(depth - last_source_depth) / decay_scale).exp()
            } else { 1.0 };
            out.extend(source[last_offset..last_offset + plane].iter().map(|v| *v * factor));
            continue;
        }
        let upper = source_depths.iter().position(|d| *d >= depth).unwrap_or(source_depths.len() - 1);
        let lower = upper.saturating_sub(1);
        let span = source_depths[upper] - source_depths[lower];
        let weight = if span > 0.0 { (depth - source_depths[lower]) / span } else { 0.0 };
        let low_offset = lower * plane;
        let high_offset = upper * plane;
        for i in 0..plane {
            out.push(source[low_offset + i] * (1.0 - weight) + source[high_offset + i] * weight);
        }
    }
    out
}

fn apply_bathymetry_mask(
    u: &mut [f32], v: &mut [f32], w: &mut [f32], t: &mut [f32], s: &mut [f32],
    source: &SourceCoordinates, depths: &[f32], terrain: &TerrainData,
) -> usize {
    let width = source.longitude.len();
    let height = source.latitude.len();
    let plane = width * height;
    let mut masked = 0usize;
    for (z, &depth) in depths.iter().enumerate() {
        for y in 0..height {
            for x in 0..width {
                let tx = nearest_index(&terrain.longitude, source.longitude[x] as f32).min(terrain.width - 1);
                let ty = nearest_index(&terrain.latitude, source.latitude[y] as f32).min(terrain.height - 1);
                let elevation = terrain.bathymetry[ty * terrain.width + tx];
                if elevation >= 0.0 || depth > -elevation {
                    let i = z * plane + y * width + x;
                    u[i] = 0.0;
                    v[i] = 0.0;
                    w[i] = 0.0;
                    t[i] = 0.0;
                    s[i] = 0.0;
                    masked += 1;
                }
            }
        }
    }
    masked
}

fn nearest_index(values: &[f32], value: f32) -> usize {
    values.iter().enumerate()
        .min_by(|(_, a), (_, b)| (**a - value).abs().total_cmp(&(**b - value).abs()))
        .map(|(i, _)| i).unwrap_or(0)
}
fn average_step(values: &[f32]) -> f32 {
    if values.len() < 2 { return 1.0; }
    values.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f32>() / (values.len() - 1) as f32
}
fn strictly_increasing(values: &[f32]) -> bool { values.windows(2).all(|w| w[1] > w[0]) }
fn strictly_increasing_f64(values: &[f64]) -> bool { values.windows(2).all(|w| w[1] > w[0]) }

#[cfg(test)]
mod missing_value_tests {
    use super::sanitize_source_cells;

    #[test]
    fn hycom_fill_marker_is_sanitized_per_variable() {
        let mut u = vec![0.25, -30_000.0, 0.10];
        let mut v = vec![0.10, 0.20, 0.05];
        let mut w = vec![0.0, 0.0, 0.0];
        let mut t = vec![20.0, 18.0, 19.0];
        let mut s = vec![34.0, 34.5, 34.2];

        let removed = sanitize_source_cells(&mut u, &mut v, &mut w, &mut t, &mut s);

        assert_eq!(removed, 1);
        assert_eq!([u[1], v[1], w[1], t[1], s[1]], [0.0, 0.20, 0.0, 18.0, 34.5]);
        assert_eq!(u[0], 0.25);
        assert_eq!(v[2], 0.05);
    }
}

#[cfg(test)]
mod surface_flow_regime_tests {
    use super::{regime_label, summarize_surface_flow};

    #[test]
    fn westward_southern_band_and_northward_jet_are_summarized() {
        let (nx, ny) = (3, 4);
        let latitude = vec![34.0, 34.4, 34.8, 35.2];
        let longitude = vec![138.0, 138.5, 139.0];
        let mut u = vec![0.0_f32; nx * ny];
        let mut v = vec![0.0_f32; nx * ny];
        for x in 0..nx {
            u[x] = -0.3;
            v[x] = 0.1;
        }
        u[3 * nx + 2] = 0.05;
        v[3 * nx + 2] = 1.0;

        let summary = summarize_surface_flow(&u, &v, nx, ny, &latitude, &longitude).unwrap();

        assert_eq!(summary.active_cells, 3);
        assert!((summary.mean_u + 0.3).abs() < 1.0e-6);
        assert!((summary.max_speed - 1.0_f64.hypot(0.05)).abs() < 1.0e-6);
        assert_eq!(summary.max_speed_lon, 139.0);
        assert_eq!(summary.max_speed_lat, 35.2);
        assert_eq!(regime_label(summary.mean_u), "西向き卓越（大蛇行期の還流と整合）");
    }

    #[test]
    fn masked_zero_cells_do_not_dilute_the_mean() {
        let u = vec![-0.4_f32, 0.0, 0.2, 0.0];
        let v = vec![0.0_f32, 0.0, 0.1, 0.0];
        let summary = summarize_surface_flow(&u, &v, 2, 2, &[34.0, 35.0], &[138.0, 139.0]).unwrap();
        assert_eq!(summary.active_cells, 1);
        assert!((summary.mean_u + 0.4).abs() < 1.0e-6);
    }

    #[test]
    fn mismatched_axes_return_none() {
        assert!(summarize_surface_flow(&[], &[], 0, 0, &[], &[]).is_none());
        assert!(summarize_surface_flow(&[0.0; 4], &[0.0; 4], 2, 2, &[34.0], &[138.0, 139.0]).is_none());
    }
}
