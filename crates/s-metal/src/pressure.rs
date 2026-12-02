//! GPU variable-density pressure projection.
use crate::{GpuField3D, MetalBuffer, MetalContext};
use metal::MTLSize;

pub struct PressureSolver {
    pipeline: metal::ComputePipelineState,
    line_pipeline: metal::ComputePipelineState,
}
impl PressureSolver {
    pub fn new(context: &MetalContext) -> Self {
        let library = context.load_library(include_str!("../shaders/pressure.metal"));
        let function = library.get_function("pressure_jacobi", None).expect("pressure kernel not found");
        let pipeline = context.device().new_compute_pipeline_state_with_function(&function)
            .expect("failed to create pressure pipeline");
        let line_library = context.load_library(include_str!("../shaders/pressure_line.metal"));
        let line_function = line_library.get_function("pressure_line", None).expect("pressure line kernel not found");
        let line_pipeline = context.device().new_compute_pipeline_state_with_function(&line_function)
            .expect("failed to create pressure line pipeline");
        Self { pipeline, line_pipeline }
    }

    /// Variable-density projection using vertical line relaxation (Thomas sweep
    /// per water column). This converges far faster than point Jacobi on the
    /// strongly anisotropic ocean grid (dz << dx,dy), reducing the residual
    /// divergence of the projected velocity by one to two orders of magnitude
    /// for the same work. `sweeps` line sweeps are encoded into one command
    /// buffer (one encoder per sweep, serialized by Metal) to avoid per-sweep
    /// CPU/GPU waits. The operator, face weights, gauge and Neumann boundaries
    /// are identical to the point-Jacobi kernel.
    pub fn solve_line_masked(
        &self, context: &MetalContext, divergence: &GpuField3D,
        dt: f32, density: &[f32], land_mask: &[f32], sweeps: usize,
    ) -> GpuField3D {
        assert!(dt.is_finite() && dt > 0.0, "dt must be positive and finite");
        assert_eq!(density.len(), divergence.len(), "density and divergence sizes must match");
        assert_eq!(land_mask.len(), divergence.len(), "land mask and divergence sizes must match");
        let grid = divergence.grid();
        let mut pressure = GpuField3D::empty(context, grid);
        let mut next = GpuField3D::empty(context, grid);
        let dp_scratch = GpuField3D::empty(context, grid);
        let rp_scratch = GpuField3D::empty(context, grid);
        let grid_buffer = MetalBuffer::from_struct(context, &grid);
        let dt_buffer = MetalBuffer::from_f32(context.device(), &[dt]);
        let density_buffer = MetalBuffer::from_f32(context.device(), density);
        let mask_buffer = MetalBuffer::from_f32(context.device(), land_mask);
        let gauge_index = land_mask.iter().position(|value| *value <= 0.5).unwrap_or(0) as u32;
        let gauge_buffer = MetalBuffer::from_struct(context, &gauge_index);
        let threads = MTLSize { width: 8, height: 8, depth: 1 };
        let groups = MTLSize {
            width: ((grid.nx() + 7) / 8) as u64,
            height: ((grid.ny() + 7) / 8) as u64,
            depth: 1,
        };
        let command_buffer = context.command_queue().new_command_buffer();
        for _ in 0..sweeps.max(1) {
            let encoder = command_buffer.new_compute_command_encoder();
            encoder.set_compute_pipeline_state(&self.line_pipeline);
            encoder.set_buffer(0, Some(pressure.buffer()), 0);
            encoder.set_buffer(1, Some(divergence.buffer()), 0);
            encoder.set_buffer(2, Some(next.buffer()), 0);
            encoder.set_buffer(3, Some(dp_scratch.buffer()), 0);
            encoder.set_buffer(4, Some(rp_scratch.buffer()), 0);
            encoder.set_buffer(5, Some(grid_buffer.buffer()), 0);
            encoder.set_buffer(6, Some(dt_buffer.buffer()), 0);
            encoder.set_buffer(7, Some(density_buffer.buffer()), 0);
            encoder.set_buffer(8, Some(mask_buffer.buffer()), 0);
            encoder.set_buffer(9, Some(gauge_buffer.buffer()), 0);
            encoder.dispatch_thread_groups(groups, threads);
            encoder.end_encoding();
            std::mem::swap(&mut pressure, &mut next);
        }
        context.submit(&command_buffer);
        pressure
    }

