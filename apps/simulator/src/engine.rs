use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use s_field::OceanField;
use s_metal::{GpuOceanState, MetalContext, OceanSolver};
use s_sof::restart::{RestartReader, RestartWriter};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use crate::{
    config::Config,
    dataset::{DatasetBundle, TerrainData, write_result_package},
};

/// Representative along-estuary length [m] used to turn the subgrid estuary
/// volume into an unresolved channel cross-section (A = V / L). This is a
/// parameterization of the unresolved estuary, not an observation.
const ESTUARY_LENGTH_M: f64 = 2000.0;

/// Precomputed river source cells used to inject volume, freshwater, and heat
/// into the ocean field each timestep. Each river is expanded horizontally by
/// `spread_cells` and vertically by `depth_layers` top layers. Only cells that
/// are wet and within the grid are kept.
#[derive(Clone, Debug)]
struct RiverCell {
    /// 1D index in the [z][y][x] layout.
    index: usize,
    /// Cell volume [m^3]. Guards against degenerate cells.
    volume_m3: f64,
    /// Horizontal distance [m] from the river mouth. Used to taper the
    /// outflow velocity so it weakens smoothly away from the mouth.
    distance_m: f64,
    /// Unit outflow direction (east, north): seaward at the mouth column,
    /// radial away from the mouth for spread cells.
    dir_u: f64,
    dir_v: f64,
}

#[derive(Clone, Debug)]
struct PreparedRiver {
    id: String,
    cells: Vec<RiverCell>,
    flow_m3_s: f64,
    temperature_c: f64,
    salinity_psu: f64,
    /// Subgrid estuary volume [m^3] that the river flushes. Sets the tracer
    /// and momentum exchange fraction f = Q*dt / estuary_volume.
    estuary_volume_m3: f64,
    /// Optional observed time series overriding the fixed flow/temperature.
    series: Option<crate::river_series::RiverSeries>,
}

