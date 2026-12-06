//! 全履歴ストア（表示専用の再生バッファ）。
//!
//! 旧実装は最大 180 点のリングバッファで、計算が進むと古い快照を
//! 「履歴破棄」していた。新実装は計算開始から計算前線までの快照を
//! **すべて保持**し、計算済み範囲全体をそのまま再生できるようにする。
//! 何も破棄しない。
//!
//! メモリ戦略（破棄せず・際限なく膨らませない）:
//! - 座標・メタデータ・境界forcing（実行中不変）はテンプレートとして共有。
//! - 各快照は時間変化する u/v/w・水温・塩分の 5 場だけを無損失 f32 で保存。
//!   境界 12 成分を含む `OceanField` 丸ごとクローンの約 1/3 の容量。
//! - 快照間隔は「全履歴がメモリ予算に収まる」ように自動調整する
//!   （[`snapshot_interval_steps`]）。計算時間が長くても間隔が広がるだけで、
//!   破棄はしない。
//!
//! すべて表示用の storage。ソルバー・入力データは変更しない。

use anyhow::{Result, ensure};
use s_field::OceanField;

/// 全履歴のメモリ予算 [bytes]（f32 配列のみの概算）。
/// 快照間隔はこの予算から逆算される（[`snapshot_interval_steps`]）。
pub const HISTORY_MEMORY_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// 履歴点数の下限。巨大グリッドでもこれ以下には粗くしない。
const MIN_HISTORY_POINTS: u64 = 120;

/// 1 快照。時間変化する 5 場だけを持つ（無損失 f32・量子化なし）。
struct Entry {
    step: u64,
    time: f64,
    u: Vec<f32>,
    v: Vec<f32>,
    w: Vec<f32>,
    temperature: Vec<f32>,
    salinity: Vec<f32>,
}

/// 計算開始から計算前線までの全快照を保持するストア（追記専用）。
pub struct HistoryStore {
    /// 座標・メタデータ・境界forcingなど実行中不変の部分を共有するテンプレート。
    template: OceanField,
    entries: Vec<Entry>,
    /// シーク解決用の時刻表（entries と同じ添字・追記のみ）。
    times: Vec<f64>,
    values_per_field: usize,
}

impl HistoryStore {
    /// 初期場からテンプレートを作り、空のストアを返す。
    /// 最初の快照（t=0）は呼び出し側が [`Self::push`] する。
    pub fn new(initial: &OceanField) -> Result<Self> {
        let velocity = initial.velocity();
        let n = velocity.u().as_slice().len();
        ensure!(n > 0, "履歴ストア: 流速場が空です");
        ensure!(
            velocity.v().as_slice().len() == n
                && velocity.w().as_slice().len() == n
                && initial.temperature().field().as_slice().len() == n
                && initial.salinity().field().as_slice().len() == n,
            "履歴ストア: 流速・水温・塩分の格子サイズが一致しません"
        );
        Ok(Self {
            template: initial.clone(),
            entries: Vec::new(),
            times: Vec::new(),
            values_per_field: n,
        })
    }

