//! CPU reference solver for SOS.
//!
//! This backend mirrors the lightweight collocated-grid scheme used by the Metal
//! backend. It is useful for CPU-only execution and reproducibility tests; it is not
//! a substitute for the missing ROMS architecture (C-grid/free surface/turbulence).
use physics::equation_of_state::density_profile;
use s_field::OceanField;
use std::cell::Cell;

const OMEGA: f64 = 7.292_115_0e-5;
const GRAVITY: f32 = 9.80665;

pub struct CpuOceanSolver {
    land_mask: Vec<f32>,
    coriolis_by_y: Vec<f32>,
    face_u: Vec<f32>,
    face_v: Vec<f32>,
    face_w: Vec<f32>,
    nu_h: f32,
    nu_v: f32,
    bottom_drag: f32,
    pressure_max_sweeps: usize,
    pressure_tolerance: f32,
    last_pressure_residual: Cell<f64>,
    use_source_boundary: bool,
}

impl CpuOceanSolver {
    pub fn new(
        initial: &OceanField,
        horizontal_viscosity_m2_s: f32,
        vertical_viscosity_m2_s: f32,
        bottom_drag_coefficient: f32,
        use_source_boundary: bool,
    ) -> Self {
        let velocity = initial.velocity();
        let [nz, ny, nx] = velocity.shape();
        let temp = initial.temperature().field().as_slice();
        let salt = initial.salinity().field().as_slice();
        let land_mask = temp.iter().zip(salt).map(|(t,s)| if *t == 0.0 && *s == 0.0 {1.0} else {0.0}).collect::<Vec<_>>();
        let coriolis_by_y = initial.coordinates().latitude().iter().map(|lat| {
            (2.0 * OMEGA * lat.to_radians().sin()) as f32
        }).collect::<Vec<_>>();
        let (face_u, face_v, face_w, _dims) = velocity.prescribed_boundary_faces()
            .unwrap_or_else(|| (Vec::new(), Vec::new(), Vec::new(), [nx, ny, nz]));
        Self { land_mask, coriolis_by_y, face_u, face_v, face_w,
            nu_h: horizontal_viscosity_m2_s.max(0.0), nu_v: vertical_viscosity_m2_s.max(0.0),
            bottom_drag: bottom_drag_coefficient.clamp(0.0,0.1),
            pressure_max_sweeps: 96, pressure_tolerance: 1.0e-4,
            last_pressure_residual: Cell::new(0.0),
            use_source_boundary }
    }

    /// Configure the pressure projection: maximum vertical line-relaxation
    /// sweeps and the relative Poisson-residual tolerance for early exit.
    /// Mirrors the Metal backend's line-relaxation solve.
    pub fn set_pressure_solver(&mut self, max_sweeps: usize, tolerance: f32) {
        self.pressure_max_sweeps = max_sweeps.clamp(1, 4096);
        self.pressure_tolerance = if tolerance.is_finite() && tolerance > 0.0 { tolerance } else { 1.0e-4 };
    }

    /// Relative Poisson residual achieved by the most recent pressure projection
    /// (RMS of `div(u*)/dt - L(p)` over wet interior cells, normalized by the RHS
    /// RMS). Smaller means a more nearly divergence-free projected velocity.
    pub fn last_pressure_residual(&self) -> f64 {
        self.last_pressure_residual.get()
    }