/// Dimensionless estuary exchange fraction for one timestep, clamped to a
/// stable maximum. Linear in dt (dt-consistent) until the 0.25 safety cap.
fn exchange_fraction(per_cell_flow: f64, dt: f32, estuary_volume_m3: f64) -> f64 {
    ((per_cell_flow * dt as f64) / estuary_volume_m3.max(1.0)).clamp(0.0, 0.25)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CheckpointMetadata {
    format: String,
    run_name: String,
    step: u64,
    simulation_time_seconds: f64,
    dt_seconds: f32,
    created_unix_seconds: u64,
    state_file: String,
}

pub struct SimulationEngine {
    config: Config,
    context: Option<Arc<MetalContext>>,
    solver: Option<OceanSolver>,
    state: Option<GpuOceanState>,
    cpu_solver: Option<s_cpu::CpuOceanSolver>,
    initial_field: OceanField,
    field: OceanField,
    terrain: TerrainData,
    depths: Vec<f32>,
    /// Per-depth-layer depths and per-cell seabed elevation for scalar transport.
    /// Terrain and model coordinates are fixed for a run, so the expensive
    /// terrain nearest-neighbour lookup is done once here instead of per cell
    /// per step (which previously dominated the CPU scalar-transport cost).
    scalar_depths: Vec<f32>,
    scalar_seabed: Vec<f32>,
    rivers: Vec<PreparedRiver>,
    /// Epoch seconds of the HYCOM snapshot; river time series are evaluated at
    /// this base time plus the elapsed simulation time.
    river_base_time: f64,
    step: u64,
    time_seconds: f64,
    finished: bool,
    max_steps: u64,
}

impl SimulationEngine {
    pub fn new(config: Config, bundle: DatasetBundle) -> Result<Self> {
        println!("[4/7] {}計算エンジンを初期化します", if config.simulation.use_metal { "Metal" } else { "CPU" });
        let initial_field = bundle.field.clone();
        let mut field = bundle.field;
        let temperatures = initial_field.temperature().field().as_slice();
        let salinities = initial_field.salinity().field().as_slice();
        let wet_mask = temperatures.iter().zip(salinities).map(|(t, s)| {
            if *t == 0.0 && *s == 0.0 { 1.0_f32 } else { 0.0_f32 }
        }).collect::<Vec<_>>();
        let latitude = initial_field.coordinates().latitude().to_vec();
        let (context, solver, cpu_solver) = if config.simulation.use_metal {
            let context = Arc::new(MetalContext::new());
            let mut solver = OceanSolver::new_with_initial_boundary(
                context.clone(), config.simulation.kuroshio_inflow, initial_field.velocity(), &latitude, &wet_mask,
                config.simulation.horizontal_viscosity_m2_s,
                config.simulation.vertical_viscosity_m2_s,
                config.simulation.bottom_drag_coefficient,
            );
            solver.set_pressure_sweeps(config.simulation.pressure_max_sweeps);
            (Some(context), Some(solver), None)
        } else {
            let mut solver = s_cpu::CpuOceanSolver::new(
                &initial_field, config.simulation.horizontal_viscosity_m2_s,
                config.simulation.vertical_viscosity_m2_s,
                config.simulation.bottom_drag_coefficient, config.simulation.kuroshio_inflow,
            );
            solver.set_pressure_solver(config.simulation.pressure_max_sweeps, config.simulation.pressure_tolerance);
            (None, None, Some(solver))
        };
        let mut step = 0_u64;
        let mut time_seconds = 0.0_f64;

        if config.output.resume_from_latest {
            if let Some((checkpoint_path, metadata)) = latest_checkpoint(&config.output_root())? {
                ensure!(metadata.run_name == config.name,
                    "チェックポイントの実行名 ({}) と現在の設定 ({}) が異なります", metadata.run_name, config.name);
                ensure!(metadata.simulation_time_seconds.is_finite() && metadata.simulation_time_seconds >= 0.0,
                    "チェックポイントのシミュレーション時刻が不正です");
                ensure!(
                    (metadata.dt_seconds - config.simulation.dt_seconds).abs() < f32::EPSILON,
                    "チェックポイントの時間刻み ({}) と現在の設定 ({}) が異なります",
                    metadata.dt_seconds,
                    config.simulation.dt_seconds
                );
                field = RestartReader::read(checkpoint_path.join(&metadata.state_file))
                    .with_context(|| format!("チェックポイントを読み込めません: {}", checkpoint_path.display()))?;
                step = metadata.step;
                time_seconds = metadata.simulation_time_seconds;
                println!(
                    "checkpoint resumed: {} (step={}, t={:.3}s)",
                    checkpoint_path.display(), step, time_seconds
                );
            } else {
                println!("resume_from_latest=true ですが、再開可能なチェックポイントがありません。初期状態から開始します。");
            }
        }

        let (scalar_depths, scalar_seabed) = build_scalar_seabed(&field, &bundle.terrain);
        let mut rivers = prepare_rivers(&config.simulation.rivers, &field, &scalar_depths, &scalar_seabed);
        let river_base_time = config.input.netcdf.as_ref()
            .and_then(|n| n.hycom_time.as_deref())
            .and_then(crate::river_series::parse_iso8601_to_epoch)
            .unwrap_or(0.0);
        for river in &mut rivers {
            let Some(cfg) = config.simulation.rivers.iter().find(|r| r.id == river.id) else { continue; };
            let Some(path) = cfg.time_series_file.as_ref() else { continue; };
            let resolved = config.resolve(path);
            match fs::read_to_string(&resolved) {
                Ok(text) => match crate::river_series::RiverSeries::from_csv(&text) {
                    Ok(series) => {
                        println!("[河川] {} : 実観測時系列 {} 点を読み込み ({})",
                            river.id, series.len(), resolved.display());
                        river.series = Some(series);
                    }
                    Err(error) => println!("[河川] {} : 時系列を解析できません {}: {error}。平年値を使用します",
                        river.id, resolved.display()),
                },
                Err(error) => println!("[河川] {} : 時系列ファイルを読めません {}: {error}。平年値を使用します",
                    river.id, resolved.display()),
            }
        }
        if !rivers.is_empty() {
            let total_cells: usize = rivers.iter().map(|r| r.cells.len()).sum();
            println!("[河川] {} river(s), {} cells: {}", rivers.len(), total_cells,
                rivers.iter().map(|r| r.id.as_str()).collect::<Vec<_>>().join(", "));
        }
        let state = match context.as_ref() {
            Some(context) => Some(GpuOceanState::from_ocean(context, &field)),
            None => None,
        };
        let max_steps = (config.simulation.duration_seconds / config.simulation.dt_seconds as f64).ceil() as u64;
        let finished = step >= max_steps;
        let mut engine = Self {
            config,
            context,
            solver,
            state,
            cpu_solver,
            initial_field,
            field,
            terrain: bundle.terrain,
            depths: bundle.depths,
            scalar_depths,
            scalar_seabed,
            rivers,
            river_base_time,
            step,
            time_seconds,
            finished: false,
            max_steps,
        };
        if finished {
            engine.save_final()?;
            engine.finished = true;
            println!("チェックポイントは指定された計算時間を既に完了しています。最終SOFを確認しました。");
        }
        Ok(engine)
    }

    /// High-resolution bathymetry used by the renderer.
    pub fn terrain(&self) -> &TerrainData { &self.terrain }

    /// Latest CPU-side ocean field (velocity is synchronized after each step).
    pub fn field(&self) -> &OceanField { &self.field }

    pub fn is_finished(&self) -> bool { self.finished }

    pub fn step(&self) -> u64 { self.step }

    pub fn time_seconds(&self) -> f64 { self.time_seconds }

    /// Clone a consistent CPU-side state for the time-finder history.
    pub fn snapshot(&mut self) -> OceanField {
        self.sync_cpu_field();
        self.field.clone()
    }

    /// Restore a previously captured state, rebuilding GPU buffers when Metal is active.
    pub fn restore_snapshot(&mut self, field: OceanField, step: u64, time_seconds: f64) {
        self.field = field;
        self.step = step;
        self.time_seconds = time_seconds.max(0.0);
        self.finished = self.step >= self.max_steps;
        self.state = self.context.as_ref().map(|context| GpuOceanState::from_ocean(context, &self.field));
    }

    pub fn advance(&mut self, requested_steps: usize) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        for _ in 0..requested_steps {
            if self.finished { break; }
            let dt = self.config.simulation.dt_seconds;
            let cfl = estimate_advection_cfl(&self.field, dt);
            ensure!(cfl.is_finite(), "CFL数が有限値ではありません: {cfl}");
            // Subcycle the momentum update when needed. This keeps the explicit
            // advection stage below a conservative CFL target without changing model time.
            let substeps = ((cfl / 0.45).ceil() as usize).max(1);
            ensure!(substeps <= 128,
                "時間刻みが大きすぎます (推定CFL={cfl:.3}, 必要サブステップ={substeps})。dt_secondsを小さくしてください");
            let sub_dt = dt / substeps as f32;
            for _ in 0..substeps {
                if self.config.simulation.use_metal {
                    let solver = self.solver.as_ref().expect("Metal backend solver missing");
                    let state = self.state.as_mut().expect("Metal backend state missing");
                    solver.step_with_tracers(
                        state, sub_dt,
                        self.field.temperature().field().as_slice(),
                        self.field.salinity().field().as_slice(),
                    );
                } else {
                    self.cpu_solver.as_ref().expect("CPU backend solver missing")
                        .step(&mut self.field, sub_dt);
                }
            }
            self.step += 1;
            self.time_seconds += dt as f64;

            // One GPU->CPU sync per model timestep; no readback inside CFL subcycling.
            self.sync_cpu_field();
            self.apply_river_sources(dt);
            self.advance_scalars(dt);

            if self.config.output.save_checkpoints
                && self.step % self.config.simulation.steps_per_checkpoint == 0
            {
                self.save_checkpoint()?;
            }

            if self.step >= self.max_steps {
                self.save_final()?;
                self.finished = true;
                println!(
                    "[7/7] シミュレーション終了: step={}, t={:.3}s",
                    self.step, self.time_seconds
                );
            }
        }
        if self.step > 0 && self.step % 1000 == 0 {
            println!(
                "simulation: step={}, t={:.2}/{:.2}s | T={:.3}..{:.3}°C | S={:.3}..{:.3} PSU | divRMS={:.2e} 1/s",
                self.step,
                self.time_seconds,
                self.config.simulation.duration_seconds,
                self.field.temperature().min().unwrap_or(0.0),
                self.field.temperature().max().unwrap_or(0.0),
                self.field.salinity().min().unwrap_or(0.0),
                self.field.salinity().max().unwrap_or(0.0),
                interior_divergence_rms(&self.field),
            );
        }
        Ok(())
    }

    /// Saves the current state when the user closes the rendering window.
    pub fn finish_early(&mut self) -> Result<()> {
        if !self.finished {
            self.sync_cpu_field();
            self.save_final()?;
            self.finished = true;
            println!("シミュレーションを途中終了し、現在状態を保存しました (step={})", self.step);
        }
        Ok(())
    }

    pub fn run_to_completion(&mut self) -> Result<()> {
        while !self.finished {
            self.advance(self.config.simulation.steps_per_frame)?;
        }
        Ok(())
    }

    fn apply_river_sources(&mut self, dt: f32) {
        if self.rivers.is_empty() || dt <= 0.0 { return; }
        let cap = self.config.simulation.river_velocity_cap_m_s as f64;
        let wall_time = self.river_base_time + self.time_seconds;
        let mut changed = false;
        {
            // Split borrow so velocity and both tracers can be updated together.
            let (velocity, temperature, salinity) = self.field.split_tracers_mut();
            let (uf, vf, _wf) = velocity.components_mut();
            let u = uf.as_mut_slice();
            let v = vf.as_mut_slice();
            let t = temperature.field_mut().as_mut_slice();
            let s = salinity.field_mut().as_mut_slice();
            for river in &self.rivers {
                // Observed time series (if present) overrides the fixed normal-year
                // values at the current wall-clock time; NaN falls back to config.
                let (flow, temperature_c) = match &river.series {
                    Some(series) => {
                        let (f, t) = series.sample(wall_time);
                        (if f.is_finite() { f } else { river.flow_m3_s },
                         if t.is_finite() { t } else { river.temperature_c })
                    }
                    None => (river.flow_m3_s, river.temperature_c),
                };
                if river.cells.is_empty() || flow <= 0.0 { continue; }
                let per_cell = flow / river.cells.len() as f64;
                // Subgrid estuary exchange fraction (dt-consistent, capped).
                let f = exchange_fraction(per_cell, dt, river.estuary_volume_m3);
                if f <= 0.0 { continue; }
                // Unresolved channel jet speed = Q / A_channel, A = V_est / L.
                let channel_area = (river.estuary_volume_m3 / ESTUARY_LENGTH_M).max(1.0);
                let jet = per_cell / channel_area;
                for cell in &river.cells {
                    if cell.index >= u.len() || cell.volume_m3 <= 1.0 { continue; }
                    // Tracer mixing toward river values (freshwater, cool).
                    t[cell.index] = (t[cell.index] as f64
                        + f * (temperature_c - t[cell.index] as f64)) as f32;
                    s[cell.index] = (s[cell.index] as f64
                        + f * (river.salinity_psu - s[cell.index] as f64)) as f32;
                    // Momentum: relax toward a seaward/radial jet, tapered with
                    // distance. The per-step change is bounded by the config cap.
                    let taper = (1.0 / (1.0 + cell.distance_m / 4000.0)).max(0.1);
                    let speed = jet * taper;
                    let tu = speed * cell.dir_u;
                    let tv = speed * cell.dir_v;
                    let mut du = f * (tu - u[cell.index] as f64);
                    let mut dv = f * (tv - v[cell.index] as f64);
                    let mag = (du * du + dv * dv).sqrt();
                    if cap > 0.0 && mag > cap { let k = cap / mag; du *= k; dv *= k; }
                    u[cell.index] = (u[cell.index] as f64 + du) as f32;
                    v[cell.index] = (v[cell.index] as f64 + dv) as f32;
                    changed = true;
                }
            }
        }
        // Persist the river momentum into the GPU state so the next solver step
        // (and its pressure projection) sees it. Without this, sync_cpu_field
        // would overwrite the CPU-only change on the following step. The fresh
        // salinity anomaly then drives plume rise through the buoyancy operator;
        // no artificial vertical velocity is injected.
        if changed {
            if let (Some(state), Some(context)) = (self.state.as_ref(), self.context.as_ref()) {
                let vel = self.field.velocity();
                state.velocity.u.upload(context, vel.u().time_slice(0).unwrap_or(&[]));
                state.velocity.v.upload(context, vel.v().time_slice(0).unwrap_or(&[]));
            }
        }
    }

    fn advance_scalars(&mut self, dt: f32) {
        let velocity = self.field.velocity();
        let u = velocity.u().time_slice(0).unwrap_or(&[]).to_vec();
        let v = velocity.v().time_slice(0).unwrap_or(&[]).to_vec();
        let w = velocity.w().time_slice(0).unwrap_or(&[]).to_vec();
        let grid = self.field.velocity().grid();
        let shape = grid.size(); // [time, depth, latitude, longitude]
        let nx = shape[3];
        let ny = shape[2];
        let nz = shape[1];
        let spacing = grid.spacing();
        let dx = spacing[3].max(1.0e-3);
        let dy = spacing[2].max(1.0e-3);
        let dz = spacing[1].max(1.0e-3);
        let diffusivity = self.config.simulation.scalar_diffusivity_m2_s;
        let temp = self.field.temperature().field().as_slice().to_vec();
        let salt = self.field.salinity().field().as_slice().to_vec();
        let next_temp = transport_scalar(&temp, &u, &v, &w, nx, ny, nz, dx, dy, dz, dt, diffusivity, &self.scalar_depths, &self.scalar_seabed);
        let next_salt = transport_scalar(&salt, &u, &v, &w, nx, ny, nz, dx, dy, dz, dt, diffusivity, &self.scalar_depths, &self.scalar_seabed);
        self.field.temperature_mut().field_mut().as_mut_slice().copy_from_slice(&next_temp);
        self.field.salinity_mut().field_mut().as_mut_slice().copy_from_slice(&next_salt);
    }

    fn save_checkpoint(&mut self) -> Result<()> {
        self.sync_cpu_field();
        let root = self.config.output_root().join("checkpoints");
        fs::create_dir_all(&root)?;
        let name = format!("step_{:012}", self.step);
        let staging = root.join(format!("{}.tmp", name));
        let destination = root.join(&name);
        if staging.exists() { fs::remove_dir_all(&staging)?; }
        fs::create_dir_all(&staging)?;
        let state_file = "restart.snc";
        RestartWriter::write(staging.join(state_file), &self.field)
            .context("チェックポイント状態を書き込めません")?;
        let metadata = CheckpointMetadata {
            format: "SOS-CHECKPOINT-1".to_string(),
            run_name: self.config.name.clone(),
            step: self.step,
            simulation_time_seconds: self.time_seconds,
            dt_seconds: self.config.simulation.dt_seconds,
            created_unix_seconds: SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs(),
            state_file: state_file.to_string(),
        };
        write_json_atomic(&staging.join("metadata.json"), &metadata)?;
        replace_directory(&staging, &destination)?;
        println!("checkpoint saved: {}", destination.display());
        Ok(())
    }

    fn save_final(&mut self) -> Result<()> {
        self.sync_cpu_field();
        if !self.config.output.save_final { return Ok(()); }
        let output = self.config.output_root().join("final.sof");
        if let Some(parent) = output.parent() { fs::create_dir_all(parent)?; }
        write_result_package(
            &output, &self.config.name, &self.initial_field, &self.field,
            &self.terrain, &self.depths, self.config.grid.depth_interval_m,
        ).context("最終SOFを書き込めません")?;
        println!("final SOF saved: {}", output.display());
        Ok(())
    }

    fn sync_cpu_field(&mut self) {
        let (Some(state), Some(context)) = (self.state.as_ref(), self.context.as_ref()) else {
            // CPU backend updates the OceanField in place.
            return;
        };
        let snapshot = state.velocity.snapshot(context);
        self.field.velocity_mut().u_mut().replace(snapshot.u);
        self.field.velocity_mut().v_mut().replace(snapshot.v);
        self.field.velocity_mut().w_mut().replace(snapshot.w);
    }
}

