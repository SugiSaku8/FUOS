//! NPZD + Si（珪酸）反応項と、それを積分する保存型・正値スキーム MPRK22(α=1)。
//!
//! 状態（8成分）:
//! - N 循環 [mmol N/m³]: 栄養塩 N・珪藻 P1・微細鞭毛藻 P2・動物 Z・砕屑物 D
//! - Si 循環 [mmol Si/m³]: 溶存ケイ酸 Si・珪藻殻（生体）P1si・生物源シリカ BSi
//!
//! 反応は成分間の非負「移転」で書かれる:
//!
//! ```text
//!   N  --u1--> P1     珪藻摂取: Vmax·Q10(T)·Haldane光(PAR)·塩分耐性(S)·min(N制限, Si制限)
//!   N  --u2--> P2     微細鞭毛藻摂取（Si 不要・低栄養塩に強い・弱光順応）
//!   P1 --a1--> Z      摂食同化（Ivlev・選好 w1）
//!   P2 --a2--> Z      同上
//!   P1 --e1--> D      粗食（sloppy feeding）: 摂取の (1-γ) は糞粒として D へ
//!   P2 --e2--> D      同上
//!   P1 --m1--> D      自然死亡
//!   P2 --m2--> D      自然死亡
//!   Z  --mz--> D      二次死亡
//!   Z  --ex--> N      排泄（表層での栄養塩再生・温度依存）
//!   D  --r---> N      再鉱化（一次反応 r·D・温度依存）
//!   Si --su--> P1si   珪藻のケイ酸摂取（N 摂取 × Si:N 比）
//!   P1si--bs-> BSi    死亡・摂食で殻は砕屑物シリカへ（動物は Si を同化しない）
//!   BSi--dis-> Si     蛋白石溶解（温度依存・N 再鉱化より遅い）
//! ```
//!
//! pairwise 移転で書くと MPRK22 は「無条件正値」「総量保存（機械精度）」
//! 「2次精度」を満たす。N 循環と Si 循環は**独立に**厳密保存される
//! （珪藻の生体 Si は P1si として明示的に持つため）。
//!
//! ## 光・温度・塩分（セル環境）
//! 光 PAR [W/m²]・水温 [°C]・塩分 [PSU] はセルごとに `CellEnv` で渡す。
//! 呼び出し側（`BioModel::react`）が太陽幾何（緯度・季節・地方時）と
//! Beer–Lambert 層平均減衰（海水 + 自己遮蔽 + 淡水プルーム濁度）で
//! セル内 PAR を計算する。**深層は暗く、ブルームは有光層でのみ立つ。**
//!
//! - 光応答: Haldane（Andrews）型光阻害を I_opt でピーク=1 に正規化:
//!   `f(I) = (1+2s)·x / (s + x + s·x²)`, `x = I/I_opt`。
//!   x=1 で最大、強光側は ~1/(s·x) で減衰（阻害が実際に効く）。
//! - 光順応: I_opt は経験光の指数移動平均（τ≈2日）に追従させ、
//!   群ごとの範囲にクランプする（`BioModel` 側で計算して渡す）。
//! - 温度: Q10 = 2.0（成長・摂食・排泄・再鉱化・溶解に適用）。
//! - 塩分: ロジスティック耐性 `1/(1+exp(-(S-S_half)/width))`。
//!   珪藻は海洋性（S_half≈14）、微細鞭毛藻は広塩性（S_half≈6）。
//!   河口の淡水コアでは成長が抑制され、プルーム縁（S≈15–30）で
//!   ブルームが立つ（実際の河口域でよく見られる分布）。

/// セル環境（呼び出し側が実データ・太陽幾何から計算して渡す）。
#[derive(Clone, Copy, Debug)]
pub struct CellEnv {
    /// 水温 [°C]（HYCOM 実データ）。
    pub temp_c: f64,
    /// 塩分 [PSU]（ソルバー実データ・河川淡水を含む）。
    pub salinity_psu: f64,
    /// セル層平均 PAR [W/m²]（太陽幾何 × Beer–Lambert 減衰後）。
    pub par_w_m2: f64,
}

impl Default for CellEnv {
    fn default() -> Self {
        Self { temp_c: 15.0, salinity_psu: 34.5, par_w_m2: 100.0 }
    }
}