    pub fn step(&self, field: &mut OceanField, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 { return; }
        let shape=field.velocity().shape();let (nz,ny,nx)=(shape[0],shape[1],shape[2]);
        let n=nx*ny*nz;let plane=nx*ny;
        if n==0 {return;}
        let spacing=field.velocity().spacing();let dx=spacing[3].abs().max(1.0e-6);let dy=spacing[2].abs().max(1.0e-6);let dz=spacing[1].abs().max(1.0e-6);
        let mut u=field.velocity().u().time_slice(0).unwrap_or(&[]).to_vec();
        let mut v=field.velocity().v().time_slice(0).unwrap_or(&[]).to_vec();
        let mut w=field.velocity().w().time_slice(0).unwrap_or(&[]).to_vec();
        if u.len()!=n||v.len()!=n||w.len()!=n{return;}
        let t=field.temperature().field().as_slice().to_vec();
        let s=field.salinity().field().as_slice().to_vec();
        let (rho,rho_ref)=density_profile(&t,&s,nx,ny,nz,dz);

        // SSP-RK2 for momentum advection.
        let (ru,rv,rw)=advection_rhs(&u,&v,&w,nx,ny,nz,dx,dy,dz,&self.land_mask);
        let mut su=vec![0.0;n];let mut sv=vec![0.0;n];let mut sw=vec![0.0;n];
        for i in 0..n {su[i]=u[i]+dt*ru[i];sv[i]=v[i]+dt*rv[i];sw[i]=w[i]+dt*rw[i];}
        enforce_mask(&mut su,&mut sv,&mut sw,nx,ny,nz,&self.land_mask);
        let (r2u,r2v,r2w)=advection_rhs(&su,&sv,&sw,nx,ny,nz,dx,dy,dz,&self.land_mask);
        for i in 0..n {u[i]=0.5*(u[i]+su[i]+dt*r2u[i]);v[i]=0.5*(v[i]+sv[i]+dt*r2v[i]);w[i]=0.5*(w[i]+sw[i]+dt*r2w[i]);}

        // Exact Coriolis rotation, anisotropic background diffusion, and bottom stress.
        for z in 0..nz {for y in 0..ny {let f=*self.coriolis_by_y.get(y).unwrap_or(&0.0);let angle=f*dt;let c=angle.cos();let sn=angle.sin();for x in 0..nx {
            let i=z*plane+y*nx+x;if self.land_mask.get(i).copied().unwrap_or(0.0)>0.5 {u[i]=0.0;v[i]=0.0;w[i]=0.0;continue;}
            let old_u=u[i];let old_v=v[i];u[i]=c*old_u+sn*old_v;v[i]=c*old_v-sn*old_u;
        }}}
        let old_u=u.clone();let old_v=v.clone();let old_w=w.clone();
        for z in 1..nz.saturating_sub(1) {for y in 1..ny.saturating_sub(1) {for x in 1..nx.saturating_sub(1) {
            let i=z*plane+y*nx+x;if self.land_mask[i]>0.5 {continue;}
            let lap_h= (old_u[i+1]-2.0*old_u[i]+old_u[i-1])/(dx*dx)+(old_u[i+nx]-2.0*old_u[i]+old_u[i-nx])/(dy*dy);
            let lap_v= (old_u[i+plane]-2.0*old_u[i]+old_u[i-plane])/(dz*dz);u[i]+=dt*(self.nu_h*lap_h+self.nu_v*lap_v);
            let lap_h= (old_v[i+1]-2.0*old_v[i]+old_v[i-1])/(dx*dx)+(old_v[i+nx]-2.0*old_v[i]+old_v[i-nx])/(dy*dy);
            let lap_v= (old_v[i+plane]-2.0*old_v[i]+old_v[i-plane])/(dz*dz);v[i]+=dt*(self.nu_h*lap_h+self.nu_v*lap_v);
            let lap_h= (old_w[i+1]-2.0*old_w[i]+old_w[i-1])/(dx*dx)+(old_w[i+nx]-2.0*old_w[i]+old_w[i-nx])/(dy*dy);
            let lap_v= (old_w[i+plane]-2.0*old_w[i]+old_w[i-plane])/(dz*dz);w[i]+=dt*(self.nu_h*lap_h+self.nu_v*lap_v);
        }}}
        for z in 0..nz {for y in 0..ny {for x in 0..nx {let i=z*plane+y*nx+x;if self.land_mask[i]>0.5{continue;}
            let bottom=z+1>=nz || self.land_mask.get(i+plane).copied().unwrap_or(1.0)>0.5;
            if bottom {let speed=(u[i]*u[i]+v[i]*v[i]).sqrt();let scale=1.0/(1.0+self.bottom_drag*speed*dt/dz);u[i]*=scale;v[i]*=scale;}
            let ref_rho=rho_ref.get(z).copied().unwrap_or(1025.0).max(900.0);w[i]+=-GRAVITY*(rho[i]-ref_rho)/ref_rho*dt;
        }}}
        if self.use_source_boundary {apply_lateral_faces(&mut u,&mut v,&mut w,nx,ny,nz,&self.face_u,&self.face_v,&self.face_w);}
        enforce_mask(&mut u,&mut v,&mut w,nx,ny,nz,&self.land_mask);

        // Variable-density pressure projection with vertical line relaxation.
        // The grid is strongly anisotropic (dz << dx,dy); a tridiagonal solve per
        // water column converges far faster than point Jacobi, leaving a much
        // smaller residual divergence in the projected velocity.
        let div=divergence(&u,&v,&w,nx,ny,nz,dx,dy,dz,&self.land_mask);
        let (p,residual)=line_relaxation_pressure(&div,&rho,&self.land_mask,nx,ny,nz,dx,dy,dz,dt,self.pressure_max_sweeps,self.pressure_tolerance);
        self.last_pressure_residual.set(residual);
        let idx=|x:usize,y:usize,z:usize|z*plane+y*nx+x;
        for z in 0..nz {for y in 0..ny {for x in 0..nx {let i=idx(x,y,z);if self.land_mask[i]>0.5{u[i]=0.0;v[i]=0.0;w[i]=0.0;continue;}
            let ri=rho[i].max(900.0);
            if x+1<nx {let j=idx(x+1,y,z);if self.land_mask[j]<=0.5{u[i]-=dt*2.0/(ri+rho[j].max(900.0))*(p[j]-p[i])/dx;}}
            if y+1<ny {let j=idx(x,y+1,z);if self.land_mask[j]<=0.5{v[i]-=dt*2.0/(ri+rho[j].max(900.0))*(p[j]-p[i])/dy;}}
            if z+1<nz {let j=idx(x,y,z+1);if self.land_mask[j]<=0.5{w[i]+=dt*2.0/(ri+rho[j].max(900.0))*(p[j]-p[i])/dz;}}
        }}}
        if self.use_source_boundary {apply_lateral_faces(&mut u,&mut v,&mut w,nx,ny,nz,&self.face_u,&self.face_v,&self.face_w);}
        enforce_mask(&mut u,&mut v,&mut w,nx,ny,nz,&self.land_mask);
        field.velocity_mut().u_mut().replace(u);field.velocity_mut().v_mut().replace(v);field.velocity_mut().w_mut().replace(w);
    }
}

