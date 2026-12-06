//! 保存型有限体積移流（MC リミタ + SSP-RK3）。
//!
//! 植物プランクトン・栄養塩・動物プランクトンを海流 (u,v,w) で輸送する。
//! 成分ごとに呼び出し、`sink` は植物プランクトンの沈降速度（下向き正, m/s）
//! を表す追加鉛直速度。N・Z では 0。
//!
//! - 面流束は中心速度 + MC（monotonized central）再構成で2次精度。
//!   極値近傍では1次に落ちて overshoot を抑える（TVD）。
//! - 時間積分は SSP-RK3（強安定性保存 Runge–Kutta, 3次）。CFL 条件のため
//!   サブステップを自動分割する。
//! - 開境界: 流入は背景値（N は初期栄養塩プロファイル）、流出は零勾配。
//! - 陸海マスク: 陸セルを挟む面の流束は 0。植物プランクトンは海底で
//!   沈降埋没（水柱最下層から下へ sink*q が抜ける）。
//! - 海面は剛体蓋（流束 0）。
//!
//! Python で「一様場保存=0」「パッチ重心移動=理論値」「正値」を確認済み。

use crate::BioGrid;

/// MC（monotonized central）リミタ。3つの候補勾配の符号が揃えば
/// 絶対値最小を、揃わなければ 0 を返す。
#[inline]
fn mc(a: f64, b: f64, c: f64) -> f64 {
    if a > 0.0 && b > 0.0 && c > 0.0 {
        a.min(b).min(c)
    } else if a < 0.0 && b < 0.0 && c < 0.0 {
        a.max(b).max(c)
    } else {
        0.0
    }
}

/// 1成分を `dt` [s] だけ移流する（沈降 `sink` 込み）。
pub fn advect(
    q: &[f64],
    u: &[f64],
    v: &[f64],
    wdown: &[f64],
    sink: f64,
    grid: &BioGrid,
    background: &[f64],
    dt: f64,
) -> Vec<f64> {
    advect_with_burial(q, u, v, wdown, sink, grid, background, dt).0
}

/// 移流＋沈降埋没の追跡版。
///
/// 返り値の第2要素は**水柱ごとの沈降埋没量** [mmol/m²]（`grid.plane` 長・
/// 陸水柱は 0）。海底から抜けた流束 `sink·q_bottom` を SSP-RK3 の
/// 実効重み（1/6, 1/6, 2/3）で各サブステップ積分したもので、
/// 移流が実際に失った量と（負値クランプの丸めを除き）厳密に一致する。
/// 呼び出し側（`BioModel`）はこれを海底再鉱化のソースに使い、
/// 沈降した有機物を底層の栄養塩へ戻す（3次元の栄養塩循環を閉じる）。
pub fn advect_with_burial(
    q: &[f64],
    u: &[f64],
    v: &[f64],
    wdown: &[f64],
    sink: f64,
    grid: &BioGrid,
    background: &[f64],
    dt: f64,
) -> (Vec<f64>, Vec<f64>) {
    let n = grid.len();
    if q.len() != n || dt <= 0.0 {
        return (q.to_vec(), vec![0.0; grid.plane]);
    }
    // CFL サブステップ数（移流 + 沈降）。
    let mut max_rate = 0.0_f64;
    for i in 0..n {
        if !grid.water[i] {
            continue;
        }
        let z = i / grid.plane;
        let dz = grid.dz_cell[z].max(1.0e-6);
        let rate = u[i].abs() / grid.dx_m + v[i].abs() / grid.dy_m
            + (wdown[i].abs() + sink) / dz;
        if rate > max_rate {
            max_rate = rate;
        }
    }
    let substeps = ((dt * max_rate / 0.4).ceil() as usize).clamp(1, 64);
    let sub_dt = dt / substeps as f64;
    let mut current = q.to_vec();
    // 沈降埋没の追跡（水柱ごと・[mmol/m²]）。sink=0 なら常に 0。
    let bottoms = grid.bottom_cells();
    let mut burial = vec![0.0_f64; grid.plane];
    for _ in 0..substeps {
        // SSP-RK3: q1 = q + dt L(q); q2 = 3/4 q + 1/4(q1 + dt L(q1));
        //          qnew = 1/3 q + 2/3(q2 + dt L(q2))
        // 実効更新 = q + dt·(1/6 L(q) + 1/6 L(q1) + 2/3 L(q2))。
        let l0 = rhs(&current, u, v, wdown, sink, grid, background);
        let q1: Vec<f64> = current.iter().zip(&l0).map(|(a, b)| a + sub_dt * b).collect();
        let l1 = rhs(&q1, u, v, wdown, sink, grid, background);
        let q2: Vec<f64> = current
            .iter()
            .zip(&q1)
            .zip(&l1)
            .map(|((a, b), c)| 0.75 * a + 0.25 * (b + sub_dt * c))
            .collect();
        let l2 = rhs(&q2, u, v, wdown, sink, grid, background);
        if sink > 0.0 {
            // 海底から抜けた流束 sink·q_bottom を実効重みで積分する。
            for (col, bottom) in bottoms.iter().enumerate() {
                if let Some(&b) = bottom.as_ref() {
                    burial[col] += sub_dt * sink
                        * (current[b] / 6.0 + q1[b] / 6.0 + 2.0 / 3.0 * q2[b]);
                }
            }
        }
        current = current
            .iter()
            .zip(&q2)
            .zip(&l2)
            .map(|((a, b), c)| a / 3.0 + 2.0 / 3.0 * (b + sub_dt * c))
            .collect();
        // 数値誤差による微小負値を切る（移流は正値保存だが丸めで -1e-19 程度出うる）。
        for value in &mut current {
            if !value.is_finite() || *value < 0.0 {
                *value = 0.0;
            }
        }
    }
    (current, burial)
}