/// 1セルの反応移転レート（すべて総流束 [mmol/m³/s]・非負）。
#[derive(Clone, Copy, Debug, Default)]
pub struct Transfers {
    /// N→P1（珪藻摂取）。
    pub u1: f64,
    /// N→P2（微細鞭毛藻摂取）。
    pub u2: f64,
    /// P1→Z（摂食同化）。
    pub a1: f64,
    /// P2→Z（摂食同化）。
    pub a2: f64,
    /// P1→D（粗食・糞粒）。
    pub e1: f64,
    /// P2→D（粗食・糞粒）。
    pub e2: f64,
    /// P1→D（死亡）。
    pub m1: f64,
    /// P2→D（死亡）。
    pub m2: f64,
    /// Z→D（二次死亡）。
    pub mz: f64,
    /// Z→N（排泄）。
    pub ex: f64,
    /// D→N（再鉱化・一次反応）。
    pub r: f64,
    /// Si→P1si（珪藻ケイ酸摂取）。
    pub su: f64,
    /// P1si→BSi（殻の砕屑物化）。
    pub bs: f64,
    /// BSi→Si（蛋白石溶解）。
    pub dis: f64,
}

impl Transfers {
    /// (donor, recipient, flux) の一覧。MPRK 行列構築に使う。
    fn list(&self) -> [(usize, usize, f64); 12] {
        [
            (0, 1, self.u1), (0, 2, self.u2),
            (1, 3, self.a1), (2, 3, self.a2),
            (1, 4, self.e1 + self.m1), (2, 4, self.e2 + self.m2),
            (3, 4, self.mz), (3, 0, self.ex), (4, 0, self.r),
            (5, 6, self.su), (6, 7, self.bs), (7, 5, self.dis),
        ]
    }

    fn averaged(a: &Transfers, b: &Transfers) -> Transfers {
        Transfers {
            u1: 0.5 * (a.u1 + b.u1), u2: 0.5 * (a.u2 + b.u2),
            a1: 0.5 * (a.a1 + b.a1), a2: 0.5 * (a.a2 + b.a2),
            e1: 0.5 * (a.e1 + b.e1), e2: 0.5 * (a.e2 + b.e2),
            m1: 0.5 * (a.m1 + b.m1), m2: 0.5 * (a.m2 + b.m2),
            mz: 0.5 * (a.mz + b.mz), ex: 0.5 * (a.ex + b.ex),
            r: 0.5 * (a.r + b.r),
            su: 0.5 * (a.su + b.su), bs: 0.5 * (a.bs + b.bs),
            dis: 0.5 * (a.dis + b.dis),
        }
    }
}

/// 反応パラメータ（速率は /day で保持し、積分時に /s へ変換する）。
#[derive(Clone, Copy, Debug)]
pub struct ReactionParams {
    // --- 珪藻 (P1): 大型・高栄養塩要求・速い成長・強光順応 ---
    /// 最大摂取率 Vmax [/day]。
    pub p1_vmax_per_day: f64,
    /// N 半飽和定数 Ks [mmol N/m³]（高栄養塩要求）。
    pub p1_ks_mmol: f64,
    /// 光応答の基準最適光量 I_opt [W/m² PAR]（順応の初期値）。
    pub p1_i_opt: f64,
    /// Haldane 曲線の形 s（Ks_light = s·I_opt, K_inh = I_opt/s）。
    /// 小さいほど鋭いピーク（強光阻害が強い）。
    pub p1_i_shape: f64,
    /// 光順応の下限 I_opt [W/m²]。
    pub p1_i_min: f64,
    /// 光順応の上限 I_opt [W/m²]。
    pub p1_i_max: f64,
    /// 塩分耐性の半値 S_half [PSU]（海洋性: 高い）。
    pub p1_sal_half: f64,
    /// 塩分耐性の遷移幅 [PSU]。
    pub p1_sal_width: f64,
    /// 自然死亡率 [/day]。
    pub p1_mort_per_day: f64,

    // --- 微細鞭毛藻 (P2): 小型・低栄養塩でも生存・弱光順応・広塩性 ---
    pub p2_vmax_per_day: f64,
    pub p2_ks_mmol: f64,
    pub p2_i_opt: f64,
    pub p2_i_shape: f64,
    pub p2_i_min: f64,
    pub p2_i_max: f64,
    pub p2_sal_half: f64,
    pub p2_sal_width: f64,
    pub p2_mort_per_day: f64,

