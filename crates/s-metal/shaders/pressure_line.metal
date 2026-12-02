#include <metal_stdlib>
using namespace metal;

struct GridInfo { uint nx; uint ny; uint nz; float dx; float dy; float dz; };
inline uint index3d(uint x, uint y, uint z, constant GridInfo& g) {
    return z * g.nx * g.ny + y * g.nx + x;
}
inline float face_inv_rho(float ri, float rj) {
    return 2.0f / (max(ri, 900.0f) + max(rj, 900.0f));
}

// Variable-density pressure projection solved with vertical line relaxation.
//
// The grid is strongly anisotropic (dz ~ 250 m vs dx,dy ~ several km), so the
// vertical coupling dominates the Poisson operator by two to three orders of
// magnitude. Point Jacobi converges extremely slowly against that stiffness.
// Here each (x,y) water column is solved implicitly in z with a tridiagonal
// (Thomas) sweep while the weak horizontal coupling is treated explicitly from
// the previous sweep (line Jacobi). One thread owns one column, so the sweep is
// race-free and parallel over columns. Land cells and the pressure gauge are
// pinned to zero with an identity row, which decouples them from their neighbours.
//
// Solves div((1/rho) grad(p)) = div(u*)/dt with Neumann boundaries, matching the
// point-Jacobi kernel's operator exactly (same face weights, same gauge).
kernel void pressure_line(
    device const float* p_in [[buffer(0)]],
    device const float* div [[buffer(1)]],
    device float* p_out [[buffer(2)]],
    device float* dp_scratch [[buffer(3)]],
    device float* rp_scratch [[buffer(4)]],
    constant GridInfo& grid [[buffer(5)]],
    constant float& dt [[buffer(6)]],
    device const float* rho [[buffer(7)]],
    device const float* land_mask [[buffer(8)]],
    constant uint& gauge_index [[buffer(9)]],
    uint2 gid [[thread_position_in_grid]]) {
    const uint x = gid.x, y = gid.y;
    if (x >= grid.nx || y >= grid.ny) return;
    if (grid.dx <= 0.0f || grid.dy <= 0.0f || grid.dz <= 0.0f || dt <= 0.0f) return;
    const float inv_dx2 = 1.0f / (grid.dx * grid.dx);
    const float inv_dy2 = 1.0f / (grid.dy * grid.dy);
    const float inv_dz2 = 1.0f / (grid.dz * grid.dz);

    // Forward elimination down the column.
    float prev_dp = 0.0f, prev_rp = 0.0f, prev_sup = 0.0f;
    for (uint z = 0; z < grid.nz; ++z) {
        const uint i = index3d(x, y, z, grid);
        float sub = 0.0f, sup = 0.0f, diag = 0.0f, rhs = 0.0f;
        if (land_mask[i] > 0.5f || i == gauge_index) {
            diag = 1.0f; rhs = 0.0f;            // identity row: p = 0, decoupled
        } else {
            const float ri = rho[i];
            if (z > 0) { uint j = index3d(x, y, z - 1, grid); if (land_mask[j] <= 0.5f) sub = face_inv_rho(ri, rho[j]) * inv_dz2; }
            if (z + 1 < grid.nz) { uint j = index3d(x, y, z + 1, grid); if (land_mask[j] <= 0.5f) sup = face_inv_rho(ri, rho[j]) * inv_dz2; }
            float horiz = 0.0f;
            diag = sub + sup;
            if (x > 0) { uint j = index3d(x - 1, y, z, grid); if (land_mask[j] <= 0.5f) { float a = face_inv_rho(ri, rho[j]) * inv_dx2; diag += a; horiz += a * p_in[j]; } }
            if (x + 1 < grid.nx) { uint j = index3d(x + 1, y, z, grid); if (land_mask[j] <= 0.5f) { float a = face_inv_rho(ri, rho[j]) * inv_dx2; diag += a; horiz += a * p_in[j]; } }
            if (y > 0) { uint j = index3d(x, y - 1, z, grid); if (land_mask[j] <= 0.5f) { float a = face_inv_rho(ri, rho[j]) * inv_dy2; diag += a; horiz += a * p_in[j]; } }
            if (y + 1 < grid.ny) { uint j = index3d(x, y + 1, z, grid); if (land_mask[j] <= 0.5f) { float a = face_inv_rho(ri, rho[j]) * inv_dy2; diag += a; horiz += a * p_in[j]; } }
            rhs = div[i] / dt - horiz;
            diag = -diag;
        }
        const float m = (prev_dp != 0.0f) ? sub / prev_dp : 0.0f;
        const float dp = diag - m * prev_sup;
        const float rp = rhs - m * prev_rp;
        dp_scratch[i] = dp;
        rp_scratch[i] = rp;
        prev_dp = dp; prev_rp = rp; prev_sup = sup;
    }

    // Back substitution up the column.
    float next_p = 0.0f;
    for (int z = int(grid.nz) - 1; z >= 0; --z) {
        const uint i = index3d(x, y, uint(z), grid);
        float sup = 0.0f;
        if (land_mask[i] <= 0.5f && i != gauge_index && uint(z) + 1 < grid.nz) {
            uint j = index3d(x, y, uint(z) + 1, grid);
            if (land_mask[j] <= 0.5f) sup = face_inv_rho(rho[i], rho[j]) * inv_dz2;
        }
        const float dp = dp_scratch[i];
        const float val = (dp != 0.0f) ? (rp_scratch[i] - sup * next_p) / dp : 0.0f;
        p_out[i] = val;
        next_p = val;
    }
}