/// RMS of the interior divergence of the current velocity field (1/s).
///
/// A smaller value means the pressure projection left the flow more nearly
/// incompressible. This is a read-only accuracy diagnostic; it does not modify
/// the field. Land cells (T=S=0) are skipped, matching the solver's divergence
/// operator.
fn interior_divergence_rms(field: &OceanField) -> f64 {
    let velocity = field.velocity();
    let shape = velocity.shape();
    let (nz, ny, nx) = (shape[0], shape[1], shape[2]);
    if nx < 3 || ny < 3 || nz < 3 { return 0.0; }
    let spacing = velocity.spacing();
    let dx = spacing[3].abs().max(1.0e-6) as f64;
    let dy = spacing[2].abs().max(1.0e-6) as f64;
    let dz = spacing[1].abs().max(1.0e-6) as f64;
    let u = velocity.u().time_slice(0).unwrap_or(&[]);
    let v = velocity.v().time_slice(0).unwrap_or(&[]);
    let w = velocity.w().time_slice(0).unwrap_or(&[]);
    let t = field.temperature().field().as_slice();
    let s = field.salinity().field().as_slice();
    let plane = nx * ny;
    let mut sum = 0.0_f64;
    let mut count = 0_usize;
    for z in 1..nz - 1 { for y in 1..ny - 1 { for x in 1..nx - 1 {
        let i = z * plane + y * nx + x;
        if i >= u.len() || i >= t.len() { continue; }
        if t[i] == 0.0 && s[i] == 0.0 { continue; }
        let d = (u[i] as f64 - u[i - 1] as f64) / dx
            + (v[i] as f64 - v[i - nx] as f64) / dy
            - (w[i] as f64 - w[i - plane] as f64) / dz;
        sum += d * d;
        count += 1;
    }}}
    if count == 0 { 0.0 } else { (sum / count as f64).sqrt() }
}