    // --- 動物プランクトン (Z) ---
    /// 最大摂食率 Gmax [/day]。
    pub gmax_per_day: f64,
    /// Ivlev 曲率 λ [1/(mmol/m³)]。
    pub ivlev_lambda: f64,
    /// 同化効率 γ（0..1）。残りの (1-γ) は糞粒として D へ（粗食）。
    pub assimilation: f64,
    /// 珪藻への選好 w1（0..1）。餌場 F = w1·P1 + (1-w1)·P2。
    pub p1_preference: f64,
    /// 排泄率 [/day]（Z→N・表層の栄養塩再生）。
    pub z_excr_per_day: f64,
    /// 二次死亡率 [/day/(mmol/m³)]。
    pub z_mort_per_day: f64,

    // --- 砕屑物 (D) ---
    /// 再鉱化率 [/day]（一次反応 r·D・温度依存）。
    pub remin_per_day: f64,

    // --- ケイ酸 (Si) ---
    /// 珪藻の Si 半飽和定数 [mmol Si/m³]。
    pub si_ks_mmol: f64,
    /// 珪藻の Si:N 比 [mol/mol]（沿岸珪藻 ~1–2）。
    pub si_n_ratio: f64,
    /// 蛋白石溶解率 [/day]（BSi→Si・温度依存・N 再鉱化より遅い）。
    pub bsi_diss_per_day: f64,
    /// Si 制限を有効にする（false で珪藻は N のみで成長）。
    pub si_limitation: bool,
    /// 塩分ストレスを有効にする（false で耐性係数=1）。
    pub salinity_stress: bool,

    // --- 温度依存 ---
    pub q10: f64,
    pub ref_temp_c: f64,
}

impl Default for ReactionParams {
    fn default() -> Self {
        Self {
            p1_vmax_per_day: 2.0,
            p1_ks_mmol: 1.0,
            p1_i_opt: 90.0,
            p1_i_shape: 0.25,
            p1_i_min: 25.0,
            p1_i_max: 160.0,
            p1_sal_half: 14.0,
            p1_sal_width: 3.0,
            p1_mort_per_day: 0.1,
            p2_vmax_per_day: 1.2,
            p2_ks_mmol: 0.2,
            p2_i_opt: 35.0,
            p2_i_shape: 0.18,
            p2_i_min: 8.0,
            p2_i_max: 70.0,
            p2_sal_half: 6.0,
            p2_sal_width: 2.5,
            p2_mort_per_day: 0.08,
            gmax_per_day: 0.9,
            ivlev_lambda: 1.2,
            assimilation: 0.7,
            p1_preference: 0.6,
            z_excr_per_day: 0.1,
            z_mort_per_day: 0.15,
            remin_per_day: 0.05,
            si_ks_mmol: 2.0,
            si_n_ratio: 1.5,
            bsi_diss_per_day: 0.03,
            si_limitation: true,
            salinity_stress: true,
            q10: 2.0,
            ref_temp_c: 15.0,
        }
    }
}

const SECONDS_PER_DAY: f64 = 86_400.0;

/// Haldane（Andrews）型光応答。I_opt でピーク=1 に正規化。
///
/// `f(I) = (1+2s)·x / (s + x + s·x²)`, `x = I/I_opt`。
/// 弱光側の初期勾配は (1+2s)/s、強光側は ~1/(s·x) で阻害。
#[inline]
pub fn haldane_light_factor(par_w_m2: f64, i_opt: f64, shape: f64) -> f64 {
    let i_opt = i_opt.max(1.0e-6);
    let s = shape.clamp(1.0e-3, 2.0);
    let x = (par_w_m2 / i_opt).clamp(0.0, 1.0e4);
    (1.0 + 2.0 * s) * x / (s + x + s * x * x)
}

/// 塩分耐性（ロジスティック）。S_half で 0.5、海洋では ~1。
#[inline]
pub fn salinity_factor(salinity_psu: f64, s_half: f64, width: f64) -> f64 {
    let width = width.max(0.1);
    1.0 / (1.0 + (-(salinity_psu - s_half) / width).exp())
}