    /// 快照を追記する。**古い快照は決して破棄しない。**
    /// 格子サイズが一致しない場は拒否して false を返す（表示は継続）。
    pub fn push(&mut self, step: u64, time: f64, field: &OceanField) -> bool {
        let velocity = field.velocity();
        let (u, v, w) = (
            velocity.u().as_slice(),
            velocity.v().as_slice(),
            velocity.w().as_slice(),
        );
        let t = field.temperature().field().as_slice();
        let s = field.salinity().field().as_slice();
        let n = self.values_per_field;
        if u.len() != n || v.len() != n || w.len() != n || t.len() != n || s.len() != n {
            return false;
        }
        self.entries.push(Entry {
            step,
            time,
            u: u.to_vec(),
            v: v.to_vec(),
            w: w.to_vec(),
            temperature: t.to_vec(),
            salinity: s.to_vec(),
        });
        self.times.push(time);
        true
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 快照時刻の一覧（古い順・シーク解決用）。
    pub fn times(&self) -> &[f64] {
        &self.times
    }

    pub fn first_time(&self) -> Option<f64> {
        self.times.first().copied()
    }

    pub fn last_time(&self) -> Option<f64> {
        self.times.last().copied()
    }

    pub fn last_step(&self) -> Option<u64> {
        self.entries.last().map(|entry| entry.step)
    }

    /// 快照の (step, time)。
    pub fn meta(&self, index: usize) -> Option<(u64, f64)> {
        self.entries.get(index).map(|entry| (entry.step, entry.time))
    }

    /// 1 快照あたりの保存バイト数（5 場 × f32）。
    pub fn bytes_per_entry(&self) -> usize {
        self.values_per_field * 5 * std::mem::size_of::<f32>()
    }

    /// 全履歴のおおよそのメモリ使用量 [bytes]（テンプレートは含まない）。
    pub fn memory_bytes(&self) -> usize {
        self.entries.len() * self.bytes_per_entry()
    }

    /// 快照から表示用の `OceanField` を復元する（無損失）。
    /// 座標・メタデータ・境界forcingはテンプレート（実行中不変）を使う。
    pub fn reconstruct(&self, index: usize) -> Option<OceanField> {
        let entry = self.entries.get(index)?;
        let mut field = self.template.clone();
        let velocity = field.velocity_mut();
        velocity.u_mut().replace(entry.u.clone());
        velocity.v_mut().replace(entry.v.clone());
        velocity.w_mut().replace(entry.w.clone());
        field
            .temperature_mut()
            .field_mut()
            .as_mut_slice()
            .copy_from_slice(&entry.temperature);
        field
            .salinity_mut()
            .field_mut()
            .as_mut_slice()
            .copy_from_slice(&entry.salinity);
        Some(field)
    }
}

/// 全履歴をメモリ予算内に収める快照間隔 [steps] を決める。
///
/// `base_interval`（従来の steps_per_frame × 10）を下限に、
/// 総ステップ数を予算点数で割った間隔まで広げる。これで
/// 「全期間保持・破棄なし」でもメモリが際限なく増えない。
/// 例: 24×35×40 格子（672 KB/点）・48,000 step なら 61 step 間隔（≈0.61 s）。
pub fn snapshot_interval_steps(base_interval: u64, max_steps: u64, bytes_per_entry: usize) -> u64 {
    let budget_points = (HISTORY_MEMORY_BUDGET_BYTES / bytes_per_entry.max(1)) as u64;
    let budget_points = budget_points.max(MIN_HISTORY_POINTS);
    let needed = (max_steps + budget_points - 1) / budget_points;
    base_interval.max(needed).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use s_field::{
        BoundaryField, Coordinates, Field4D, Grid4D, Metadata, SalinityField, TemperatureField,
        VelocityField,
    };

    /// value で識別できる小さな場（u=value, v=value+1, w=value+2, T=15+value, S=34+value/10）。
    fn field_with(value: f32) -> OceanField {
        let (nx, ny, nz) = (4, 3, 2);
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
        velocity.u_mut().as_mut_slice().fill(value);
        velocity.v_mut().as_mut_slice().fill(value + 1.0);
        velocity.w_mut().as_mut_slice().fill(value + 2.0);
        let temperature =
            TemperatureField::from_field(Field4D::from_vec(grid.clone(), vec![15.0 + value; n]));
        let salinity =
            SalinityField::from_field(Field4D::from_vec(grid.clone(), vec![34.0 + value * 0.1; n]));
        OceanField::new(
            coordinates,
            Metadata::default(),
            velocity,
            temperature,
            salinity,
            BoundaryField::zeros(grid),
        )
    }

    #[test]
    fn keeps_every_snapshot_from_start_to_frontier() {
        let base = field_with(0.0);
        let mut history = HistoryStore::new(&base).unwrap();
        assert!(history.push(0, 0.0, &base));
        // リング容量（旧 180 点）をはるかに超えても破棄されない。
        for i in 1..=500_u64 {
            let field = field_with(i as f32 * 0.01);
            assert!(history.push(i * 61, i as f64 * 0.61, &field));
        }
        assert_eq!(history.len(), 501, "全点を保持（破棄なし）");
        assert_eq!(history.first_time(), Some(0.0), "先頭は常に計算開始時点");
        assert_eq!(history.last_step(), Some(500 * 61));
        assert!(history.times().windows(2).all(|w| w[0] < w[1]), "時刻は単調増加");
        // 最古の快照もそのまま復元できる。
        let first = history.reconstruct(0).unwrap();
        assert_eq!(first.velocity().u().as_slice(), base.velocity().u().as_slice());
        assert_eq!(history.meta(0), Some((0, 0.0)));
        assert!(history.reconstruct(501).is_none());
    }

    #[test]
    fn reconstruct_is_lossless_and_keeps_the_static_template() {
        let mut base = field_with(0.0);
        // 境界forcing（実行中不変）に非ゼロ値を入れてテンプレート保持を確認する。
        base.boundary_mut().west.u_mut().as_mut_slice().fill(1.25);
        let mut history = HistoryStore::new(&base).unwrap();
        history.push(0, 0.0, &base);
        let later = field_with(3.5);
        history.push(61, 0.61, &later);

        let restored = history.reconstruct(1).unwrap();
        assert_eq!(restored.velocity().u().as_slice(), later.velocity().u().as_slice());
        assert_eq!(restored.velocity().v().as_slice(), later.velocity().v().as_slice());
        assert_eq!(restored.velocity().w().as_slice(), later.velocity().w().as_slice());
        assert_eq!(
            restored.temperature().field().as_slice(),
            later.temperature().field().as_slice()
        );
        assert_eq!(
            restored.salinity().field().as_slice(),
            later.salinity().field().as_slice()
        );
        // 座標と境界forcingはテンプレート（初期場）のまま。
        assert_eq!(restored.coordinates().longitude(), base.coordinates().longitude());
        assert_eq!(restored.coordinates().latitude(), base.coordinates().latitude());
        assert_eq!(
            restored.boundary().west.u().as_slice(),
            base.boundary().west.u().as_slice(),
            "境界forcingは実行中不変なのでテンプレートを共有"
        );
        // 復元はスナップショット当時の値（量子化などの劣化なし）。
        assert!(restored.velocity().u().as_slice().iter().all(|&x| x == 3.5));
    }

    #[test]
    fn interval_budget_bounds_total_memory_without_discarding() {
        // 実運用の格子（24×35×40 = 33,600 セル → 672,000 B/点）。
        let bytes = 33_600 * 5 * 4;
        let max_steps = 48_000_u64; // dt 0.01 s × 480 s
        let interval = snapshot_interval_steps(10, max_steps, bytes);
        assert!(interval >= 10, "従来の間隔を下限にする");
        let points = (max_steps + interval - 1) / interval + 1;
        assert!(
            points as usize * bytes <= HISTORY_MEMORY_BUDGET_BYTES,
            "全履歴（{points} 点）がメモリ予算に収まる"
        );
        assert!(points >= 600, "再生の粒度を必要以上に粗くしない（{points} 点）");
        // 小さいグリッド・短い計算では従来の細かい間隔のまま。
        assert_eq!(snapshot_interval_steps(10, 4_800, 24 * 5 * 4), 10);
        // 退化入力でも 1 step 以上。
        assert_eq!(snapshot_interval_steps(0, 0, 0), 1);
    }

    #[test]
    fn memory_accounting_tracks_entries() {
        let base = field_with(0.0);
        let mut history = HistoryStore::new(&base).unwrap();
        assert_eq!(history.memory_bytes(), 0);
        assert_eq!(history.bytes_per_entry(), 24 * 5 * 4);
        history.push(0, 0.0, &base);
        history.push(61, 0.61, &base);
        assert_eq!(history.memory_bytes(), 2 * 24 * 5 * 4);
        assert!(history.push(122, 1.22, &base));
        // 格子サイズの合わない場は拒否（履歴は壊れない）。
        let grid = Grid4D::new([1, 2, 3, 5], [1.0; 4]);
        let mut wrong = field_with(0.0);
        *wrong.temperature_mut() = TemperatureField::new(grid);
        assert!(!history.push(183, 1.83, &wrong), "サイズ不一致は拒否");
        assert_eq!(history.len(), 3);
    }
}