/// Estimate the advective CFL number on the current model grid.
fn estimate_advection_cfl(field: &OceanField, dt: f32) -> f32 {
    let velocity = field.velocity();
    let spacing = velocity.spacing();
    let dx = spacing[3].abs().max(1.0e-6);
    let dy = spacing[2].abs().max(1.0e-6);
    let dz = spacing[1].abs().max(1.0e-6);
    let u = velocity.u().time_slice(0).unwrap_or(&[]);
    let v = velocity.v().time_slice(0).unwrap_or(&[]);
    let w = velocity.w().time_slice(0).unwrap_or(&[]);
    u.iter().zip(v).zip(w).map(|((u,v),w)| {
        dt * (u.abs()/dx + v.abs()/dy + w.abs()/dz)
    }).fold(0.0_f32, f32::max)
}

/// Second-order TVD-limited scalar transport with SSP-RK2 time integration.
/// This improves numerical accuracy over first-order upwind/Euler while limiting
/// spurious oscillations near sharp fronts. It remains a simplified tracer model.
fn transport_scalar(
    old: &[f32], u: &[f32], v: &[f32], w: &[f32],
    nx: usize, ny: usize, nz: usize,
    dx: f32, dy: f32, dz: f32, dt: f32, diffusivity: f32,
    depths: &[f32], seabed: &[f32],
) -> Vec<f32> {
    if nx < 2 || ny < 2 || nz == 0 || old.is_empty() { return old.to_vec(); }
    let inv_h2 = 1.0/(dx*dx) + 1.0/(dy*dy) + 1.0/(dz*dz);
    let max_rate = u.iter().zip(v).zip(w).map(|((u,v),w)| u.abs()/dx+v.abs()/dy+w.abs()/dz)
        .fold(0.0_f32, f32::max);
    let advective_substeps = ((dt.max(0.0)*max_rate/0.45).ceil() as usize).max(1);
    let diffusive_substeps = if diffusivity > 0.0 {
        ((2.0*diffusivity*dt.max(0.0)*inv_h2/0.40).ceil() as usize).max(1)
    } else { 1 };
    let substeps = advective_substeps.max(diffusive_substeps).min(2048);
    let sub_dt = dt / substeps as f32;
    let stable_diffusivity = if diffusivity > 0.0 {
        diffusivity.min(0.40/(sub_dt.max(1.0e-20)*inv_h2))
    } else { 0.0 };
    let mut current = old.to_vec();
    for _ in 0..substeps {
        let rhs0 = scalar_rhs(&current,u,v,w,nx,ny,nz,dx,dy,dz,sub_dt,stable_diffusivity,depths,seabed);
        let predictor = current.iter().zip(&rhs0).map(|(q,r)| q+sub_dt*r).collect::<Vec<_>>();
        let rhs1 = scalar_rhs(&predictor,u,v,w,nx,ny,nz,dx,dy,dz,sub_dt,stable_diffusivity,depths,seabed);
        current = current.iter().zip(rhs0.iter().zip(&rhs1)).map(|(q,(a,b))| {
            let value=q+0.5*sub_dt*(a+b); if value.is_finite(){value}else{*q}
        }).collect();
    }
    current
}