impl ReactionParams {
    /// 温度依存係数 (Q10)。
    #[inline]
    pub fn temp_factor(&self, temp_c: f64) -> f64 {
        self.q10.powf((temp_c - self.ref_temp_c) / 10.0).clamp(0.05, 8.0)
    }

    /// 状態 8 成分とセル環境から移転レートを計算する。
    ///
    /// `i_opt1` / `i_opt2` は光順応後の実効 I_opt（呼び出し側が計算）。
    /// 状態順: [n, p1, p2, z, d, si, p1si, bsi]。
    pub fn transfers(&self, state: &[f64; 8], env: CellEnv, i_opt1: f64, i_opt2: f64) -> Transfers {
        let n = state[0].max(0.0);
        let p1 = state[1].max(0.0);
        let p2 = state[2].max(0.0);
        let z = state[3].max(0.0);
        let d = state[4].max(0.0);
        let si = state[5].max(0.0);
        let bsi = state[7].max(0.0);

        let tf = self.temp_factor(env.temp_c);
        let s = SECONDS_PER_DAY;

        // --- 植物プランクトン摂取 ---
        let l1 = haldane_light_factor(env.par_w_m2, i_opt1, self.p1_i_shape);
        let l2 = haldane_light_factor(env.par_w_m2, i_opt2, self.p2_i_shape);
        let sal1 = if self.salinity_stress {
            salinity_factor(env.salinity_psu, self.p1_sal_half, self.p1_sal_width)
        } else { 1.0 };
        let sal2 = if self.salinity_stress {
            salinity_factor(env.salinity_psu, self.p2_sal_half, self.p2_sal_width)
        } else { 1.0 };
        let n_lim1 = n / (self.p1_ks_mmol + n);
        let nut1 = if self.si_limitation {
            n_lim1.min(si / (self.si_ks_mmol + si)) // Liebig 最小律
        } else { n_lim1 };
        let n_lim2 = n / (self.p2_ks_mmol + n);
        let uptake1 = self.p1_vmax_per_day / s * tf * l1 * sal1 * nut1 * p1;
        let uptake2 = self.p2_vmax_per_day / s * tf * l2 * sal2 * n_lim2 * p2;

        // --- 動物プランクトン摂食（Ivlev・選好・粗食）---
        let w1 = self.p1_preference.clamp(0.0, 1.0);
        let w2 = 1.0 - w1;
        let food = w1 * p1 + w2 * p2;
        let ingestion = self.gmax_per_day / s * tf
            * (1.0 - (-self.ivlev_lambda * food).exp()) * z;
        let inv_food = 1.0 / food.max(1.0e-12);
        let ing1 = ingestion * (w1 * p1) * inv_food;
        let ing2 = ingestion * (w2 * p2) * inv_food;
        let gamma = self.assimilation.clamp(0.0, 1.0);
        let a1 = gamma * ing1;
        let a2 = gamma * ing2;
        let e1 = (1.0 - gamma) * ing1;
        let e2 = (1.0 - gamma) * ing2;

        let m1 = self.p1_mort_per_day / s * p1;
        let m2 = self.p2_mort_per_day / s * p2;
        let mz = self.z_mort_per_day / s * z * z;
        let ex = self.z_excr_per_day / s * tf * z;

        // --- 再鉱化（一次反応: 速率 × D）---
        let r = self.remin_per_day / s * tf * d;

        // --- Si 循環（珪藻の N 動態に比例して鏡像）---
        let ratio = self.si_n_ratio.max(0.0);
        let su = if self.si_limitation { ratio * uptake1 } else { 0.0 };
        let bs = if self.si_limitation { ratio * (ing1 + m1) } else { 0.0 };
        let dis = self.bsi_diss_per_day / s * tf * bsi;

        Transfers {
            u1: uptake1, u2: uptake2,
            a1, a2, e1, e2, m1, m2, mz, ex, r,
            su, bs, dis,
        }
    }
}