    /// Compatibility wrapper for examples using a constant density.
    pub fn solve(&self, context: &MetalContext, divergence: &GpuField3D,
        dt: f32, rho: f32, iterations: usize) -> GpuField3D {
        assert!(rho.is_finite() && rho > 0.0, "rho must be positive and finite");
        self.solve_variable_density(context, divergence, dt, &vec![rho; divergence.len()], iterations)
    }

    /// Variable-density solve without land cells.
    pub fn solve_variable_density(&self, context: &MetalContext, divergence: &GpuField3D,
        dt: f32, density: &[f32], iterations: usize) -> GpuField3D {
        self.solve_variable_density_masked(context, divergence, dt, density,
            &vec![0.0; divergence.len()], iterations)
    }

    /// Solve div((1/rho) grad(p)) = div(u*)/dt using variable density and a land mask.
    /// All Jacobi passes are encoded into one command buffer to avoid per-iteration CPU/GPU waits.
    pub fn solve_variable_density_masked(
        &self, context: &MetalContext, divergence: &GpuField3D,
        dt: f32, density: &[f32], land_mask: &[f32], iterations: usize,
    ) -> GpuField3D {
        assert!(dt.is_finite() && dt > 0.0, "dt must be positive and finite");
        assert_eq!(density.len(), divergence.len(), "density and divergence sizes must match");
        assert_eq!(land_mask.len(), divergence.len(), "land mask and divergence sizes must match");
        let grid = divergence.grid();
        let mut pressure = GpuField3D::empty(context, grid);
        let mut next = GpuField3D::empty(context, grid);
        let grid_buffer = MetalBuffer::from_struct(context, &grid);
        let dt_buffer = MetalBuffer::from_f32(context.device(), &[dt]);
        let density_buffer = MetalBuffer::from_f32(context.device(), density);
        let mask_buffer = MetalBuffer::from_f32(context.device(), land_mask);
        let gauge_index = land_mask.iter().position(|value| *value <= 0.5).unwrap_or(0) as u32;
        let gauge_buffer = MetalBuffer::from_struct(context, &gauge_index);
        let threads = MTLSize { width: 8, height: 8, depth: 8 };
        let groups = MTLSize {
            width: ((grid.nx()+7)/8) as u64,
            height: ((grid.ny()+7)/8) as u64,
            depth: ((grid.nz()+7)/8) as u64,
        };
        let command_buffer = context.command_queue().new_command_buffer();
        for _ in 0..iterations {
            let encoder = command_buffer.new_compute_command_encoder();
            encoder.set_compute_pipeline_state(&self.pipeline);
            encoder.set_buffer(0, Some(pressure.buffer()), 0);
            encoder.set_buffer(1, Some(divergence.buffer()), 0);
            encoder.set_buffer(2, Some(next.buffer()), 0);
            encoder.set_buffer(3, Some(grid_buffer.buffer()), 0);
            encoder.set_buffer(4, Some(dt_buffer.buffer()), 0);
            encoder.set_buffer(5, Some(density_buffer.buffer()), 0);
            encoder.set_buffer(6, Some(mask_buffer.buffer()), 0);
            encoder.set_buffer(7, Some(gauge_buffer.buffer()), 0);
            encoder.dispatch_thread_groups(groups, threads);
            encoder.end_encoding();
            std::mem::swap(&mut pressure, &mut next);
        }
        context.submit(&command_buffer);
        pressure
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GpuField3D, GridInfo, MetalContext};