fn scalar_rhs(
    q: &[f32], u: &[f32], v: &[f32], w: &[f32],
    nx: usize, ny: usize, nz: usize,
    dx: f32, dy: f32, dz: f32, _dt: f32, diffusivity: f32,
    depths: &[f32], seabed: &[f32],
) -> Vec<f32> {
    let plane = nx * ny;
    let mut rhs = vec![0.0_f32; q.len()];
    for z in 0..nz {
        let depth = depths.get(z).copied().unwrap_or(z as f32 * dz);
        for y in 0..ny {
            for x in 0..nx {
                let i = z * plane + y * nx + x;
                let seabed = seabed[i];
                if seabed >= 0.0 || depth > -seabed || !q[i].is_finite() { continue; }

                let xl = if x > 0 { i - 1 } else { i };
                let xr = if x + 1 < nx { i + 1 } else { i };
                let yd = if y > 0 { i - nx } else { i };
                let yu = if y + 1 < ny { i + nx } else { i };
                let zb = if z > 0 { i - plane } else { i };
                let za = if z + 1 < nz { i + plane } else { i };

                // Monotonized central slopes: second-order in smooth regions,
                // reduced to first order near extrema to suppress overshoot.
                let sx = if x > 0 && x + 1 < nx {
                    minmod((q[i] - q[xl]) / dx, (q[xr] - q[i]) / dx)
                } else { 0.0 };
                let sy = if y > 0 && y + 1 < ny {
                    minmod((q[i] - q[yd]) / dy, (q[yu] - q[i]) / dy)
                } else { 0.0 };
                let sz = if z > 0 && z + 1 < nz {
                    minmod((q[i] - q[zb]) / dz, (q[za] - q[i]) / dz)
                } else { 0.0 };

                let ux = u.get(i).copied().unwrap_or(0.0);
                let vy = v.get(i).copied().unwrap_or(0.0);
                // Positive w is upward in the renderer; depth coordinates increase downward.
                let wz = -w.get(i).copied().unwrap_or(0.0);
                let laplacian = (q[xl] - 2.0 * q[i] + q[xr]) / (dx * dx)
                    + (q[yd] - 2.0 * q[i] + q[yu]) / (dy * dy)
                    + (q[zb] - 2.0 * q[i] + q[za]) / (dz * dz);
                rhs[i] = -(ux * sx + vy * sy + wz * sz) + diffusivity * laplacian;
                if !rhs[i].is_finite() { rhs[i] = 0.0; }
            }
        }
    }
    rhs
}

#[inline]
fn minmod(a: f32, b: f32) -> f32 {
    if a * b <= 0.0 { 0.0 } else if a.abs() < b.abs() { a } else { b }
}

fn latest_checkpoint(root: &Path) -> Result<Option<(PathBuf, CheckpointMetadata)>> {
    let checkpoint_root = root.join("checkpoints");
    if !checkpoint_root.is_dir() { return Ok(None); }
    let mut candidates = Vec::new();
    for entry in fs::read_dir(&checkpoint_root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() { continue; }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|v| v.to_str()) else { continue; };
        if name.ends_with(".tmp") || !name.starts_with("step_") { continue; }
        let metadata_path = path.join("metadata.json");
        let Ok(bytes) = fs::read(&metadata_path) else { continue; };
        let Ok(metadata) = serde_json::from_slice::<CheckpointMetadata>(&bytes) else { continue; };
        if metadata.format != "SOS-CHECKPOINT-1" || !path.join(&metadata.state_file).is_file() { continue; }
        candidates.push((metadata.step, path, metadata));
    }
    candidates.sort_by_key(|v| v.0);
    Ok(candidates.pop().map(|(_, path, metadata)| (path, metadata)))
}

fn replace_directory(staging: &Path, destination: &Path) -> Result<()> {
    let backup = destination.with_extension("previous");
    if backup.exists() { fs::remove_dir_all(&backup)?; }
    if destination.exists() { fs::rename(destination, &backup).with_context(|| format!("既存出力を退避できません: {}", destination.display()))?; }
    if let Err(error) = fs::rename(staging, destination) {
        if backup.exists() && !destination.exists() { let _ = fs::rename(&backup, destination); }
        return Err(error).with_context(|| format!("出力ディレクトリを確定できません: {}", destination.display()));
    }
    if backup.exists() { fs::remove_dir_all(backup)?; }
    Ok(())
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    let staging = path.with_extension("json.tmp");
    fs::write(&staging, serde_json::to_vec_pretty(value)?)?;
    fs::rename(&staging, path).with_context(|| format!("JSONを確定できません: {}", path.display()))?;
    Ok(())
}