/// N×N 線形方程式 M x = b を部分ピボット付きガウス消去で解く。
/// MPRK の行列は列対角優位（M-行列）なのでピボットは安定。
fn solve_n<const N: usize>(mut m: [[f64; N]; N], mut b: [f64; N]) -> [f64; N] {
    for col in 0..N {
        let mut pivot = col;
        for row in col + 1..N {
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
        for row in col + 1..N {
            let factor = m[row][col] / diag;
            for k in col..N {
                m[row][k] -= factor * m[col][k];
            }
            b[row] -= factor * b[col];
        }
    }
    let mut x = [0.0_f64; N];
    for row in (0..N).rev() {
        let diag = m[row][row];
        if diag.abs() < 1.0e-300 {
            x[row] = 0.0;
            continue;
        }
        let mut sum = b[row];
        for k in row + 1..N {
            sum -= m[row][k] * x[k];
        }
        x[row] = sum / diag;
    }
    x
}

/// MPRK 行列 M[i][i] = y_i + dt·D_i, M[i][j] = -dt·T(j→i) を構築。
/// 列和 = y_j > 0（列対角優位）→ M-行列 → 逆行列非負 → 正値保存。
/// telescoping により総量保存も機械精度で成立。
fn build_matrix(y: &[f64; 8], t: &Transfers, dt: f64) -> [[f64; 8]; 8] {
    let mut m = [[0.0_f64; 8]; 8];
    for i in 0..8 {
        m[i][i] = y[i];
    }
    for (donor, recipient, flux) in t.list() {
        if flux <= 0.0 || donor == recipient {
            continue;
        }
        m[donor][donor] += dt * flux;
        m[recipient][donor] -= dt * flux;
    }
    m
}

/// M(base, t, dt) x = rhs を解いて out_i = base_i·x_i を返す。
///
/// base_i = 0 の成分は行列の行が特異（対角 0・消去不能）になるため、
/// 生成項を陽に受け取る: out_i = rhs_i + dt·Σ_j T(j→i)·x_j。
/// これをしないと「初期値ゼロの成分は永遠にゼロのまま」という
/// 質量漏れが起きる（例: D=0 から死骸を受け取れない）。
/// base_i = 0 ならその成分からの損失は t でも 0（速率は状態に比例）
/// なので、生成のみ加えれば正値・保存とも厳密に保たれる。
fn solve_patankar(base: &[f64; 8], t: &Transfers, dt: f64, rhs: &[f64; 8]) -> [f64; 8] {
    let x = solve_n(build_matrix(base, t, dt), *rhs);
    let mut out = [0.0_f64; 8];
    for i in 0..8 {
        out[i] = (base[i] * x[i]).max(0.0);
    }
    for (donor, recipient, flux) in t.list() {
        if flux > 0.0 && donor != recipient && base[recipient] <= 0.0 {
            out[recipient] += dt * flux * x[donor].max(0.0);
        }
    }
    out
}

/// MPRK22(α=1) で 1セルを `dt` [s] だけ反応積分する。
///
/// 状態順: [n, p1, p2, z, d, si, p1si, bsi]。
/// N 循環（n+p1+p2+z+d）と Si 循環（si+p1si+bsi）が独立に厳密保存。
/// `env` はセルの水温・塩分・層平均 PAR。`i_opt1/2` は光順応後の実効 I_opt。
///
/// スキーム（Kopecz & Meister 2018, α=1）:
/// 1. y² = yⁿ + dt·T(yⁿ)·(y²/yⁿ)  … Patankar 型陰的 Euler（M(yⁿ,T⁰) x = yⁿ）
/// 2. yⁿ⁺¹ = yⁿ + dt·T̄·(yⁿ⁺¹/y²) … M(y²,T̄) x = **yⁿ**, yⁿ⁺¹ = y²·x
///    T̄ = (T(yⁿ)+T(y²))/2。**右辺は yⁿ（元の状態）**であり y² では
///    ない。y² を右辺にすると full-dt の Patankar–Euler を2回直列に
///    適用することになり、実効レートが 2 倍になる（回帰テスト
///    `single_step_rate_matches_analytic_decay` で検出）。
pub fn mprk22_cell(
    state: &[f64; 8],
    dt: f64,
    env: CellEnv,
    i_opt1: f64,
    i_opt2: f64,
    params: &ReactionParams,
) -> [f64; 8] {
    let mut y = *state;
    for v in &mut y {
        *v = v.max(0.0);
    }
    if dt <= 0.0 {
        return y;
    }
    let t0 = params.transfers(&y, env, i_opt1, i_opt2);
    let y2 = solve_patankar(&y, &t0, dt, &y);
    let t1 = params.transfers(&y2, env, i_opt1, i_opt2);
    let tbar = Transfers::averaged(&t0, &t1);
    solve_patankar(&y2, &tbar, dt, &y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> CellEnv {
        CellEnv { temp_c: 15.0, salinity_psu: 34.5, par_w_m2: 120.0 }
    }

    fn state() -> [f64; 8] {
        // n, p1, p2, z, d, si, p1si, bsi
        [5.0, 0.2, 0.1, 0.05, 0.1, 8.0, 0.3, 0.05]
    }

    #[test]
    fn closed_cycle_conserves_n_and_si_and_stays_positive() {
        let params = ReactionParams::default();
        let mut y = state();
        let n0: f64 = y[0..5].iter().sum();
        let si0: f64 = y[5] + y[6] + y[7];
        for _ in 0..2000 {
            y = mprk22_cell(&y, 600.0, env(), 90.0, 35.0, &params);
            assert!(y.iter().all(|&v| v >= 0.0), "must stay positive");
        }
        let n: f64 = y[0..5].iter().sum();
        let si = y[5] + y[6] + y[7];
        assert!((n - n0).abs() < 1.0e-9, "N cycle must be conserved ({n} vs {n0})");
        assert!((si - si0).abs() < 1.0e-9, "Si cycle must be conserved ({si} vs {si0})");
    }

    #[test]
    fn stiff_tiny_state_remains_positive() {
        let params = ReactionParams::default();
        let mut y = [1.0e-14; 8];
        for _ in 0..100 {
            y = mprk22_cell(&y, 8000.0, env(), 90.0, 35.0, &params);
        }
        assert!(y.iter().all(|&v| v >= 0.0 && v.is_finite()));
    }

    #[test]
    fn uptake_moves_nutrient_into_phytoplankton() {
        let params = ReactionParams::default();
        let y0 = [5.0, 0.2, 0.1, 0.0, 0.0, 8.0, 0.3, 0.0];
        let y = mprk22_cell(&y0, 3600.0, env(), 90.0, 35.0, &params);
        assert!(y[1] > 0.2, "diatom must grow from uptake");
        assert!(y[0] < 5.0, "nutrient must be consumed");
        // 摂食は Z に比例するので Z=0 からは自然発生しない。
        assert_eq!(y[3], 0.0, "no spontaneous zooplankton generation");
        // D=0 からでも死亡・粗食で質量を受け取る（特異行の陽的生産処理。
        // 旧実装はゼロのまま受け取れず質量が漏れていた）。
        assert!(y[4] > 0.0, "detritus must receive mortality even from D=0");
        assert!(y[5] < 8.0, "silicate must be consumed by diatoms");
        assert!(y[6] > 0.3, "diatom frustule Si must grow with P1");
        // N 循環は厳密保存（ゼロ成分への受け渡しも漏れない）。
        let n0: f64 = y0[0..5].iter().sum();
        let n1: f64 = y[0..5].iter().sum();
        assert!((n1 - n0).abs() < 1.0e-12, "N must be conserved even from zero compartments");
        // Si 循環も同様（BSi=0 への殻の受け渡し）。
        let si0 = y0[5] + y0[6] + y0[7];
        let si1 = y[5] + y[6] + y[7];
        assert!((si1 - si0).abs() < 1.0e-12, "Si must be conserved even from zero BSi");
        assert!(y[7] > 0.0, "biogenic silica must receive frustule losses");
        // Si 循環も同様（BSi=0 への殻の受け渡し）。
        let si0 = y0[5] + y0[6] + y0[7];
        let si1 = y[5] + y[6] + y[7];
        assert!((si1 - si0).abs() < 1.0e-12, "Si must be conserved even from zero BSi");
        assert!(y[7] > 0.0, "biogenic silica must receive frustule losses");
        // Si 循環も同様（BSi=0 への殻の受け渡し）。
        let si0 = y0[5] + y0[6] + y0[7];
        let si1 = y[5] + y[6] + y[7];
        assert!((si1 - si0).abs() < 1.0e-12, "Si must be conserved even from zero BSi");
        assert!(y[7] > 0.0, "biogenic silica must receive frustule losses");
        // Si 循環も同様（BSi=0 への殻の受け渡し）。
        let si0 = y0[5] + y0[6] + y0[7];
        let si1 = y[5] + y[6] + y[7];
        assert!((si1 - si0).abs() < 1.0e-12, "Si must be conserved even from zero BSi");
        assert!(y[7] > 0.0, "biogenic silica must receive frustule losses");
    }

    #[test]
    fn second_order_convergence() {
        let params = ReactionParams::default();
        let integrate = |dt: f64| -> [f64; 8] {
            let mut y = state();
            let steps = (86_400.0 / dt).round() as usize;
            for _ in 0..steps {
                y = mprk22_cell(&y, dt, env(), 90.0, 35.0, &params);
            }
            y
        };
        let dist = |a: [f64; 8], b: [f64; 8]| {
            a.iter().zip(&b).map(|(x, y)| (x - y).powi(2)).sum::<f64>().sqrt()
        };
        let reference = integrate(86_400.0 / 256.0);
        let e_coarse = dist(integrate(86_400.0 / 16.0), reference);
        let e_fine = dist(integrate(86_400.0 / 32.0), reference);
        let ratio = e_coarse / e_fine.max(1.0e-30);
        assert!(ratio > 3.0, "MPRK22 must be ~2nd order (ratio {ratio}, expected ≈4)");
    }

    #[test]
    fn single_step_rate_matches_analytic_decay() {
        // 積分器の「レート正確性」回帰テスト。
        // 暗所・P1 のみ → 損失は自然死亡 m1 = 0.1/日 の一次反応だけ。
        // 1 日後の P1 は解析解 e^{-0.1} に一致しなければならない。
        // 旧バグ（第2段の右辺が y²）では full-dt ステップを2回直列に
        // 適用した形になり e^{-0.2} ≈ 0.819 へ落ちていた（実効レート2倍）。
        let params = ReactionParams::default();
        let dark = CellEnv { par_w_m2: 0.0, ..env() };
        let y0 = [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let mut y = y0;
        let steps = 144; // 600 s × 144 = 1 日
        for _ in 0..steps {
            y = mprk22_cell(&y, 600.0, dark, 90.0, 35.0, &params);
        }
        let exact = (-params.p1_mort_per_day).exp();
        assert!(
            (y[1] - exact).abs() < 2.0e-4,
            "P1 after 1 day must match e^-0.1 = {exact:.6}, got {:.6}",
            y[1]
        );
        // 死んだ P1 は D へ、D の一部は再鉱化で N へ（N+P1+D は保存）。
        assert!((y[0] + y[1] + y[4] - 1.0).abs() < 1.0e-9);
        assert!(y[0] > 0.0, "remineralization must regenerate N");
        assert!(y[4] < 1.0 - y[1] + 1.0e-12);
        // 1 ステップだけ大きな dt をとってもレートは約 1 倍（2 倍でない）。
        let one = mprk22_cell(&y0, 3600.0, dark, 90.0, 35.0, &params);
        let h = params.p1_mort_per_day * 3600.0 / 86_400.0;
        assert!(
            (one[1] - (-h).exp()).abs() < 1.0e-6,
            "single 1h step must decay at the parameter rate, not twice it"
        );
    }

    // ---- 科学的妥当性のテスト ----

    #[test]
    fn q10_doubles_growth_per_10_degrees() {
        let params = ReactionParams::default();
        let y = state();
        let e15 = CellEnv { temp_c: 15.0, ..env() };
        let e25 = CellEnv { temp_c: 25.0, ..env() };
        let t15 = params.transfers(&y, e15, 90.0, 35.0);
        let t25 = params.transfers(&y, e25, 90.0, 35.0);
        assert!((t25.u1 / t15.u1 - 2.0).abs() < 1.0e-9, "Q10=2 must double uptake");
        assert!((t25.r / t15.r - 2.0).abs() < 1.0e-9, "remineralization follows Q10 too");
    }

    #[test]
    fn haldane_peaks_at_i_opt_and_inhibits_strong_light() {
        let s = 0.25;
        let i_opt = 90.0;
        let peak = haldane_light_factor(i_opt, i_opt, s);
        assert!((peak - 1.0).abs() < 1.0e-12, "normalized peak must be 1 at I_opt");
        let low = haldane_light_factor(10.0, i_opt, s);
        let high = haldane_light_factor(4.0 * i_opt, i_opt, s);
        let very_high = haldane_light_factor(10.0 * i_opt, i_opt, s);
        assert!(low < peak, "weak light limits");
        assert!(high < peak, "strong light inhibits (Haldane)");
        assert!(very_high < high, "inhibition grows with light");
        assert!(very_high < 0.6, "photoinhibition must actually bite");
    }

    #[test]
    fn salinity_stress_suppresses_diatoms_more_than_flagellates() {
        let params = ReactionParams::default();
        let y = state();
        let marine = params.transfers(&y, CellEnv { salinity_psu: 34.5, ..env() }, 90.0, 35.0);
        let brackish = params.transfers(&y, CellEnv { salinity_psu: 10.0, ..env() }, 90.0, 35.0);
        let fresh = params.transfers(&y, CellEnv { salinity_psu: 0.5, ..env() }, 90.0, 35.0);
        assert!(brackish.u1 < 0.3 * marine.u1, "marine diatoms suffer at 10 PSU");
        assert!(brackish.u2 > 0.7 * marine.u2, "flagellates tolerate brackish water");
        assert!(fresh.u1 < 0.02 * marine.u1, "diatoms nearly stop in freshwater");
        assert!(fresh.u2 > fresh.u1, "flagellates outgrow diatoms in freshwater");
        // 耐性オフなら塩分に依存しない（オフ同士で比較する。ロジスティックは
        // 34.5 PSU でも厳密には 1 でないため、オン状態との一致は要求しない）。
        let mut off = params;
        off.salinity_stress = false;
        let f_low = off.transfers(&y, CellEnv { salinity_psu: 0.5, ..env() }, 90.0, 35.0);
        let f_high = off.transfers(&y, CellEnv { salinity_psu: 34.5, ..env() }, 90.0, 35.0);
        assert!((f_low.u1 - f_high.u1).abs() < 1.0e-12);
        assert!((f_low.u2 - f_high.u2).abs() < 1.0e-12);
    }

    #[test]
    fn silicate_limitation_stops_diatoms_but_not_flagellates() {
        let params = ReactionParams::default();
        let mut y = state();
        y[5] = 0.0; // Si 枯渇
        let t = params.transfers(&y, env(), 90.0, 35.0);
        assert_eq!(t.u1, 0.0, "diatoms cannot grow without silicate");
        assert!(t.u2 > 0.0, "flagellates do not need silicate");
        // Si 豊富なら珪藻の最大成長は鞭毛藻より速い（高栄養塩・強光）。
        let rich = params.transfers(&state(), env(), 90.0, 35.0);
        let per_capita1 = rich.u1 / 0.2;
        let per_capita2 = rich.u2 / 0.1;
        assert!(per_capita1 > per_capita2, "diatoms grow faster when N and Si are rich");
    }

    #[test]
    fn sloppy_feeding_and_excretion_route_to_detritus_and_nutrient() {
        let params = ReactionParams::default();
        let y = [1.0, 1.0, 0.5, 0.3, 0.0, 8.0, 1.5, 0.0];
        let t = params.transfers(&y, env(), 90.0, 35.0);
        assert!(t.e1 > 0.0 && t.e2 > 0.0, "unassimilated ingestion must become detritus");
        let gamma = params.assimilation;
        assert!((t.e1 / t.a1 - (1.0 - gamma) / gamma).abs() < 1.0e-9);
        assert!(t.ex > 0.0, "zooplankton excretion must regenerate nutrient");
        // 摂食で P が減る量 = 同化 + 糞粒（摂取の全量）。
        let total_ing = t.a1 + t.e1 + t.a2 + t.e2;
        assert!(total_ing > t.a1 + t.a2);
    }

    #[test]
    fn remineralization_is_first_order_in_detritus() {
        let params = ReactionParams::default();
        let mut y1 = state();
        y1[4] = 1.0;
        let mut y2 = state();
        y2[4] = 2.0;
        let r1 = params.transfers(&y1, env(), 90.0, 35.0).r;
        let r2 = params.transfers(&y2, env(), 90.0, 35.0).r;
        assert!((r2 / r1 - 2.0).abs() < 1.0e-9, "remin flux must scale with D (old bug: constant)");
    }

    #[test]
    fn no_light_no_growth() {
        let params = ReactionParams::default();
        let dark = CellEnv { par_w_m2: 0.0, ..env() };
        let t = params.transfers(&state(), dark, 90.0, 35.0);
        assert_eq!(t.u1, 0.0);
        assert_eq!(t.u2, 0.0);
    }
}
