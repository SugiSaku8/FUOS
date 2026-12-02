//! NPZ 反応項と、それを積分する保存型・正値スキーム MPRK22(α=1)。
//!
//! 状態は栄養塩 N・植物プランクトン P・動物プランクトン Z（mmol N/m³）。
//! 反応は成分間の「移転」で書かれる:
//!
//! ```text
//!   N --uptake--> P            (Michaelis–Menten 摂取 × Beer–Lambert 光制限)
//!   P --assim----> Z            (Ivlev 摂食の同化部分)
//!   P --sloppy+mort--> N        (摂食のこぼれ + 自然死亡)
//!   Z --mort-----> N            (二次死亡率)
//! ```
//!
//! すべての移転は非負で、成分 i の生成 = Σ_j T(j→i)、破壊 = Σ_j T(i→j)。
//! このように pairwise で書くと、修正 Patankar–Runge–Kutta 法 MPRK22 は
//! 「無条件正値」「総量保存（機械精度）」「2次精度」を同時に満たす
//! （Python で収束比 ≈4・保存ドリフト ~1e-14 を確認済み）。
//!
//! 光制限 L は Beer–Lambert の層平均（自己遮蔽を含む）。呼び出し側が
//! 水柱ごとに計算して渡す。

/// 1セルの反応移転レート [1/s]（すべて非負）。
///
/// 返り値は `(a, b, c, d)`:
/// - `a`: N→P（摂取）
/// - `b`: P→Z（同化）
/// - `c`: P→N（こぼれ + 植物死亡）
/// - `d`: Z→N（動物死亡）
#[derive(Clone, Copy, Debug)]
pub struct Transfers {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
}

/// 反応パラメータ（速率は /day で保持し、積分時に /s へ変換する）。
#[derive(Clone, Copy, Debug)]
pub struct ReactionParams {
    /// 最大摂取率 Vmax [/day]。
    pub vmax_per_day: f64,
    /// 半飽和定数 Ks [mmol N/m³]。
    pub ks_mmol: f64,
    /// 最大摂食率 Gmax [/day]。
    pub gmax_per_day: f64,
    /// Ivlev 曲率 λ [1/(mmol/m³)]。
    pub ivlev_lambda: f64,
    /// 同化効率 γ（0..1）。
    pub assimilation: f64,
    /// 植物プランクトン自然死亡率 [/day]。
    pub p_mort_per_day: f64,
    /// 動物プランクトン二次死亡率 [/day/(mmol/m³)]。
    pub z_mort_per_day: f64,
}

impl Default for ReactionParams {
    fn default() -> Self {
        Self {
            vmax_per_day: 1.6,
            ks_mmol: 0.6,
            gmax_per_day: 0.9,
            ivlev_lambda: 1.2,
            assimilation: 0.7,
            p_mort_per_day: 0.08,
            z_mort_per_day: 0.15,
        }
    }
}

const SECONDS_PER_DAY: f64 = 86_400.0;

impl ReactionParams {
    /// 状態 (n,p,z) と光制限 L（0..1）から移転レートを計算する。
    #[inline]
    pub fn transfers(&self, n: f64, p: f64, z: f64, light: f64) -> Transfers {
        let n = n.max(0.0);
        let p = p.max(0.0);
        let z = z.max(0.0);
        let light = light.clamp(0.0, 1.0);
        let vmax = self.vmax_per_day / SECONDS_PER_DAY;
        let gmax = self.gmax_per_day / SECONDS_PER_DAY;
        let mp = self.p_mort_per_day / SECONDS_PER_DAY;
        let mz = self.z_mort_per_day / SECONDS_PER_DAY;
        let uptake = vmax * light * (n / (self.ks_mmol + n)) * p;
        let grazing = gmax * (1.0 - (-self.ivlev_lambda * p).exp()) * z;
        let assim = self.assimilation * grazing;
        let sloppy = (1.0 - self.assimilation) * grazing + mp * p;
        let zmort = mz * z * z;
        Transfers { a: uptake, b: assim, c: sloppy, d: zmort }
    }
}

/// 3×3 線形方程式 M x = b を部分ピボット付きガウス消去で解く。
/// MPRK の行列は M-行列（対角優位）なのでピボットは安定。
fn solve3(mut m: [[f64; 3]; 3], mut b: [f64; 3]) -> [f64; 3] {
    for col in 0..3 {
        let mut pivot = col;
        for row in col + 1..3 {
            if m[row][col].abs() > m[pivot][col].abs() {
                pivot = row;
            }
        }
        if pivot != col {
            m.swap(col, pivot);
            b.swap(col, pivot);
        }
        let diag = m[col][col];
        if diag.abs() < 1.0e-300 {
            continue;
        }
        for row in col + 1..3 {
            let factor = m[row][col] / diag;
            for k in col..3 {
                m[row][k] -= factor * m[col][k];
            }
            b[row] -= factor * b[col];
        }
    }
    let mut x = [0.0_f64; 3];
    for row in (0..3).rev() {
        let diag = m[row][row];
        if diag.abs() < 1.0e-300 {
            x[row] = 0.0;
            continue;
        }
        let mut sum = b[row];
        for k in row + 1..3 {
            sum -= m[row][k] * x[k];
        }
        x[row] = sum / diag;
    }
    x
}