/// Precompute the ocean cells that each configured river injects into. Only
/// wet cells that actually lie in the model grid are kept. `spread_cells`
/// expands the injection horizontally; `depth_layers` expands it vertically
/// from the surface down. If the configured mouth falls on a masked (land)
/// HYCOM column — common at this coarse resolution — the mouth is relocated
/// to the nearest wet column within a small search radius.
fn prepare_rivers(
    rivers: &[crate::config::RiverConfig],
    field: &OceanField,
    depths: &[f32],
    seabed: &[f32],
) -> Vec<PreparedRiver> {
    let shape = field.velocity().grid().size();
    let nx = shape[3]; let ny = shape[2]; let nz = shape[1];
    if nx == 0 || ny == 0 || nz == 0 { return Vec::new(); }
    let coords = field.coordinates();
    let lon = coords.longitude();
    let lat = coords.latitude();
    let t = field.temperature().field().as_slice();
    let s = field.salinity().field().as_slice();
    let plane = nx * ny;
    let mean_lat = lat.iter().copied().sum::<f64>() / lat.len().max(1) as f64;
    let cos_lat = mean_lat.to_radians().cos().abs().max(1.0e-6);
    let m_per_deg_lon = 111_320.0 * cos_lat;
    let m_per_deg_lat = 110_540.0;
    let step_lon = mean_step(lon).abs().max(1.0e-3);
    let step_lat = mean_step(lat).abs().max(1.0e-3);
    let dx = m_per_deg_lon * step_lon;
    let dy = m_per_deg_lat * step_lat;
    let mut out = Vec::with_capacity(rivers.len());
    for river in rivers {
        if !river.enabled { continue; }
        let x0 = nearest_axis(lon, river.longitude).unwrap_or(0);
        let y0 = nearest_axis(lat, river.latitude).unwrap_or(0);
        let Some((mx, my)) = nearest_wet_column(
            x0, y0, nx, ny, t, s, lon, lat,
            river.longitude, river.latitude, m_per_deg_lon, m_per_deg_lat,
        ) else {
            println!("[河川] {} : 近傍に海域セルがないためスキップします", river.id);
            continue;
        };
        let (seaward_u, seaward_v) = seaward_direction(
            mx, my, nx, ny, t, s, seabed, dx, dy,
        );
        let spread = river.spread_cells;
        let layers = river.depth_layers.max(1).min(nz);
        let mut cells = Vec::new();
        for yy in my.saturating_sub(spread)..=my.saturating_add(spread).min(ny - 1) {
            for xx in mx.saturating_sub(spread)..=mx.saturating_add(spread).min(nx - 1) {
                let dlon = lon[xx] - river.longitude;
                let dlat = lat[yy] - river.latitude;
                let dist_m = ((dlon * m_per_deg_lon).powi(2)
                    + (dlat * m_per_deg_lat).powi(2)).sqrt();
                let (dir_u, dir_v) = if xx == mx && yy == my {
                    (seaward_u, seaward_v)
                } else {
                    let ex = dlon * m_per_deg_lon;
                    let nv = dlat * m_per_deg_lat;
                    let len = (ex * ex + nv * nv).sqrt();
                    if len > 1.0 { (ex / len, nv / len) } else { (seaward_u, seaward_v) }
                };
                for z in 0..layers {
                    let i = z * plane + yy * nx + xx;
                    if i >= t.len() { continue; }
                    if t[i] == 0.0 && s[i] == 0.0 { continue; } // land
                    let dz = if z + 1 < nz {
                        (depths[z + 1] as f64 - depths[z] as f64).abs().max(1.0)
                    } else {
                        250.0
                    };
                    let volume_m3 = (dx * dy * dz).max(1.0);
                    cells.push(RiverCell {
                        index: i,
                        volume_m3,
                        distance_m: dist_m,
                        dir_u,
                        dir_v,
                    });
                }
            }
        }
        out.push(PreparedRiver {
            id: river.id.clone(),
            cells,
            flow_m3_s: river.flow_m3_s,
            temperature_c: river.temperature_c,
            salinity_psu: river.salinity_psu,
            estuary_volume_m3: river.estuary_volume_m3.max(1.0),
            series: None,
        });
    }
    out
}

/// Find the nearest wet surface column to a configured river mouth. Returns
/// the mouth column itself when it is already wet; otherwise searches an
/// expanding box (radius 4 cells) and picks the wet column closest to the
/// configured mouth in physical distance.
#[allow(clippy::too_many_arguments)]
fn nearest_wet_column(
    x0: usize, y0: usize, nx: usize, ny: usize,
    t: &[f32], s: &[f32], lon: &[f64], lat: &[f64],
    mouth_lon: f64, mouth_lat: f64, m_per_deg_lon: f64, m_per_deg_lat: f64,
) -> Option<(usize, usize)> {
    let wet = |x: usize, y: usize| {
        let i = y * nx + x;
        i < t.len() && i < s.len() && !(t[i] == 0.0 && s[i] == 0.0)
    };
    if x0 < nx && y0 < ny && wet(x0, y0) { return Some((x0, y0)); }
    let mut best = None;
    let mut best_d = f64::INFINITY;
    let radius = 4_i32;
    for dyi in -radius..=radius {
        for dxi in -radius..=radius {
            let x = x0 as i32 + dxi;
            let y = y0 as i32 + dyi;
            if x < 0 || y < 0 || x >= nx as i32 || y >= ny as i32 { continue; }
            let (x, y) = (x as usize, y as usize);
            if !wet(x, y) { continue; }
            let d = ((lon[x] - mouth_lon) * m_per_deg_lon).powi(2)
                + ((lat[y] - mouth_lat) * m_per_deg_lat).powi(2);
            if d < best_d { best_d = d; best = Some((x, y)); }
        }
    }
    best
}