fn enforce_mask(u:&mut[f32],v:&mut[f32],w:&mut[f32],nx:usize,ny:usize,nz:usize,mask:&[f32]){
    let plane=nx*ny;for z in 0..nz{for y in 0..ny{for x in 0..nx{let i=z*plane+y*nx+x;if mask.get(i).copied().unwrap_or(1.0)>0.5{u[i]=0.0;v[i]=0.0;w[i]=0.0;}else if z==0||z+1==nz||mask.get(i+plane).copied().unwrap_or(1.0)>0.5{w[i]=0.0;}}}}
}
/// Restore the four prescribed lateral faces from the combined source-data layout
/// `[west(ny*nz), east(ny*nz), south(nx*nz), north(nx*nz)]`. Preserving the south
/// and west faces keeps the Kuroshio inflow into Suruga Bay alive against the
/// pressure projection; the east face carries the compensating outflow.
fn apply_lateral_faces(u:&mut[f32],v:&mut[f32],w:&mut[f32],nx:usize,ny:usize,nz:usize,fu:&[f32],fv:&[f32],fw:&[f32]){
    let yz=ny*nz;let xz=nx*nz;
    if fu.len()!=2*yz+2*xz||fv.len()!=fu.len()||fw.len()!=fu.len(){return;}
    let plane=nx*ny;
    for z in 0..nz{
        for y in 0..ny{
            let f=z*ny+y;
            let iw=z*plane+y*nx;let ie=iw+nx-1;
            u[iw]=fu[f];v[iw]=fv[f];w[iw]=fw[f];
            u[ie]=fu[yz+f];v[ie]=fv[yz+f];w[ie]=fw[yz+f];
        }
        for x in 0..nx{
            let f=z*nx+x;
            let is=z*plane+x;let inn=z*plane+(ny-1)*nx+x;
            u[is]=fu[2*yz+f];v[is]=fv[2*yz+f];w[is]=fw[2*yz+f];
            u[inn]=fu[2*yz+xz+f];v[inn]=fv[2*yz+xz+f];w[inn]=fw[2*yz+xz+f];
        }
    }
}
fn advection_rhs(u:&[f32],v:&[f32],w:&[f32],nx:usize,ny:usize,nz:usize,dx:f32,dy:f32,dz:f32,mask:&[f32])->(Vec<f32>,Vec<f32>,Vec<f32>){
    let n=u.len();let plane=nx*ny;let mut ru=vec![0.0;n];let mut rv=vec![0.0;n];let mut rw=vec![0.0;n];
    if nx<3||ny<3||nz<3{return(ru,rv,rw)}
    for z in 1..nz-1{for y in 1..ny-1{for x in 1..nx-1{let i=z*plane+y*nx+x;if mask[i]>0.5{continue;}
        let xp=i+1;let xm=i-1;let yp=i+nx;let ym=i-nx;let zp=i+plane;let zm=i-plane;
        let adv=|q:&[f32]|u[i]*(q[xp]-q[xm])/(2.0*dx)+v[i]*(q[yp]-q[ym])/(2.0*dy)-w[i]*(q[zp]-q[zm])/(2.0*dz);
        ru[i]=-adv(u);rv[i]=-adv(v);rw[i]=-adv(w);
    }}}(ru,rv,rw)
}
fn divergence(u:&[f32],v:&[f32],w:&[f32],nx:usize,ny:usize,nz:usize,dx:f32,dy:f32,dz:f32,mask:&[f32])->Vec<f32>{
    let plane=nx*ny;let mut d=vec![0.0;u.len()];if nx<3||ny<3||nz<3{return d}
    for z in 1..nz-1{for y in 1..ny-1{for x in 1..nx-1{let i=z*plane+y*nx+x;if mask[i]>0.5{continue;}d[i]=(u[i]-u[i-1])/dx+(v[i]-v[i-nx])/dy-(w[i]-w[i-plane])/dz;}}}d
}