/// MPRK22(α=1) で 1セルを `dt` [s] だけ反応積分する。
///
/// 無条件正値・総量保存・2次精度。`light` は Beer–Lambert 層平均（0..1）。
/// 移転の donor 重み付けにより、生成と破壊が telescoping で厳密に打ち消す。
pub fn mprk22_cell(n: f64, p: f64, z: f64, dt: f64, light: f64, params: &ReactionParams) -> (f64, f64, f64) {
    if dt <= 0.0 {
        return (n.max(0.0), p.max(0.0), z.max(0.0));
    }
    let y = [n.max(0.0), p.max(0.0), z.max(0.0)];
    let t0 = params.transfers(y[0], y[1], y[2], light);

    // --- stage 2: (y_i + dt D_i) r_i - dt Σ_j T(j→i) r_j = y_i ---
    // D_N=a, D_P=b+c, D_Z=d。生成: N←c(P),d(Z) / P←a(N) / Z←b(P)。
    let m = [
        [y[0] + dt * t0.a, -dt * t0.c, -dt * t0.d],
        [-dt * t0.a, y[1] + dt * (t0.b + t0.c), 0.0],
        [0.0, -dt * t0.b, y[2] + dt * t0.d],
    ];
    let r = solve3(m, y);
    let y2 = [y[0] * r[0], y[1] * r[1], y[2] * r[2]];
    let t1 = params.transfers(y2[0], y2[1], y2[2], light);

    // --- final: 合成レート T̄=(T0+T1)/2、単一 Patankar 重み s=ynew/y2 ---
    let a = 0.5 * (t0.a + t1.a);
    let b = 0.5 * (t0.b + t1.b);
    let c = 0.5 * (t0.c + t1.c);
    let d = 0.5 * (t0.d + t1.d);
    let m2 = [
        [y2[0] + dt * a, -dt * c, -dt * d],
        [-dt * a, y2[1] + dt * (b + c), 0.0],
        [0.0, -dt * b, y2[2] + dt * d],
    ];
    let s = solve3(m2, y);
    (
        (y2[0] * s[0]).max(0.0),
        (y2[1] * s[1]).max(0.0),
        (y2[2] * s[2]).max(0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_cycle_conserves_total_and_stays_positive() {
        let params = ReactionParams::default();
        let (mut n, mut p, mut z) = (5.0, 0.2, 0.1);
        let total0 = n + p + z;
        for _ in 0..2000 {
            let (nn, pp, zz) = mprk22_cell(n, p, z, 600.0, 1.0, &params);
            n = nn;
            p = pp;
            z = zz;
            assert!(n >= 0.0 && p >= 0.0 && z >= 0.0, "must stay positive");
        }
        assert!((n + p + z - total0).abs() < 1.0e-9, "total must be conserved");
    }

    #[test]
    fn stiff_tiny_state_remains_positive() {
        let params = ReactionParams::default();
        let (mut n, mut p, mut z) = (1.0e-14, 1.0e-14, 1.0e-14);
        for _ in 0..100 {
            let (nn, pp, zz) = mprk22_cell(n, p, z, 8000.0, 1.0, &params);
            n = nn;
            p = pp;
            z = zz;
        }
        assert!(n >= 0.0 && p >= 0.0 && z >= 0.0);
        assert!(n.is_finite() && p.is_finite() && z.is_finite());
    }

    #[test]
    fn uptake_moves_nutrient_into_phytoplankton() {
        let params = ReactionParams::default();
        let (n, p, z) = mprk22_cell(5.0, 0.2, 0.0, 3600.0, 1.0, &params);
        assert!(p > 0.2, "phytoplankton must grow from uptake");
        assert!(n < 5.0, "nutrient must be consumed");
        assert_eq!(z, 0.0, "no zooplankton source without grazing");
    }

    #[test]
    fn second_order_convergence() {
        let params = ReactionParams::default();
        let integrate = |dt: f64| -> (f64, f64, f64) {
            let (mut n, mut p, mut z) = (5.0, 0.2, 0.1);
            let steps = (86_400.0 / dt).round() as usize;
            for _ in 0..steps {
                let (nn, pp, zz) = mprk22_cell(n, p, z, dt, 1.0, &params);
                n = nn;
                p = pp;
                z = zz;
            }
            (n, p, z)
        };
        let dist = |a: (f64, f64, f64), b: (f64, f64, f64)| {
            ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2) + (a.2 - b.2).powi(2)).sqrt()
        };
        let reference = integrate(86_400.0 / 256.0);
        let e_coarse = dist(integrate(86_400.0 / 16.0), reference);
        let e_fine = dist(integrate(86_400.0 / 32.0), reference);
        let ratio = e_coarse / e_fine.max(1.0e-30);
        assert!(ratio > 3.3, "MPRK22 must be ~2nd order (ratio {ratio})");
    }
}