/// Unit seaward direction at a mouth column, pointing toward deeper water.
/// Uses the local seabed gradient (deeper neighbours weighted more); falls
/// back to the average direction of wet neighbours on flat bottoms, and to
/// (0,0) for an isolated wet cell (tracer-only injection, no jet).
#[allow(clippy::too_many_arguments)]
fn seaward_direction(
    mx: usize, my: usize, nx: usize, ny: usize,
    t: &[f32], s: &[f32], seabed: &[f32], dx: f64, dy: f64,
) -> (f64, f64) {
    let wet = |x: usize, y: usize| {
        let i = y * nx + x;
        i < t.len() && i < s.len() && !(t[i] == 0.0 && s[i] == 0.0)
    };
    let bed = |x: usize, y: usize| seabed.get(y * nx + x).copied().unwrap_or(0.0) as f64;
    let depth0 = -bed(mx, my);
    let acc = |weight_deeper: bool| -> (f64, f64) {
        let (mut du, mut dv) = (0.0, 0.0);
        for dyi in -1_i32..=1 {
            for dxi in -1_i32..=1 {
                if dxi == 0 && dyi == 0 { continue; }
                let x = mx as i32 + dxi;
                let y = my as i32 + dyi;
                if x < 0 || y < 0 || x >= nx as i32 || y >= ny as i32 { continue; }
                let (x, y) = (x as usize, y as usize);
                if !wet(x, y) { continue; }
                let w = if weight_deeper { ((-bed(x, y)) - depth0).max(0.0) } else { 1.0 };
                if w <= 0.0 { continue; }
                let ex = dxi as f64 * dx;
                let nv = dyi as f64 * dy;
                let len = (ex * ex + nv * nv).sqrt().max(1.0e-9);
                du += w * ex / len;
                dv += w * nv / len;
            }
        }
        (du, dv)
    };
    let (du, dv) = acc(true);
    let len = (du * du + dv * dv).sqrt();
    if len > 1.0e-9 { return (du / len, dv / len); }
    let (du, dv) = acc(false);
    let len = (du * du + dv * dv).sqrt();
    if len > 1.0e-9 { (du / len, dv / len) } else { (0.0, 0.0) }
}

fn nearest_axis(axis: &[f64], value: f64) -> Option<usize> {
    if axis.is_empty() { return None; }
    let mut best = 0_usize;
    let mut best_d = f64::INFINITY;
    for (i, &a) in axis.iter().enumerate() {
        let d = (a - value).abs();
        if d < best_d { best_d = d; best = i; }
    }
    Some(best)
}

fn mean_step(axis: &[f64]) -> f64 {
    if axis.len() < 2 { return 0.1; }
    let mut sum = 0.0;
    for pair in axis.windows(2) { sum += (pair[1] - pair[0]).abs(); }
    sum / (axis.len() - 1) as f64
}

fn nearest_index(values: &[f32], value: f32) -> usize {
    values.iter().enumerate()
        .min_by(|(_, a), (_, b)| (**a - value).abs().total_cmp(&(**b - value).abs()))
        .map(|(i, _)| i).unwrap_or(0)
}