/// 流束発散 L(q) = -∇·F を計算する。
fn rhs(
    q: &[f64],
    u: &[f64],
    v: &[f64],
    wdown: &[f64],
    sink: f64,
    grid: &BioGrid,
    background: &[f64],
) -> Vec<f64> {
    let (nx, ny, nz) = (grid.nx, grid.ny, grid.nz);
    let plane = grid.plane;
    let dx = grid.dx_m;
    let dy = grid.dy_m;
    let n = grid.len();

    // 各方向の再構成勾配（陸隣接では 0）。
    let mut sx = vec![0.0_f64; n];
    let mut sy = vec![0.0_f64; n];
    let mut sz = vec![0.0_f64; n];
    for z in 0..nz {
        for y in 0..ny {
            for x in 0..nx {
                let i = z * plane + y * nx + x;
                if !grid.water[i] {
                    continue;
                }
                if x > 0 && x + 1 < nx {
                    let (l, r) = (i - 1, i + 1);
                    if grid.water[l] && grid.water[r] {
                        sx[i] = mc(
                            2.0 * (q[i] - q[l]) / dx,
                            (q[r] - q[l]) / (2.0 * dx),
                            2.0 * (q[r] - q[i]) / dx,
                        );
                    }
                }
                if y > 0 && y + 1 < ny {
                    let (d, up) = (i - nx, i + nx);
                    if grid.water[d] && grid.water[up] {
                        sy[i] = mc(
                            2.0 * (q[i] - q[d]) / dy,
                            (q[up] - q[d]) / (2.0 * dy),
                            2.0 * (q[up] - q[i]) / dy,
                        );
                    }
                }
                if z > 0 && z + 1 < nz {
                    let (up, dn) = (i - plane, i + plane);
                    if grid.water[up] && grid.water[dn] {
                        let dz_up = grid.dz_cell[z - 1];
                        let dz_dn = grid.dz_cell[z + 1];
                        let dz_c = grid.dz_cell[z];
                        // 不等間隔格子の中心間距離で勾配を評価する。
                        let dist_up = 0.5 * (dz_up + dz_c);
                        let dist_dn = 0.5 * (dz_c + dz_dn);
                        let dist_lr = 0.5 * (dz_up + dz_dn) + dz_c;
                        sz[i] = mc(
                            (q[i] - q[up]) / dist_up,
                            (q[dn] - q[up]) / dist_lr,
                            (q[dn] - q[i]) / dist_dn,
                        );
                    }
                }
            }
        }
    }

    let mut out = vec![0.0_f64; n];
    for z in 0..nz {
        let dz = grid.dz_cell[z].max(1.0e-6);
        let bg = background.get(z).copied().unwrap_or(0.0);
        for y in 0..ny {
            for x in 0..nx {
                let i = z * plane + y * nx + x;
                if !grid.water[i] {
                    continue;
                }
                // ---- x 方向流束 ----
                let fx_w = if x == 0 {
                    let uf = u[i];
                    if uf >= 0.0 { uf * bg } else { uf * q[i] }
                } else {
                    let l = i - 1;
                    if grid.water[l] {
                        face_flux(u[l], u[i], q[l], q[i], sx[l], sx[i], dx)
                    } else {
                        0.0
                    }
                };
                let fx_e = if x + 1 == nx {
                    let uf = u[i];
                    if uf >= 0.0 { uf * q[i] } else { uf * bg }
                } else {
                    let r = i + 1;
                    if grid.water[r] {
                        face_flux(u[i], u[r], q[i], q[r], sx[i], sx[r], dx)
                    } else {
                        0.0
                    }
                };
                // ---- y 方向流束 ----
                let fy_s = if y == 0 {
                    let vf = v[i];
                    if vf >= 0.0 { vf * bg } else { vf * q[i] }
                } else {
                    let d = i - nx;
                    if grid.water[d] {
                        face_flux(v[d], v[i], q[d], q[i], sy[d], sy[i], dy)
                    } else {
                        0.0
                    }
                };
                let fy_n = if y + 1 == ny {
                    let vf = v[i];
                    if vf >= 0.0 { vf * q[i] } else { vf * bg }
                } else {
                    let up = i + nx;
                    if grid.water[up] {
                        face_flux(v[i], v[up], q[i], q[up], sy[i], sy[up], dy)
                    } else {
                        0.0
                    }
                };
                // ---- z 方向流束（wdown + sink, 下向き正）----
                // 海面（上端）は剛体蓋で流束 0。
                let fz_top = if z == 0 {
                    0.0
                } else {
                    let up = i - plane;
                    if grid.water[up] {
                        let wf = 0.5 * (wdown[up] + wdown[i]) + sink;
                        let dist = 0.5 * (grid.dz_cell[z - 1] + dz);
                        face_flux_uneven(wf, q[up], q[i], sz[up], sz[i], grid.dz_cell[z - 1], dz, dist)
                    } else {
                        0.0
                    }
                };
                let fz_bot = if z + 1 == nz {
                    // 領域最下端: 沈降埋没のみ（法線移流は 0）。
                    sink * q[i]
                } else {
                    let dn = i + plane;
                    if grid.water[dn] {
                        let wf = 0.5 * (wdown[i] + wdown[dn]) + sink;
                        let dist = 0.5 * (dz + grid.dz_cell[z + 1]);
                        face_flux_uneven(wf, q[i], q[dn], sz[i], sz[dn], dz, grid.dz_cell[z + 1], dist)
                    } else {
                        // 海底（下が陸）: 植物プランクトンの沈降埋没。
                        sink * q[i]
                    }
                };

                let div = (fx_e - fx_w) / dx + (fy_n - fy_s) / dy + (fz_bot - fz_top) / dz;
                out[i] = -div;
            }
        }
    }
    out
}