/// Variable-density pressure projection by vertical line relaxation.
///
/// Each `(x,y)` water column is solved implicitly in `z` with a tridiagonal
/// (Thomas) sweep while the weak horizontal coupling is taken explicitly from
/// the previous sweep (line Jacobi). On the strongly anisotropic ocean grid
/// (`dz << dx,dy`) this converges one to two orders of magnitude faster than
/// point Jacobi. The operator, face weights, gauge and Neumann boundaries match
/// the Metal `pressure_line` kernel and the legacy Jacobi operator exactly.
///
/// Returns the pressure field and the achieved relative Poisson residual
/// `||div(u*)/dt - L(p)||_RMS / ||div(u*)/dt||_RMS` over wet interior cells.
/// Sweeps stop early once that residual falls below `tolerance`.
#[allow(clippy::too_many_arguments)]
fn line_relaxation_pressure(
    div: &[f32], rho: &[f32], mask: &[f32],
    nx: usize, ny: usize, nz: usize, dx: f32, dy: f32, dz: f32, dt: f32,
    max_sweeps: usize, tolerance: f32,
) -> (Vec<f32>, f64) {
    let n = nx * ny * nz;
    let plane = nx * ny;
    let mut p = vec![0.0_f32; n];
    if n == 0 || nx < 3 || ny < 3 || nz < 3 || dt <= 0.0 { return (p, 0.0); }
    let idx = |x: usize, y: usize, z: usize| z * plane + y * nx + x;
    let gauge = mask.iter().position(|m| *m <= 0.5).unwrap_or(0);
    let inv_dx2 = 1.0 / (dx * dx);
    let inv_dy2 = 1.0 / (dy * dy);
    let inv_dz2 = 1.0 / (dz * dz);
    let face = |i: usize, j: usize, inv_h2: f32| 2.0 / (rho[i].max(900.0) + rho[j].max(900.0)) * inv_h2;
    let wet = |i: usize| mask[i] <= 0.5;

    // RHS norm over wet interior cells (where the divergence is defined).
    let mut rhs_sq = 0.0_f64;
    let mut count = 0_usize;
    for z in 1..nz - 1 { for y in 1..ny - 1 { for x in 1..nx - 1 {
        let i = idx(x, y, z);
        if wet(i) { let b = (div[i] / dt) as f64; rhs_sq += b * b; count += 1; }
    }}}
    let rhs_rms = if count > 0 { (rhs_sq / count as f64).sqrt() } else { 0.0 };

    let mut pout = vec![0.0_f32; n];
    let mut dp = vec![0.0_f32; n];
    let mut rp = vec![0.0_f32; n];
    let mut residual_rel = 1.0_f64;
    let tol = tolerance as f64;

    for sweep in 0..max_sweeps.max(1) {
        for y in 0..ny { for x in 0..nx {
            // Forward elimination down the column.
            let mut prev_dp = 0.0_f32;
            let mut prev_rp = 0.0_f32;
            let mut prev_sup = 0.0_f32;
            for z in 0..nz {
                let i = idx(x, y, z);
                let sub;
                let sup;
                let diag;
                let rhs;
                if !wet(i) || i == gauge {
                    sub = 0.0; sup = 0.0; diag = 1.0; rhs = 0.0;
                } else {
                    sub = if z > 0 && wet(idx(x, y, z - 1)) { face(i, idx(x, y, z - 1), inv_dz2) } else { 0.0 };
                    sup = if z + 1 < nz && wet(idx(x, y, z + 1)) { face(i, idx(x, y, z + 1), inv_dz2) } else { 0.0 };
                    let mut d = sub + sup;
                    let mut horiz = 0.0_f32;
                    if x > 0 && wet(idx(x - 1, y, z)) { let a = face(i, idx(x - 1, y, z), inv_dx2); d += a; horiz += a * p[idx(x - 1, y, z)]; }
                    if x + 1 < nx && wet(idx(x + 1, y, z)) { let a = face(i, idx(x + 1, y, z), inv_dx2); d += a; horiz += a * p[idx(x + 1, y, z)]; }
                    if y > 0 && wet(idx(x, y - 1, z)) { let a = face(i, idx(x, y - 1, z), inv_dy2); d += a; horiz += a * p[idx(x, y - 1, z)]; }
                    if y + 1 < ny && wet(idx(x, y + 1, z)) { let a = face(i, idx(x, y + 1, z), inv_dy2); d += a; horiz += a * p[idx(x, y + 1, z)]; }
                    rhs = div[i] / dt - horiz;
                    diag = -d;
                }
                let m = if prev_dp != 0.0 { sub / prev_dp } else { 0.0 };
                dp[i] = diag - m * prev_sup;
                rp[i] = rhs - m * prev_rp;
                prev_dp = dp[i]; prev_rp = rp[i]; prev_sup = sup;
            }
            // Back substitution up the column.
            let mut next_p = 0.0_f32;
            for z in (0..nz).rev() {
                let i = idx(x, y, z);
                let sup = if wet(i) && i != gauge && z + 1 < nz && wet(idx(x, y, z + 1)) { face(i, idx(x, y, z + 1), inv_dz2) } else { 0.0 };
                let val = if dp[i] != 0.0 { (rp[i] - sup * next_p) / dp[i] } else { 0.0 };
                pout[i] = val;
                next_p = val;
            }
        }}
        std::mem::swap(&mut p, &mut pout);

        // Convergence check every 8 sweeps and on the final sweep.
        if (sweep + 1) % 8 == 0 || sweep + 1 == max_sweeps {
            let mut res_sq = 0.0_f64;
            for z in 1..nz - 1 { for y in 1..ny - 1 { for x in 1..nx - 1 {
                let i = idx(x, y, z);
                if !wet(i) { continue; }
                let pi = p[i];
                let mut lp = 0.0_f32;
                if x > 0 && wet(idx(x - 1, y, z)) { lp += face(i, idx(x - 1, y, z), inv_dx2) * (p[idx(x - 1, y, z)] - pi); }
                if x + 1 < nx && wet(idx(x + 1, y, z)) { lp += face(i, idx(x + 1, y, z), inv_dx2) * (p[idx(x + 1, y, z)] - pi); }
                if y > 0 && wet(idx(x, y - 1, z)) { lp += face(i, idx(x, y - 1, z), inv_dy2) * (p[idx(x, y - 1, z)] - pi); }
                if y + 1 < ny && wet(idx(x, y + 1, z)) { lp += face(i, idx(x, y + 1, z), inv_dy2) * (p[idx(x, y + 1, z)] - pi); }
                if z > 0 && wet(idx(x, y, z - 1)) { lp += face(i, idx(x, y, z - 1), inv_dz2) * (p[idx(x, y, z - 1)] - pi); }
                if z + 1 < nz && wet(idx(x, y, z + 1)) { lp += face(i, idx(x, y, z + 1), inv_dz2) * (p[idx(x, y, z + 1)] - pi); }
                let r = (div[i] / dt - lp) as f64;
                res_sq += r * r;
            }}}
            let res_rms = if count > 0 { (res_sq / count as f64).sqrt() } else { 0.0 };
            residual_rel = if rhs_rms > 1.0e-30 { res_rms / rhs_rms } else { 0.0 };
            if residual_rel < tol { break; }
        }
    }
    (p, residual_rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compact point-Jacobi reference returning the relative Poisson residual,
    /// used only to demonstrate the line-relaxation accuracy gain in tests.
    fn jacobi_residual(div: &[f32], rho: &[f32], mask: &[f32], nx: usize, ny: usize, nz: usize,
        dx: f32, dy: f32, dz: f32, dt: f32, iters: usize) -> f64 {
        let plane = nx * ny; let n = nx * ny * nz;
        let idx = |x: usize, y: usize, z: usize| z * plane + y * nx + x;
        let gauge = mask.iter().position(|m| *m <= 0.5).unwrap_or(0);
        let face = |i: usize, j: usize, h2: f32| 2.0 / (rho[i].max(900.0) + rho[j].max(900.0)) * h2;
        let wet = |i: usize| mask[i] <= 0.5;
        let (ax, ay, az) = (1.0 / (dx * dx), 1.0 / (dy * dy), 1.0 / (dz * dz));
        let mut p = vec![0.0_f32; n]; let mut next = vec![0.0_f32; n];
        for _ in 0..iters {
            for z in 0..nz { for y in 0..ny { for x in 0..nx {
                let i = idx(x, y, z);
                if !wet(i) || i == gauge { next[i] = 0.0; continue; }
                let mut ws = 0.0_f32; let mut s = 0.0_f32;
                if x > 0 && wet(idx(x-1,y,z)) { let a = face(i, idx(x-1,y,z), ax); ws += a*p[idx(x-1,y,z)]; s += a; }
                if x+1 < nx && wet(idx(x+1,y,z)) { let a = face(i, idx(x+1,y,z), ax); ws += a*p[idx(x+1,y,z)]; s += a; }
                if y > 0 && wet(idx(x,y-1,z)) { let a = face(i, idx(x,y-1,z), ay); ws += a*p[idx(x,y-1,z)]; s += a; }
                if y+1 < ny && wet(idx(x,y+1,z)) { let a = face(i, idx(x,y+1,z), ay); ws += a*p[idx(x,y+1,z)]; s += a; }
                if z > 0 && wet(idx(x,y,z-1)) { let a = face(i, idx(x,y,z-1), az); ws += a*p[idx(x,y,z-1)]; s += a; }
                if z+1 < nz && wet(idx(x,y,z+1)) { let a = face(i, idx(x,y,z+1), az); ws += a*p[idx(x,y,z+1)]; s += a; }
                next[i] = if s > 0.0 { (ws - div[i]/dt)/s } else { 0.0 };
            }}}
            std::mem::swap(&mut p, &mut next);
        }
        let mut rs = 0.0_f64; let mut bs = 0.0_f64; let mut c = 0;
        for z in 1..nz-1 { for y in 1..ny-1 { for x in 1..nx-1 {
            let i = idx(x,y,z); if !wet(i) { continue; }
            let pi = p[i]; let mut lp = 0.0_f32;
            if x>0 && wet(idx(x-1,y,z)) { lp += face(i,idx(x-1,y,z),ax)*(p[idx(x-1,y,z)]-pi); }
            if x+1<nx && wet(idx(x+1,y,z)) { lp += face(i,idx(x+1,y,z),ax)*(p[idx(x+1,y,z)]-pi); }
            if y>0 && wet(idx(x,y-1,z)) { lp += face(i,idx(x,y-1,z),ay)*(p[idx(x,y-1,z)]-pi); }
            if y+1<ny && wet(idx(x,y+1,z)) { lp += face(i,idx(x,y+1,z),ay)*(p[idx(x,y+1,z)]-pi); }
            if z>0 && wet(idx(x,y,z-1)) { lp += face(i,idx(x,y,z-1),az)*(p[idx(x,y,z-1)]-pi); }
            if z+1<nz && wet(idx(x,y,z+1)) { lp += face(i,idx(x,y,z+1),az)*(p[idx(x,y,z+1)]-pi); }
            let r = (div[i]/dt - lp) as f64; let b = (div[i]/dt) as f64;
            rs += r*r; bs += b*b; c += 1;
        }}}
        if c == 0 { return 0.0; }
        let rr = (rs/c as f64).sqrt(); let br = (bs/c as f64).sqrt();
        if br > 1e-30 { rr/br } else { 0.0 }
    }

    fn manufactured_div(nx: usize, ny: usize, nz: usize) -> Vec<f32> {
        let plane = nx * ny; let mut div = vec![0.0_f32; nx*ny*nz];
        for z in 1..nz-1 { for y in 1..ny-1 { for x in 1..nx-1 {
            let i = z*plane + y*nx + x;
            div[i] = (x as f32*0.7).sin()*(y as f32*0.5).cos()*1.0e-4 + (z as f32*0.9).sin()*2.0e-5;
        }}}
        div
    }

    #[test]
    fn line_relaxation_beats_point_jacobi_on_anisotropic_grid() {
        let (nx, ny, nz) = (24, 35, 16);
        let (dx, dy, dz) = (7500.0_f32, 4580.0, 250.0);
        let dt = 0.01_f32; let n = nx*ny*nz;
        let rho = vec![1025.0_f32; n]; let mask = vec![0.0_f32; n];
        let div = manufactured_div(nx, ny, nz);
        let (_p, res) = line_relaxation_pressure(&div, &rho, &mask, nx, ny, nz, dx, dy, dz, dt, 96, 1.0e-6);
        let res_j = jacobi_residual(&div, &rho, &mask, nx, ny, nz, dx, dy, dz, dt, 80);
        assert!(res < 0.05, "line relaxation residual too large: {res}");
        assert!(res < res_j * 0.25, "line ({res:.4}) should beat 80-Jacobi ({res_j:.4}) by >4x");
    }

    #[test]
    fn line_relaxation_converges_monotonically_with_sweeps() {
        // Line relaxation targets the anisotropic ocean grid; on an isotropic
        // grid the explicit horizontal coupling converges more slowly, so here
        // we verify the residual decreases steadily with more sweeps rather than
        // claiming machine precision.
        let (nx, ny, nz) = (8, 8, 8);
        let dt = 0.01_f32; let n = nx*ny*nz;
        let rho = vec![1025.0_f32; n]; let mask = vec![0.0_f32; n];
        let div = manufactured_div(nx, ny, nz);
        let (_p1, res_few) = line_relaxation_pressure(&div, &rho, &mask, nx, ny, nz, 1000.0, 1000.0, 1000.0, dt, 20, 1.0e-12);
        let (_p2, res_many) = line_relaxation_pressure(&div, &rho, &mask, nx, ny, nz, 1000.0, 1000.0, 1000.0, dt, 400, 1.0e-12);
        assert!(res_many < res_few, "more sweeps must reduce residual: {res_many} vs {res_few}");
        assert!(res_many < 0.05, "400 sweeps should reach a few percent, got {res_many}");
    }

    #[test]
    fn solver_reports_a_small_pressure_residual_after_step() {
        use s_field::{BoundaryField, Coordinates, Field4D, Grid4D, Metadata, OceanField, SalinityField, TemperatureField, VelocityField};
        let (nx, ny, nz) = (10, 12, 6); let n = nx*ny*nz; let plane = nx*ny;
        let grid = Grid4D::new([1, nz, ny, nx], [1.0, 250.0, 4000.0, 7000.0]);
        let coordinates = Coordinates::new(grid.clone(),
            (0..ny).map(|i| 33.9 + i as f64*0.04).collect(),
            (0..nx).map(|i| 137.5 + i as f64*0.08).collect(),
            (0..nz).map(|i| i as f32*250.0).collect(), vec![0.0]);
        let mut velocity = VelocityField::with_coordinates(grid.clone(), coordinates.clone());
        for z in 0..nz { for y in 0..ny { for x in 0..nx {
            let i = z*plane + y*nx + x;
            velocity.u_mut().as_mut_slice()[i] = (x as f32*0.6).sin()*0.3;
            velocity.v_mut().as_mut_slice()[i] = (y as f32*0.5).cos()*0.3;
        }}}
        let temperature = TemperatureField::from_field(Field4D::from_vec(grid.clone(), vec![15.0; n]));
        let salinity = SalinityField::from_field(Field4D::from_vec(grid.clone(), vec![35.0; n]));
        let mut field = OceanField::new(coordinates, Metadata::default(), velocity, temperature, salinity, BoundaryField::zeros(grid));
        let solver = CpuOceanSolver::new(&field, 10.0, 1.0e-4, 2.5e-3, false);
        solver.step(&mut field, 0.01);
        let res = solver.last_pressure_residual();
        assert!(res.is_finite() && res >= 0.0 && res < 0.2, "unexpected pressure residual: {res}");
    }
    #[test]
    fn exact_coriolis_rotation_preserves_horizontal_speed() {
        let u=1.25_f32;let v=-0.7_f32;let f=8.0e-5_f32;let dt=120.0_f32;let a=f*dt;let c=a.cos();let s=a.sin();
        let un=c*u+s*v;let vn=c*v-s*u;
        assert!(((un*un+vn*vn)-(u*u+v*v)).abs()<1.0e-5);
    }

    #[test]
    fn constant_velocity_has_zero_advection_rhs() {
        let (nx,ny,nz)=(5,5,5);let n=nx*ny*nz;
        let u=vec![0.3_f32;n];let v=vec![-0.2_f32;n];let w=vec![0.01_f32;n];let mask=vec![0.0_f32;n];
        let (ru,rv,rw)=advection_rhs(&u,&v,&w,nx,ny,nz,1000.0,1000.0,100.0,&mask);
        assert!(ru.iter().chain(&rv).chain(&rw).all(|value|value.abs()<1.0e-7));
    }

    #[test]
    fn mask_and_rigid_lid_zero_land_and_normal_velocity() {
        let (nx,ny,nz)=(3,3,3);let n=nx*ny*nz;let mut u=vec![1.0;n];let mut v=vec![1.0;n];let mut w=vec![1.0;n];
        let mut mask=vec![0.0;n];mask[13]=1.0;
        enforce_mask(&mut u,&mut v,&mut w,nx,ny,nz,&mask);
        assert_eq!((u[13],v[13],w[13]),(0.0,0.0,0.0));
        assert_eq!(w[0],0.0);assert_eq!(w[26],0.0);
    }

    #[test]
    fn source_boundary_preserves_all_four_lateral_faces() {
        use s_field::{BoundaryField, Coordinates, Field4D, Grid4D, Metadata, OceanField, SalinityField, TemperatureField, VelocityField};
        let (nx, ny, nz) = (5, 4, 3);
        let n = nx * ny * nz;
        let plane = nx * ny;
        let grid = Grid4D::new([1, nz, ny, nx], [1.0, 250.0, 4000.0, 7000.0]);
        let coordinates = Coordinates::new(
            grid.clone(),
            (0..ny).map(|i| 33.9 + i as f64 * 0.04).collect(),
            (0..nx).map(|i| 137.5 + i as f64 * 0.08).collect(),
            (0..nz).map(|i| i as f32 * 250.0).collect(),
            vec![0.0],
        );
        let mut velocity = VelocityField::with_coordinates(grid.clone(), coordinates.clone());
        for z in 0..nz { for y in 0..ny { for x in 0..nx {
            let i = z * plane + y * nx + x;
            // Interior weak flow; distinct, strong values on each lateral face.
            let (uu, vv) = if y == 0 { (0.20, 0.50) }        // south: Kuroshio inflow north-eastward
                else if y == ny - 1 { (0.10, -0.30) }       // north
                else if x == 0 { (0.30, 0.05) }             // west inflow
                else if x == nx - 1 { (0.40, 0.10) }        // east outflow
                else { (0.15, 0.0) };
            velocity.u_mut().as_mut_slice()[i] = uu;
            velocity.v_mut().as_mut_slice()[i] = vv;
        }}}
        let init_u = velocity.u().as_slice().to_vec();
        let init_v = velocity.v().as_slice().to_vec();
        let temperature = TemperatureField::from_field(Field4D::from_vec(grid.clone(), vec![15.0; n]));
        let salinity = SalinityField::from_field(Field4D::from_vec(grid.clone(), vec![35.0; n]));
        let mut field = OceanField::new(coordinates, Metadata::default(), velocity, temperature, salinity, BoundaryField::zeros(grid));
        let solver = CpuOceanSolver::new(&field, 10.0, 1.0e-4, 2.5e-3, true);
        solver.step(&mut field, 0.01);
        let u = field.velocity().u().as_slice();
        let v = field.velocity().v().as_slice();
        for z in 0..nz {
            for y in 0..ny {
                let west = z * plane + y * nx;
                let east = west + nx - 1;
                assert_eq!(u[west], init_u[west], "west u preserved at z={z} y={y}");
                assert_eq!(v[west], init_v[west], "west v preserved");
                assert_eq!(u[east], init_u[east], "east u preserved");
                assert_eq!(v[east], init_v[east], "east v preserved");
            }
            for x in 0..nx {
                let south = z * plane + x;
                let north = z * plane + (ny - 1) * nx + x;
                assert_eq!(u[south], init_u[south], "south u preserved at z={z} x={x}");
                assert_eq!(v[south], init_v[south], "south v (inflow) preserved");
                assert_eq!(u[north], init_u[north], "north u preserved");
                assert_eq!(v[north], init_v[north], "north v preserved");
            }
        }
    }
}