/// Precompute the per-cell seabed elevation used by scalar transport.
///
/// The terrain (GEBCO) and model coordinates are fixed for a run, so the
/// nearest-neighbour terrain lookup is performed once per axis here rather
/// than inside the per-cell hot loop on every timestep. Returns the depth
/// axis (one value per layer) and a `[depth][lat][lon]` seabed array.
fn build_scalar_seabed(field: &OceanField, terrain: &TerrainData) -> (Vec<f32>, Vec<f32>) {
    let shape = field.velocity().grid().size();
    let nx = shape[3];
    let ny = shape[2];
    let nz = shape[1];
    let coords = field.coordinates();
    let depths = coords.depth().to_vec();
    let plane = nx * ny;
    let mut seabed = vec![0.0_f32; plane * nz];
    if terrain.width == 0 || terrain.height == 0 || terrain.bathymetry.is_empty() {
        return (depths, seabed);
    }
    let tx_map: Vec<usize> = (0..nx)
        .map(|x| {
            let lon = coords.longitude_at(x).unwrap_or(0.0) as f32;
            nearest_index(&terrain.longitude, lon).min(terrain.width - 1)
        })
        .collect();
    let ty_map: Vec<usize> = (0..ny)
        .map(|y| {
            let lat = coords.latitude_at(y).unwrap_or(0.0) as f32;
            nearest_index(&terrain.latitude, lat).min(terrain.height - 1)
        })
        .collect();
    for z in 0..nz {
        for y in 0..ny {
            let ty = ty_map[y];
            for x in 0..nx {
                let tx = tx_map[x];
                seabed[z * plane + y * nx + x] = terrain.bathymetry[ty * terrain.width + tx];
            }
        }
    }
    (depths, seabed)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_scalar_is_preserved_by_advection() {
        let old = vec![12.5; 8];
        let u = vec![0.2; 8];
        let v = vec![-0.1; 8];
        let w = vec![0.0; 8];
        let depths = vec![0.0_f32, 1.0];
        let seabed = vec![-100.0_f32; 8];
        let result = transport_scalar(
            &old, &u, &v, &w, 2, 2, 2, 1.0, 1.0, 1.0, 0.1, 0.0,
            &depths, &seabed,
        );
        assert!(result.iter().all(|value| (*value - 12.5).abs() < 1.0e-6));
    }

    #[test]
    fn minmod_limits_slopes_and_preserves_smooth_direction() {
        assert_eq!(minmod(2.0, 3.0), 2.0);
        assert_eq!(minmod(-2.0, -3.0), -2.0);
        assert_eq!(minmod(2.0, -3.0), 0.0);
        assert_eq!(minmod(0.0, 3.0), 0.0);
    }

    #[test]
    fn rivers_are_disabled_when_flag_is_false() {
        let rivers = vec![crate::config::RiverConfig {
            id: "test".to_string(), longitude: 138.0, latitude: 34.5,
            flow_m3_s: 50.0, temperature_c: 15.0, salinity_psu: 0.0,
            nitrate_mmol_m3: 80.0, silicate_mmol_m3: 200.0,
            spread_cells: 0, depth_layers: 2, time_series_file: None,
            api_url: None, cache_file: None,
            estuary_volume_m3: 1.0e6, enabled: false, osm_name: None,
        }];
        let out = prepare_rivers(&rivers, &dummy_field(), &dummy_depths(), &dummy_seabed());
        assert!(out.is_empty(), "disabled river must be skipped");
    }

    #[test]
    fn river_cells_are_restricted_to_top_layers() {
        let rivers = vec![crate::config::RiverConfig {
            id: "test".to_string(), longitude: 138.0, latitude: 34.5,
            flow_m3_s: 50.0, temperature_c: 15.0, salinity_psu: 0.0,
            nitrate_mmol_m3: 80.0, silicate_mmol_m3: 200.0,
            spread_cells: 0, depth_layers: 2, time_series_file: None,
            api_url: None, cache_file: None,
            estuary_volume_m3: 1.0e6, enabled: true, osm_name: None,
        }];
        let field = dummy_field();
        let depths = dummy_depths();
        let out = prepare_rivers(&rivers, &field, &depths, &dummy_seabed());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].cells.len(), 2, "depth_layers=2 must yield two surface cells");
        // Both indices must lie in the two shallowest layers.
        let plane = field.velocity().grid().size()[2] * field.velocity().grid().size()[3];
        for cell in &out[0].cells {
            assert!(cell.index < 2 * plane, "river cell must be in the top layers");
            assert!(cell.volume_m3 > 1.0);
        }
    }

    #[test]
    fn exchange_fraction_is_dt_consistent_and_capped() {
        // Small exchange: doubling dt doubles the fraction (dt-consistent).
        let f1 = exchange_fraction(50.0, 0.01, 1.0e6);
        let f2 = exchange_fraction(50.0, 0.02, 1.0e6);
        assert!((f2 - 2.0 * f1).abs() < 1.0e-12, "fraction must be linear in dt");
        assert!(f1 > 0.0 && f1 < 0.25);
        // Huge flow / tiny volume saturates at the 0.25 stability cap.
        assert_eq!(exchange_fraction(1.0e9, 1.0, 1.0), 0.25);
        // Zero or negative dt yields no exchange.
        assert_eq!(exchange_fraction(50.0, 0.0, 1.0e6), 0.0);
    }

    #[test]
    fn mouth_relocates_to_nearest_wet_column() {
        // Make the nearest column to the mouth dry (land) at every layer.
        let mut field = dummy_field();
        let nx = 4; let plane = 16;
        // Mouth (138.0, 34.5) -> nearest column x=2 (lon 138.1), y=2 (lat 34.4).
        let (mx, my) = (2, 2);
        {
            let (velocity, temperature, salinity) = field.split_tracers_mut();
            let _ = velocity;
            let t = temperature.field_mut().as_mut_slice();
            let s = salinity.field_mut().as_mut_slice();
            for z in 0..4 {
                let i = z * plane + my * nx + mx;
                t[i] = 0.0; s[i] = 0.0;
            }
        }
        let rivers = vec![crate::config::RiverConfig {
            id: "test".to_string(), longitude: 138.0, latitude: 34.5,
            flow_m3_s: 50.0, temperature_c: 15.0, salinity_psu: 0.0,
            nitrate_mmol_m3: 80.0, silicate_mmol_m3: 200.0,
            spread_cells: 0, depth_layers: 2, time_series_file: None,
            api_url: None, cache_file: None,
            estuary_volume_m3: 1.0e6, enabled: true, osm_name: None,
        }];
        let out = prepare_rivers(&rivers, &field, &dummy_depths(), &dummy_seabed());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].cells.len(), 2, "relocated mouth must still inject two layers");
        for cell in &out[0].cells {
            let col = cell.index % plane;
            assert_ne!(col, my * nx + mx, "injection must avoid the dry mouth column");
        }
    }

    #[test]
    fn seaward_direction_points_toward_deeper_water() {
        // 3x3 surface, all wet; seabed deepens to the south (larger y index).
        let nx = 3; let ny = 3;
        let t = vec![15.0_f32; 9];
        let s = vec![34.0_f32; 9];
        // bed[y*nx+x]: y=0 shallow (-100), y=1 (-500), y=2 deep (-2000).
        let mut seabed = vec![0.0_f32; 9];
        for y in 0..ny { for x in 0..nx { seabed[y * nx + x] = -100.0 - 900.0 * y as f32; } }
        let (du, dv) = seaward_direction(1, 1, nx, ny, &t, &s, &seabed, 1000.0, 1000.0);
        assert!(dv > 0.9, "seaward must point toward deeper (south) water, got {dv}");
        assert!(du.abs() < 0.2, "no east-west preference on a symmetric slope");
    }

    fn dummy_field() -> OceanField {
        use s_field::{BoundaryField, Coordinates, Field4D, Grid4D, Metadata, OceanField, SalinityField, TemperatureField, VelocityField};
        let (nx, ny, nz) = (4, 4, 4);
        let n = nx * ny * nz;
        let grid = Grid4D::new([1, nz, ny, nx], [1.0, 250.0, 1000.0, 2000.0]);
        let coordinates = Coordinates::new(
            grid.clone(),
            (0..ny).map(|i| 34.0 + i as f64 * 0.2).collect(),
            (0..nx).map(|i| 137.5 + i as f64 * 0.3).collect(),
            (0..nz).map(|i| i as f32 * 250.0).collect(),
            vec![0.0],
        );
        let mut velocity = VelocityField::with_coordinates(grid.clone(), coordinates.clone());
        velocity.u_mut().as_mut_slice().fill(0.0);
        velocity.v_mut().as_mut_slice().fill(0.0);
        velocity.w_mut().as_mut_slice().fill(0.0);
        let temperature = TemperatureField::from_field(Field4D::from_vec(grid.clone(), vec![15.0; n]));
        let salinity = SalinityField::from_field(Field4D::from_vec(grid.clone(), vec![34.0; n]));
        OceanField::new(coordinates, Metadata::default(), velocity, temperature, salinity, BoundaryField::zeros(grid))
    }

    fn dummy_depths() -> Vec<f32> {
        vec![0.0, 250.0, 500.0, 750.0]
    }

    fn dummy_seabed() -> Vec<f32> {
        // Flat deep bottom over the 4x4x4 dummy grid (surface plane used for
        // the seaward gradient). Flat -> falls back to wet-neighbour average.
        vec![-1000.0; 64]
    }

    #[test]
    fn latest_checkpoint_ignores_temporary_directories() {
        let root = std::env::temp_dir().join(format!(
            "sos-checkpoint-test-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos(),
        ));
        let checkpoint_root = root.join("checkpoints");
        fs::create_dir_all(checkpoint_root.join("step_000000000010.tmp")).unwrap();
        assert!(latest_checkpoint(&root).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