/// 等間隔面の流束: 中心速度 + 上流側 MC 再構成。
#[inline]
fn face_flux(ul: f64, ur: f64, ql: f64, qr: f64, sl: f64, sr: f64, dx: f64) -> f64 {
    let uf = 0.5 * (ul + ur);
    if uf >= 0.0 {
        uf * (ql + 0.5 * dx * sl)
    } else {
        uf * (qr - 0.5 * dx * sr)
    }
}

/// 不等間隔面の流束（鉛直）。`dist` は2セル中心間距離。
#[inline]
fn face_flux_uneven(
    wf: f64,
    qu: f64,
    qd: f64,
    su: f64,
    sd: f64,
    dz_up: f64,
    dz_dn: f64,
    _dist: f64,
) -> f64 {
    if wf >= 0.0 {
        wf * (qu + 0.5 * dz_up * su)
    } else {
        wf * (qd - 0.5 * dz_dn * sd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uniform_grid(nx: usize, ny: usize, nz: usize) -> BioGrid {
        let lon: Vec<f64> = (0..nx).map(|i| 138.0 + i as f64 * 0.1).collect();
        let lat: Vec<f64> = (0..ny).map(|i| 34.0 + i as f64 * 0.1).collect();
        let depth: Vec<f32> = (0..nz).map(|i| i as f32 * 100.0).collect();
        let seabed = vec![-2000.0_f32; nx * ny];
        BioGrid::new(lon, lat, depth, seabed)
    }

    #[test]
    fn uniform_field_is_preserved() {
        let grid = uniform_grid(6, 5, 3);
        let n = grid.len();
        let q = vec![3.5; n];
        let u = vec![0.5; n];
        let v = vec![-0.3; n];
        let w = vec![0.0; n];
        let bg = vec![3.5; grid.nz];
        let out = advect(&q, &u, &v, &w, 0.0, &grid, &bg, 500.0);
        for value in out {
            assert!((value - 3.5).abs() < 1.0e-9, "uniform must be preserved");
        }
    }

    #[test]
    fn patch_moves_eastward_with_the_flow() {
        let grid = uniform_grid(40, 3, 1);
        let n = grid.len();
        let mut q = vec![0.0; n];
        for y in 0..grid.ny {
            for x in 8..12 {
                q[y * grid.nx + x] = 1.0;
            }
        }
        let u = vec![1.0; n];
        let v = vec![0.0; n];
        let w = vec![0.0; n];
        let bg = vec![0.0; grid.nz];
        let centroid = |q: &[f64]| -> f64 {
            let (mut s, mut m) = (0.0, 0.0);
            for y in 0..grid.ny {
                for x in 0..grid.nx {
                    let val = q[y * grid.nx + x];
                    s += val * x as f64;
                    m += val;
                }
            }
            s / m
        };
        let c0 = centroid(&q);
        let out = advect(&q, &u, &v, &w, 0.0, &grid, &bg, 2000.0);
        let c1 = centroid(&out);
        // dx ≈ 0.1° × 111320 × cos(34°) ≈ 9228 m。2000 s × 1 m/s ≈ 2000 m ≈ 0.217 セル。
        let expected_cells = 2000.0 / grid.dx_m;
        assert!((c1 - c0 - expected_cells).abs() < 0.05, "centroid must follow the flow");
        assert!(out.iter().all(|v| *v >= 0.0), "must stay positive");
    }

    #[test]
    fn land_blocks_transport() {
        let mut grid = uniform_grid(6, 3, 1);
        // 中央列を陸にする。
        for y in 0..grid.ny {
            grid.set_land(3, y);
        }
        let n = grid.len();
        let mut q = vec![0.0; n];
        for y in 0..grid.ny {
            q[y * grid.nx + 1] = 1.0; // 陸の西隣
        }
        let u = vec![1.0; n];
        let v = vec![0.0; n];
        let w = vec![0.0; n];
        let bg = vec![0.0; grid.nz];
        let out = advect(&q, &u, &v, &w, 0.0, &grid, &bg, 5000.0);
        for y in 0..grid.ny {
            assert_eq!(out[y * grid.nx + 3], 0.0, "land cell must remain zero");
            assert_eq!(out[y * grid.nx + 4], 0.0, "no transport across land");
        }
    }

    #[test]
    fn sinking_moves_phytoplankton_down() {
        let grid = uniform_grid(3, 3, 4);
        let n = grid.len();
        let mut q = vec![0.0; n];
        let plane = grid.plane;
        for y in 0..grid.ny {
            for x in 0..grid.nx {
                q[y * grid.nx + x] = 1.0; // 表層のみ
            }
        }
        let zero = vec![0.0; n];
        let bg = vec![0.0; grid.nz];
        let sink = 5.0 / 86_400.0; // 5 m/day
        let out = advect(&q, &zero, &zero, &zero, sink, &grid, &bg, 86_400.0);
        let surface: f64 = out[..plane].iter().sum();
        let below: f64 = out[plane..].iter().sum();
        assert!(surface < 9.0, "surface P must decrease by sinking");
        assert!(below > 0.0, "P must appear below");
    }

    #[test]
    fn burial_tracking_matches_the_mass_lost_at_the_seabed() {
        // 浅い水柱（1層のみ・海底直上）。沈降で海底から抜けた量が
        // burial に厳密に計上されることを確認する（海底還元の収支根拠）。
        let grid = uniform_grid(3, 3, 1);
        let n = grid.len();
        let q = vec![2.0; n];
        let zero = vec![0.0; n];
        let bg = vec![0.0; grid.nz];
        let sink = 5.0 / 86_400.0;
        let dt = 86_400.0;
        let (out, burial) = advect_with_burial(&q, &zero, &zero, &zero, sink, &grid, &bg, dt);
        let dz = grid.dz_cell[0];
        for col in 0..grid.plane {
            let lost_per_area = (q[col] - out[col]) * dz;
            assert!(
                (burial[col] - lost_per_area).abs() < 1.0e-9,
                "burial must equal the mass lost through the seabed: {} vs {lost_per_area}",
                burial[col]
            );
            assert!(burial[col] > 0.0, "sinking must bury material");
        }
        // sink=0 なら埋没なし。
        let (_, no_burial) = advect_with_burial(&q, &zero, &zero, &zero, 0.0, &grid, &bg, dt);
        assert!(no_burial.iter().all(|&b| b == 0.0));
    }

    #[test]
    fn burial_is_zero_for_land_columns() {
        let mut grid = uniform_grid(4, 3, 2);
        grid.set_land(1, 1);
        let n = grid.len();
        let q = vec![1.0; n];
        let zero = vec![0.0; n];
        let bg = vec![0.0; grid.nz];
        let (_, burial) = advect_with_burial(&q, &zero, &zero, &zero, 5.0 / 86_400.0, &grid, &bg, 86_400.0);
        assert_eq!(burial[1 * grid.nx + 1], 0.0, "land column buries nothing");
        assert!(burial[0] > 0.0);
    }
}