    /// Relative Poisson residual ||div/dt - L(p)|| / ||div/dt|| over wet interior.
    fn relative_residual(p: &[f32], div: &[f32], rho: &[f32], mask: &[f32],
        nx: usize, ny: usize, nz: usize, dx: f32, dy: f32, dz: f32, dt: f32) -> f64 {
        let plane = nx * ny;
        let idx = |x: usize, y: usize, z: usize| z * plane + y * nx + x;
        let face = |i: usize, j: usize, h2: f32| 2.0 / (rho[i].max(900.0) + rho[j].max(900.0)) * h2;
        let wet = |i: usize| mask[i] <= 0.5;
        let (ax, ay, az) = (1.0 / (dx * dx), 1.0 / (dy * dy), 1.0 / (dz * dz));
        let mut rs = 0.0_f64; let mut bs = 0.0_f64; let mut c = 0;
        for z in 1..nz - 1 { for y in 1..ny - 1 { for x in 1..nx - 1 {
            let i = idx(x, y, z); if !wet(i) { continue; }
            let pi = p[i]; let mut lp = 0.0_f32;
            if x > 0 && wet(idx(x-1,y,z)) { lp += face(i, idx(x-1,y,z), ax) * (p[idx(x-1,y,z)] - pi); }
            if x+1 < nx && wet(idx(x+1,y,z)) { lp += face(i, idx(x+1,y,z), ax) * (p[idx(x+1,y,z)] - pi); }
            if y > 0 && wet(idx(x,y-1,z)) { lp += face(i, idx(x,y-1,z), ay) * (p[idx(x,y-1,z)] - pi); }
            if y+1 < ny && wet(idx(x,y+1,z)) { lp += face(i, idx(x,y+1,z), ay) * (p[idx(x,y+1,z)] - pi); }
            if z > 0 && wet(idx(x,y,z-1)) { lp += face(i, idx(x,y,z-1), az) * (p[idx(x,y,z-1)] - pi); }
            if z+1 < nz && wet(idx(x,y,z+1)) { lp += face(i, idx(x,y,z+1), az) * (p[idx(x,y,z+1)] - pi); }
            let r = (div[i] / dt - lp) as f64; let b = (div[i] / dt) as f64;
            rs += r * r; bs += b * b; c += 1;
        }}}
        if c == 0 { return 0.0; }
        let rr = (rs / c as f64).sqrt(); let br = (bs / c as f64).sqrt();
        if br > 1e-30 { rr / br } else { 0.0 }
    }

    /// On the real anisotropic Suruga grid the line-relaxation kernel must leave
    /// a far smaller Poisson residual than the legacy 80-iteration point Jacobi.
    /// Skipped automatically on machines without a Metal device.
    #[test]
    fn gpu_line_relaxation_beats_jacobi_on_anisotropic_grid() {
        if metal::Device::system_default().is_none() { return; }
        let (nx, ny, nz) = (24_usize, 35, 16);
        let (dx, dy, dz) = (7500.0_f32, 4580.0, 250.0);
        let dt = 0.01_f32;
        let grid = GridInfo::new(nx as u32, ny as u32, nz as u32, dx, dy, dz);
        let n = nx * ny * nz; let plane = nx * ny;
        let rho = vec![1025.0_f32; n]; let mask = vec![0.0_f32; n];
        let mut div = vec![0.0_f32; n];
        for z in 1..nz-1 { for y in 1..ny-1 { for x in 1..nx-1 {
            let i = z*plane + y*nx + x;
            div[i] = (x as f32*0.7).sin()*(y as f32*0.5).cos()*1.0e-4 + (z as f32*0.9).sin()*2.0e-5;
        }}}
        let context = MetalContext::new();
        let solver = PressureSolver::new(&context);
        let divergence = GpuField3D::from_f32(&context, &div, grid);
        let p_jacobi = solver.solve_variable_density_masked(&context, &divergence, dt, &rho, &mask, 80).download(&context);
        let p_line = solver.solve_line_masked(&context, &divergence, dt, &rho, &mask, 96).download(&context);
        let res_j = relative_residual(&p_jacobi, &div, &rho, &mask, nx, ny, nz, dx, dy, dz, dt);
        let res_l = relative_residual(&p_line, &div, &rho, &mask, nx, ny, nz, dx, dy, dz, dt);
        assert!(res_l < 0.05, "GPU line residual too large: {res_l}");
        assert!(res_l < res_j * 0.25, "GPU line ({res_l:.4}) should beat Jacobi ({res_j:.4}) by >4x");
    }
}
