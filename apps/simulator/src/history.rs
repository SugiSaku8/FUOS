//! 履歴ストア（表示専用の再生バッファ）= **保存データ（チェックポイント）＋直近RAM**。
//!
//! 計算エンジンは `steps_per_checkpoint` ごとに `runs/<name>/checkpoints/` へ
//! 状態を保存している。過去を見たければ、その保存データを読み込めばよい。
//! このストアはその索引を持ち、シーク時にディスクから復元する:
//!
//! - **ディスク（主履歴）**: チェックポイントの索引（step / 時刻 / パス）。
//!   計算前線以下の保存点だけを載せる（未計算・他 run の点は無視）。
//!   過去へのシークは [`s_sof::restart::RestartReader`] で読み込む（無損失）。
//!   読み込んだ場は小さな LRU キャッシュに置く。
//! - **RAM（直近の細バッファ）**: 最近の快照を細かい間隔で保持するリング。
//!   メモリ予算（[`RAM_WINDOW_MEMORY_BUDGET_BYTES`]）で上限が決まる。
//!   リングから溢れた細点は消えるが、その時刻帯はチェックポイントが
//!   覆っているので**再生可能範囲は縮まない**（粒度が保存間隔に戻るだけ）。
//! - **t=0 アンカー**: 計算開始時点（HYCOM 初期場）を 1 点だけ固定保持。
//!   チェックポイント再開 run でも「⏮ 先頭」は必ず t=0 に戻れる。
//!
//! チェックポイント保存が無効の設定では、従来どおり全期間 RAM 保持に
//! フォールバックする（間隔は [`snapshot_interval_steps`] が予算から逆算）。
//!
//! すべて表示用の storage。ソルバー・入力データは変更しない。

use anyhow::{Result, ensure};
use s_field::OceanField;
use s_sof::restart::RestartReader;
use std::{
    collections::VecDeque,
    path::PathBuf,
};

use crate::engine::scan_checkpoints;

/// チェックポイント保存が無効なときの全履歴 RAM 予算 [bytes]。
/// 快照間隔はこの予算から逆算される（[`snapshot_interval_steps`]）。
pub const HISTORY_MEMORY_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// 直近の細 RAM バッファのメモリ予算 [bytes]（チェックポイント有効時）。
/// 過去はディスクの保存データが覆うので、RAM は直近だけでよい。
pub const RAM_WINDOW_MEMORY_BUDGET_BYTES: usize = 96 * 1024 * 1024;

/// 履歴点数の下限（RAM 全保持フォールバック用）。
const MIN_HISTORY_POINTS: u64 = 120;

/// 直近 RAM リングの最小点数（小さい予算でもこの数は確保する）。
const MIN_RAM_POINTS: usize = 32;

/// ディスクから読み込んだ場の LRU キャッシュ点数。
const DISK_CACHE_CAPACITY: usize = 6;

/// 1 快照の RAM 表現。時間変化する 5 場だけを持つ（無損失 f32・量子化なし）。
struct Entry {
    step: u64,
    time: f64,
    u: Vec<f32>,
    v: Vec<f32>,
    w: Vec<f32>,
    temperature: Vec<f32>,
    salinity: Vec<f32>,
}

/// ディスク上のチェックポイント 1 点（索引のみ。場は読まれるまで RAM に無い）。
struct DiskRef {
    step: u64,
    time: f64,
    state_path: PathBuf,
    bytes: u64,
}

/// 履歴ストアの構成（設定ファイル由来）。
pub struct HistoryOptions {
    /// 出力ルート（`runs/<name>`）。`checkpoints/` をこの下に探す。
    pub output_root: PathBuf,
    /// 実行名。一致しないチェックポイント（他 run の保存）は載せない。
    pub run_name: String,
    /// ソルバーの時間刻み。一致しないチェックポイントは載せない。
    pub dt_seconds: f32,
    /// チェックポイントの保存間隔 [step]。
    pub steps_per_checkpoint: u64,
    /// チェックポイント保存が有効か（output.save_checkpoints）。
    pub checkpoints_enabled: bool,
    /// 直近 RAM リングのメモリ予算 [bytes]。
    pub ram_budget_bytes: usize,
}

/// シーク表の 1 点がどこに住んでいるか。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Loc {
    /// t=0 アンカー（固定保持）。
    Pinned,
    /// 直近 RAM リング（添字）。
    Ram(usize),
    /// ディスクのチェックポイント（索引添字）。
    Disk(usize),
}

impl Loc {
    /// 同一 step の重複解決の優先度（小さいほど優先）。
    fn rank(self) -> u8 {
        match self {
            Loc::Pinned => 0,
            Loc::Ram(_) => 1,
            Loc::Disk(_) => 2,
        }
    }
}

/// 保存データ（チェックポイント）＋直近 RAM で過去を再生するストア。
pub struct HistoryStore {
    /// 座標・メタデータ・境界forcingなど実行中不変の部分を共有するテンプレート。
    template: OceanField,
    values_per_field: usize,
    options: HistoryOptions,
    /// t=0 アンカー（計算開始時点）。決して捨てない。
    pinned: Option<Entry>,
    /// 直近の細快照リング（capacity を超えたら古い細点から溢れる）。
    ram: VecDeque<Entry>,
    ram_capacity: usize,
    /// ディスクのチェックポイント索引（step 昇順・計算前線以下のみ）。
    checkpoints: Vec<DiskRef>,
    /// ディスクから読み込んだ場の LRU キャッシュ（step, field）。
    disk_cache: VecDeque<(u64, OceanField)>,
    /// 統合シーク表（pinned + チェックポイント + RAM を step で整列・重複除去）。
    seek: Vec<(u64, f64, Loc)>,
    seek_times: Vec<f64>,
    last_pushed_step: Option<u64>,
    last_scan_bucket: u64,
}

impl HistoryStore {
    /// 初期場からテンプレートを作り、ディスクの保存点を索引する。
    /// `initial_step` は計算前線（再開 run ではチェックポイントの step）。
    /// これより先の保存点（前回 run の残りなど）は載せない。
    pub fn new(initial: &OceanField, initial_step: u64, options: HistoryOptions) -> Result<Self> {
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
        let bytes_per_entry = n * 5 * std::mem::size_of::<f32>();
        let ram_capacity = if options.checkpoints_enabled {
            (options.ram_budget_bytes / bytes_per_entry.max(1)).max(MIN_RAM_POINTS)
        } else {
            usize::MAX // 保存なし → 全期間 RAM 保持（間隔は予算から逆算）
        };
        let mut store = Self {
            template: initial.clone(),
            values_per_field: n,
            ram_capacity,
            pinned: None,
            ram: VecDeque::new(),
            checkpoints: Vec::new(),
            disk_cache: VecDeque::new(),
            seek: Vec::new(),
            seek_times: Vec::new(),
            last_pushed_step: None,
            last_scan_bucket: initial_step / options.steps_per_checkpoint.max(1),
            options,
        };
        store.rescan_checkpoints(initial_step);
        store.rebuild_seek_table();
        Ok(store)
    }

    /// t=0 アンカーを固定する（計算開始時点・HYCOM 初期場）。
    /// チェックポイント再開 run でも「⏮ 先頭」が必ず t=0 に戻れるようにする。
    pub fn pin_start(&mut self, step: u64, time: f64, field: &OceanField) -> bool {
        let Some(entry) = self.entry_of(step, time, field) else { return false };
        self.pinned = Some(entry);
        self.rebuild_seek_table();
        true
    }

    /// 快照を直近 RAM に追記する。リングから溢れた細点は消えるが、
    /// その時刻帯はディスクの保存点が覆うので再生可能範囲は縮まない。
    /// 格子サイズが一致しない場は拒否して false を返す（表示は継続）。
    pub fn push(&mut self, step: u64, time: f64, field: &OceanField) -> bool {
        let Some(entry) = self.entry_of(step, time, field) else { return false };
        // 新しいチェックポイントが保存された頃合いで索引を更新する。
        let interval = self.options.steps_per_checkpoint.max(1);
        if self.options.checkpoints_enabled && step / interval > self.last_scan_bucket {
            self.last_scan_bucket = step / interval;
            self.rescan_checkpoints(step);
        }
        self.ram.push_back(entry);
        while self.ram.len() > self.ram_capacity {
            self.ram.pop_front();
        }
        self.last_pushed_step = Some(step);
        self.rebuild_seek_table();
        true
    }

    fn entry_of(&self, step: u64, time: f64, field: &OceanField) -> Option<Entry> {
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
            return None;
        }
        Some(Entry {
            step,
            time,
            u: u.to_vec(),
            v: v.to_vec(),
            w: w.to_vec(),
            temperature: t.to_vec(),
            salinity: s.to_vec(),
        })
    }

    /// ディスクの保存点を索引し直す（計算前線以下・同一 run・同一 dt のみ）。
    fn rescan_checkpoints(&mut self, frontier_step: u64) {
        if !self.options.checkpoints_enabled {
            return;
        }
        let found = match scan_checkpoints(&self.options.output_root) {
            Ok(found) => found,
            Err(error) => {
                eprintln!("チェックポイント索引を更新できません: {error:#}");
                return;
            }
        };
        let mut refs: Vec<DiskRef> = Vec::new();
        for (path, metadata) in found {
            if metadata.step > frontier_step {
                continue; // 未計算（前回 run の残り）は載せない
            }
            if metadata.run_name != self.options.run_name {
                continue;
            }
            if (metadata.dt_seconds - self.options.dt_seconds).abs() >= f32::EPSILON {
                continue;
            }
            if !metadata.simulation_time_seconds.is_finite() || metadata.simulation_time_seconds < 0.0 {
                continue;
            }
            let state_path = path.join(&metadata.state_file);
            let bytes = std::fs::metadata(&state_path).map(|m| m.len()).unwrap_or(0);
            refs.push(DiskRef { step: metadata.step, time: metadata.simulation_time_seconds, state_path, bytes });
        }
        refs.sort_by_key(|r| r.step);
        refs.dedup_by_key(|r| r.step);
        // 索引が変わったら読み込みキャッシュを無効化する
        //（同名 step が新しい run の保存で上書きされている可能性がある）。
        let changed = refs.len() != self.checkpoints.len()
            || refs.iter().zip(&self.checkpoints).any(|(a, b)| a.step != b.step || a.bytes != b.bytes);
        if changed {
            self.disk_cache.clear();
        }
        self.checkpoints = refs;
    }

    /// 統合シーク表（pinned + ディスク + RAM）を step で整列して作り直す。
    /// 同一 step は Pinned > RAM > ディスクの順で優先する（ディスク IO 不要側）。
    fn rebuild_seek_table(&mut self) {
        let mut points: Vec<(u64, f64, Loc)> =
            Vec::with_capacity(self.ram.len() + self.checkpoints.len() + 1);
        if let Some(entry) = &self.pinned {
            points.push((entry.step, entry.time, Loc::Pinned));
        }
        for (index, entry) in self.ram.iter().enumerate() {
            points.push((entry.step, entry.time, Loc::Ram(index)));
        }
        for (index, disk) in self.checkpoints.iter().enumerate() {
            points.push((disk.step, disk.time, Loc::Disk(index)));
        }
        points.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.rank().cmp(&b.2.rank())));
        points.dedup_by(|a, b| a.0 == b.0);
        self.seek_times = points.iter().map(|p| p.1).collect();
        self.seek = points;
    }

    /// シーク可能な点数（保存点 + RAM + アンカーの統合）。
    pub fn len(&self) -> usize {
        self.seek.len()
    }

    /// シーク時刻の一覧（古い順・シーク解決用）。
    pub fn times(&self) -> &[f64] {
        &self.seek_times
    }

    pub fn first_time(&self) -> Option<f64> {
        self.seek_times.first().copied()
    }

    pub fn last_time(&self) -> Option<f64> {
        self.seek_times.last().copied()
    }

    /// 最後に追記した快照の step（快照間隔の判定用）。
    pub fn last_step(&self) -> Option<u64> {
        self.last_pushed_step
    }

    /// シーク点の (step, time)。
    pub fn meta(&self, index: usize) -> Option<(u64, f64)> {
        self.seek.get(index).map(|&(step, time, _)| (step, time))
    }

    /// シーク点がディスクの保存データか（パネルの「保存読込」表示用）。
    pub fn is_disk(&self, index: usize) -> bool {
        matches!(self.seek.get(index), Some((_, _, Loc::Disk(_))))
    }

    /// 1 快照あたりの RAM 保存バイト数（5 場 × f32）。
    pub fn bytes_per_entry(&self) -> usize {
        self.values_per_field * 5 * std::mem::size_of::<f32>()
    }

    /// おおよその RAM 使用量 [bytes]（直近リング + アンカー + 読込キャッシュ）。
    /// キャッシュは OceanField 丸ごと（境界forcing・座標を含む）なので約 3 倍で見積もる。
    pub fn memory_bytes(&self) -> usize {
        let entries = self.ram.len() + usize::from(self.pinned.is_some());
        entries * self.bytes_per_entry() + self.disk_cache.len() * self.bytes_per_entry() * 3
    }

    /// 直近 RAM リングの点数。
    pub fn ram_len(&self) -> usize {
        self.ram.len()
    }

    /// 直近 RAM リングの最古時刻（この時刻より過去は保存データから読む）。
    pub fn ram_start_time(&self) -> Option<f64> {
        self.ram.front().map(|entry| entry.time)
    }

    /// 索引しているチェックポイント点数。
    pub fn checkpoint_count(&self) -> usize {
        self.checkpoints.len()
    }

    /// チェックポイントの時刻一覧（タイムラインの保存点ティック用）。
    pub fn checkpoint_times(&self) -> Vec<f64> {
        self.checkpoints.iter().map(|disk| disk.time).collect()
    }

    /// チェックポイントのディスク使用量合計 [bytes]。
    pub fn checkpoint_bytes(&self) -> u64 {
        self.checkpoints.iter().map(|disk| disk.bytes).sum()
    }

    pub fn checkpoints_enabled(&self) -> bool {
        self.options.checkpoints_enabled
    }

    pub fn checkpoint_interval_steps(&self) -> u64 {
        self.options.steps_per_checkpoint
    }

    /// 保存ディレクトリ（パネルのデータ構造説明用）。
    pub fn checkpoint_dir(&self) -> PathBuf {
        self.options.output_root.join("checkpoints")
    }

    /// シーク点から表示用の `OceanField` を復元する（無損失）。
    /// RAM 点はテンプレート（実行中不変の座標・境界forcing）を共有。
    /// ディスク点は保存ファイルを読み込む（LRU キャッシュ経由）。
    pub fn reconstruct(&mut self, index: usize) -> Option<OceanField> {
        let &(step, _, loc) = self.seek.get(index)?;
        match loc {
            Loc::Pinned => self.pinned.as_ref().map(|entry| self.from_entry(entry)),
            Loc::Ram(index) => self.ram.get(index).map(|entry| self.from_entry(entry)),
            Loc::Disk(index) => self.load_disk(step, index),
        }
    }

    fn from_entry(&self, entry: &Entry) -> OceanField {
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
        field
    }

    /// 保存データから 1 場を所有値として読み込む（シーク確定用・LRU キャッシュ経由）。
    fn load_disk(&mut self, step: u64, index: usize) -> Option<OceanField> {
        if !self.ensure_disk_cached(step, index) {
            return None;
        }
        self.disk_cache.iter().find(|(cached, _)| *cached == step).map(|(_, field)| field.clone())
    }

    /// ディスク点を LRU キャッシュに確保する（clone しない・毎フレームの再生用）。
    ///
    /// キャッシュにあれば LRU を_touch_するだけ。無ければファイルを読んで入れる。
    /// ▶ 再生の時間補間は隣接2点を毎フレーム参照するので、ここで全场を clone
    /// すると ×16 再生時に描画が重くなる。キャッシュ内の場を不変借用して補間する。
    fn ensure_disk_cached(&mut self, step: u64, index: usize) -> bool {
        if let Some(position) = self.disk_cache.iter().position(|(cached, _)| *cached == step) {
            if let Some(entry) = self.disk_cache.remove(position) {
                self.disk_cache.push_back(entry);
            }
            return true;
        }
        let Some(disk) = self.checkpoints.get(index) else { return false };
        let path = disk.state_path.clone();
        match RestartReader::read(&path) {
            Ok(field) => {
                if field.velocity().u().as_slice().len() != self.values_per_field {
                    eprintln!("チェックポイントの格子サイズが一致しません: {}", path.display());
                    return false;
                }
                self.disk_cache.push_back((step, field));
                while self.disk_cache.len() > DISK_CACHE_CAPACITY {
                    self.disk_cache.pop_front();
                }
                true
            }
            Err(error) => {
                eprintln!("チェックポイントを読み込めません {}: {error:#}", path.display());
                false
            }
        }
    }

    /// 時刻 t の場を**時間補間**して `out` に書き込む（▶ 再生用・表示専用）。
    ///
    /// 履歴の隣接2快照を t で線形補間する。直近 RAM は細点（≈0.1 s）、
    /// 過去はディスク保存点（≈6 s）なので、補間がないと過去再生が
    /// 保存間隔ごとのコマ送りになる。補間は表示だけで、保存データ・
    /// ソルバーは一切変更しない。返り値は (floor 快照の step, ディスク由来か)。
    pub fn sample_into(&mut self, t: f64, out: &mut OceanField) -> Option<(u64, bool)> {
        if self.seek.is_empty() {
            return None;
        }
        let n = self.values_per_field;
        {
            let v = out.velocity();
            if v.u().as_slice().len() != n
                || v.v().as_slice().len() != n
                || v.w().as_slice().len() != n
                || out.temperature().field().as_slice().len() != n
                || out.salinity().field().as_slice().len() != n
            {
                return None;
            }
        }
        let t = t.clamp(self.seek_times[0], *self.seek_times.last().unwrap());
        // 隣接2点（floor / ceil）と補間係数 alpha を求める。
        let hi = self.seek_times.partition_point(|&x| x < t); // 最初の t 以上
        let (i0, i1, alpha) = if hi < self.seek_times.len() && self.seek_times[hi] == t {
            (hi, hi, 0.0_f64) // ちょうど快照点
        } else if hi >= self.seek_times.len() {
            (self.seek.len() - 1, self.seek.len() - 1, 0.0_f64)
        } else if hi == 0 {
            (0, 0, 0.0_f64)
        } else {
            let t0 = self.seek_times[hi - 1];
            let t1 = self.seek_times[hi];
            let a = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
            (hi - 1, hi, a.clamp(0.0, 1.0))
        };
        let (step0, _, loc0) = self.seek[i0];
        let (step1, _, loc1) = self.seek[i1];
        // ディスク点は先に LRU キャッシュへ確保する（毎フレームの全场 clone を避ける）。
        if let Loc::Disk(d) = loc0 {
            self.ensure_disk_cached(step0, d);
        }
        if i1 != i0 {
            if let Loc::Disk(d) = loc1 {
                self.ensure_disk_cached(step1, d);
            }
        }
        // 以降は self を不変借用して補間元スライスを取り出す（キャッシュ内を参照）。
        let s0 = self.loc_slices(loc0)?;
        let s1 = if i1 != i0 { self.loc_slices(loc1).unwrap_or(s0) } else { s0 };
        let a = if i1 != i0 { alpha as f32 } else { 0.0 };
        let vel = out.velocity_mut();
        lerp_slice(vel.u_mut().as_mut_slice(), s0.0, s1.0, a);
        lerp_slice(vel.v_mut().as_mut_slice(), s0.1, s1.1, a);
        lerp_slice(vel.w_mut().as_mut_slice(), s0.2, s1.2, a);
        lerp_slice(out.temperature_mut().field_mut().as_mut_slice(), s0.3, s1.3, a);
        lerp_slice(out.salinity_mut().field_mut().as_mut_slice(), s0.4, s1.4, a);
        let from_disk =
            matches!(loc0, Loc::Disk(_)) || (i1 != i0 && matches!(loc1, Loc::Disk(_)));
        Some((step0, from_disk))
    }

    /// シーク点の (u, v, w, T, S) スライス。RAM/アンカーは Entry、ディスクは LRU キャッシュ内。
    /// ディスク点は先に [`ensure_disk_cached`](Self::ensure_disk_cached) で確保しておく。
    fn loc_slices(&self, loc: Loc) -> Option<FieldSlices<'_>> {
        match loc {
            Loc::Pinned => {
                let e = self.pinned.as_ref()?;
                Some((e.u.as_slice(), e.v.as_slice(), e.w.as_slice(), e.temperature.as_slice(), e.salinity.as_slice()))
            }
            Loc::Ram(i) => {
                let e = self.ram.get(i)?;
                Some((e.u.as_slice(), e.v.as_slice(), e.w.as_slice(), e.temperature.as_slice(), e.salinity.as_slice()))
            }
            Loc::Disk(index) => {
                let step = self.checkpoints.get(index)?.step;
                let (_, f) = self.disk_cache.iter().find(|(cached, _)| *cached == step)?;
                let v = f.velocity();
                Some((
                    v.u().as_slice(),
                    v.v().as_slice(),
                    v.w().as_slice(),
                    f.temperature().field().as_slice(),
                    f.salinity().field().as_slice(),
                ))
            }
        }
    }
}

/// 1 快照の (u, v, w, T, S) スライス束（補間元）。
type FieldSlices<'a> = (&'a [f32], &'a [f32], &'a [f32], &'a [f32], &'a [f32]);

/// out = a + (b - a) * t（要素ごと・表示専用の時間補間）。
fn lerp_slice(out: &mut [f32], a: &[f32], b: &[f32], t: f32) {
    let n = out.len().min(a.len()).min(b.len());
    if t <= 0.0 {
        out[..n].copy_from_slice(&a[..n]);
    } else if t >= 1.0 {
        out[..n].copy_from_slice(&b[..n]);
    } else {
        for i in 0..n {
            out[i] = a[i] + (b[i] - a[i]) * t;
        }
    }
}

/// チェックポイント保存が無効なときの全履歴 RAM 予算内に収める快照間隔 [steps]。
///
/// `base_interval`（従来の steps_per_frame × 10）を下限に、
/// 総ステップ数を予算点数で割った間隔まで広げる。保存が有効なときは
/// 過去をディスクが覆うので、この調整は不要（RAM は直近リングで有界）。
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
    use s_sof::restart::RestartWriter;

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

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "sos-history-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// 本物と同じ形式のチェックポイント（restart.snc + metadata.json）を書く。
    fn write_checkpoint(root: &PathBuf, run: &str, dt: f32, step: u64, time: f64, field: &OceanField) {
        let dir = root.join("checkpoints").join(format!("step_{step:012}"));
        std::fs::create_dir_all(&dir).unwrap();
        RestartWriter::write(dir.join("restart.snc"), field).unwrap();
        let metadata = serde_json::json!({
            "format": "SOS-CHECKPOINT-1",
            "run_name": run,
            "step": step,
            "simulation_time_seconds": time,
            "dt_seconds": dt,
            "created_unix_seconds": 0_u64,
            "state_file": "restart.snc",
        });
        std::fs::write(dir.join("metadata.json"), serde_json::to_vec(&metadata).unwrap()).unwrap();
    }

    /// チェックポイントなし（全期間 RAM 保持フォールバック）の構成。
    fn ram_only() -> HistoryOptions {
        HistoryOptions {
            output_root: PathBuf::new(),
            run_name: String::new(),
            dt_seconds: 0.01,
            steps_per_checkpoint: 600,
            checkpoints_enabled: false,
            ram_budget_bytes: RAM_WINDOW_MEMORY_BUDGET_BYTES,
        }
    }

    fn disk_options(root: &PathBuf) -> HistoryOptions {
        HistoryOptions {
            output_root: root.clone(),
            run_name: "test".to_string(),
            dt_seconds: 0.01,
            steps_per_checkpoint: 600,
            checkpoints_enabled: true,
            ram_budget_bytes: RAM_WINDOW_MEMORY_BUDGET_BYTES,
        }
    }

    #[test]
    fn past_is_loaded_from_saved_checkpoints() {
        let root = temp_root("disk");
        // step 600（t=6 s）の保存データ。値 6.0 で識別できる場。
        write_checkpoint(&root, "test", 0.01, 600, 6.0, &field_with(6.0));
        // 再開 run: 計算前線は step 1200。保存点 600 は最初から索引される。
        let mut history = HistoryStore::new(&field_with(12.0), 1200, disk_options(&root)).unwrap();
        assert!(history.pin_start(0, 0.0, &field_with(0.0)));
        assert!(history.push(1200, 12.0, &field_with(12.0)));
        assert_eq!(history.times(), &[0.0, 6.0, 12.0], "アンカー + 保存点 + RAM");
        assert_eq!(history.checkpoint_count(), 1);
        // 過去（t=6 s）はディスクの保存データから復元される。
        assert!(history.is_disk(1));
        let restored = history.reconstruct(1).unwrap();
        assert!(restored.velocity().u().as_slice().iter().all(|&x| x == 6.0));
        assert!(restored.temperature().field().as_slice().iter().all(|&x| x == 21.0));
        // 2 回目はキャッシュから（同じ値）。
        let again = history.reconstruct(1).unwrap();
        assert!(again.velocity().u().as_slice().iter().all(|&x| x == 6.0));
        // アンカーと RAM はディスクではない。
        assert!(!history.is_disk(0));
        assert!(!history.is_disk(2));
        assert!(history.reconstruct(0).unwrap().velocity().u().as_slice().iter().all(|&x| x == 0.0));
        assert!(history.checkpoint_bytes() > 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_and_foreign_checkpoints_are_ignored() {
        let root = temp_root("stale");
        write_checkpoint(&root, "test", 0.01, 600, 6.0, &field_with(6.0));
        write_checkpoint(&root, "test", 0.01, 1200, 12.0, &field_with(12.0));
        write_checkpoint(&root, "other_run", 0.01, 1800, 18.0, &field_with(18.0)); // 他 run
        write_checkpoint(&root, "test", 0.02, 2400, 24.0, &field_with(24.0)); // dt 不一致
        // 計算前線 600 では 600 だけ。1200（未計算）は載せない。
        let mut history = HistoryStore::new(&field_with(6.0), 600, disk_options(&root)).unwrap();
        assert_eq!(history.checkpoint_count(), 1);
        assert_eq!(history.checkpoint_times(), vec![6.0]);
        // 計算が進むと新しい保存点が索引される。
        assert!(history.push(1200, 12.0, &field_with(12.0)));
        assert_eq!(history.checkpoint_times(), vec![6.0, 12.0]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ram_ring_evicts_fine_points_but_coverage_never_shrinks() {
        let root = temp_root("ring");
        write_checkpoint(&root, "test", 0.01, 100, 1.0, &field_with(1.0));
        let mut options = disk_options(&root);
        options.steps_per_checkpoint = 100;
        options.ram_budget_bytes = 480 * 4; // 小さい予算 → 最小点数 32
        let mut history = HistoryStore::new(&field_with(0.0), 0, options).unwrap();
        assert!(history.pin_start(0, 0.0, &field_with(0.0)));
        // 細点を 50 点追記（step 10..500）。リングは 32 点なので古い細点は溢れる。
        for i in 1..=50_u64 {
            assert!(history.push(i * 10, i as f64 * 0.1, &field_with(i as f32 * 0.01)));
        }
        assert_eq!(history.ram_len(), 32, "直近 RAM は予算内のリング");
        assert_eq!(history.first_time(), Some(0.0), "t=0 アンカーは残る");
        assert_eq!(history.last_time(), Some(5.0), "最新も残る");
        // 溢れた時刻帯（t=1.0 s）は保存データが覆う → 再生可能範囲は縮まない。
        let index = history.times().iter().position(|&t| t == 1.0).unwrap();
        assert!(history.is_disk(index), "RAM から溢れた点はディスクの保存点になる");
        let restored = history.reconstruct(index).unwrap();
        assert!(restored.velocity().u().as_slice().iter().all(|&x| x == 1.0));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn same_step_prefers_ram_over_disk() {
        let root = temp_root("dedup");
        write_checkpoint(&root, "test", 0.01, 100, 1.0, &field_with(1.0));
        let mut options = disk_options(&root);
        options.steps_per_checkpoint = 100;
        let mut history = HistoryStore::new(&field_with(1.0), 100, options).unwrap();
        assert!(history.push(100, 1.0, &field_with(1.0)));
        assert_eq!(history.times(), &[1.0], "同一 step は 1 点に統合");
        assert!(!history.is_disk(0), "RAM にあるならディスク IO はしない");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keeps_every_snapshot_when_checkpoints_disabled() {
        let base = field_with(0.0);
        let mut history = HistoryStore::new(&base, 0, ram_only()).unwrap();
        assert!(history.push(0, 0.0, &base));
        // 保存なしのフォールバックでは全点を RAM に保持する。
        for i in 1..=500_u64 {
            let field = field_with(i as f32 * 0.01);
            assert!(history.push(i * 61, i as f64 * 0.61, &field));
        }
        assert_eq!(history.len(), 501, "全点を保持（破棄なし）");
        assert_eq!(history.first_time(), Some(0.0));
        assert_eq!(history.last_step(), Some(500 * 61));
        assert!(history.times().windows(2).all(|w| w[0] < w[1]), "時刻は単調増加");
        let first = history.reconstruct(0).unwrap();
        assert_eq!(first.velocity().u().as_slice(), base.velocity().u().as_slice());
        assert!(history.reconstruct(501).is_none());
    }

    #[test]
    fn reconstruct_is_lossless_and_keeps_the_static_template() {
        let mut base = field_with(0.0);
        // 境界forcing（実行中不変）に非ゼロ値を入れてテンプレート保持を確認する。
        base.boundary_mut().west.u_mut().as_mut_slice().fill(1.25);
        let mut history = HistoryStore::new(&base, 0, ram_only()).unwrap();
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
        let mut history = HistoryStore::new(&base, 0, ram_only()).unwrap();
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

    #[test]
    fn replay_interpolates_between_ram_snapshots() {
        let base = field_with(0.0);
        let mut history = HistoryStore::new(&base, 0, ram_only()).unwrap();
        history.push(0, 0.0, &field_with(0.0));
        history.push(100, 1.0, &field_with(2.0));
        let mut out = field_with(99.0); // 任意の初期値（上書きされる）
        // t=0.5 は 0→2 の中間 → u=1, T=16, S=34.1。
        let (step, disk) = history.sample_into(0.5, &mut out).unwrap();
        assert_eq!(step, 0, "floor 快照の step");
        assert!(!disk);
        assert!(out.velocity().u().as_slice().iter().all(|&x| (x - 1.0).abs() < 1.0e-6));
        assert!(out.velocity().v().as_slice().iter().all(|&x| (x - 2.0).abs() < 1.0e-6));
        assert!(out.temperature().field().as_slice().iter().all(|&x| (x - 16.0).abs() < 1.0e-5));
        assert!(out.salinity().field().as_slice().iter().all(|&x| (x - 34.1).abs() < 1.0e-5));
        // 快照ちょうどはその点（補間なし）。
        let (step, _) = history.sample_into(1.0, &mut out).unwrap();
        assert_eq!(step, 100);
        assert!(out.velocity().u().as_slice().iter().all(|&x| (x - 2.0).abs() < 1.0e-6));
    }

    #[test]
    fn replay_interpolates_across_disk_and_ram() {
        let root = temp_root("replay-disk");
        write_checkpoint(&root, "test", 0.01, 600, 6.0, &field_with(6.0));
        let mut history = HistoryStore::new(&field_with(12.0), 1200, disk_options(&root)).unwrap();
        history.pin_start(0, 0.0, &field_with(0.0));
        history.push(1200, 12.0, &field_with(12.0));
        let mut out = field_with(0.0);
        // t=9 は保存点 6（ディスク）と RAM 12 の中間 → u=9・ディスク由来。
        let (step, disk) = history.sample_into(9.0, &mut out).unwrap();
        assert_eq!(step, 600);
        assert!(disk, "保存点を含む補間はディスク由来");
        assert!(out.velocity().u().as_slice().iter().all(|&x| (x - 9.0).abs() < 1.0e-6));
        // 保存点ちょうどはディスクからその値。
        let (step, disk) = history.sample_into(6.0, &mut out).unwrap();
        assert_eq!(step, 600);
        assert!(disk);
        assert!(out.velocity().u().as_slice().iter().all(|&x| (x - 6.0).abs() < 1.0e-6));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replay_clamps_to_available_range() {
        let base = field_with(0.0);
        let mut history = HistoryStore::new(&base, 0, ram_only()).unwrap();
        history.push(0, 0.0, &field_with(0.0));
        history.push(100, 1.0, &field_with(2.0));
        history.push(200, 2.0, &field_with(4.0));
        let mut out = field_with(0.0);
        // 範囲外は端にクランプ（先頭 / 末尾）。
        history.sample_into(-5.0, &mut out).unwrap();
        assert!(out.velocity().u().as_slice().iter().all(|&x| x == 0.0));
        history.sample_into(99.0, &mut out).unwrap();
        assert!(out.velocity().u().as_slice().iter().all(|&x| x == 4.0));
        // 空履歴は None。
        let mut empty = HistoryStore::new(&base, 0, ram_only()).unwrap();
        assert!(empty.sample_into(0.5, &mut out).is_none());
    }

    #[test]
    fn replay_disk_sampling_reuses_cache_without_growing_it() {
        // ▶ 再生は隣接2保存点を毎フレーム参照する。LRU キャッシュが効いて
        // いれば、同じ区間を何百フレーム再生してもキャッシュは増えず、値も安定。
        let root = temp_root("replay-cache");
        write_checkpoint(&root, "test", 0.01, 600, 6.0, &field_with(6.0));
        write_checkpoint(&root, "test", 0.01, 1200, 12.0, &field_with(12.0));
        let mut history = HistoryStore::new(&field_with(12.0), 1200, disk_options(&root)).unwrap();
        let mut out = field_with(0.0);
        for frame in 0..240 {
            let t = 6.0 + (frame as f64 / 240.0) * 6.0; // 6→12 s を往復せず前進
            let (step, disk) = history.sample_into(t, &mut out).unwrap();
            assert_eq!(step, 600);
            assert!(disk);
            let expected = t as f32; // u は時刻に比例（6→12）
            assert!(out.velocity().u().as_slice().iter().all(|&x| (x - expected).abs() < 1.0e-4));
            assert!(history.disk_cache.len() <= DISK_CACHE_CAPACITY, "キャッシュが上限を超えない");
        }
        // 2点だけ参照したのでキャッシュは 2 点（全场 clone の無駄が無い）。
        assert_eq!(history.disk_cache.len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replay_quarter_point_interpolation_is_linear() {
        let base = field_with(0.0);
        let mut history = HistoryStore::new(&base, 0, ram_only()).unwrap();
        history.push(0, 0.0, &field_with(0.0));
        history.push(100, 4.0, &field_with(8.0));
        let mut out = field_with(0.0);
        // t=1 は 0→4 s の 1/4 → u = 0 + (8-0)*0.25 = 2。
        history.sample_into(1.0, &mut out).unwrap();
        assert!(out.velocity().u().as_slice().iter().all(|&x| (x - 2.0).abs() < 1.0e-6));
        // t=3 は 3/4 → u = 6。
        history.sample_into(3.0, &mut out).unwrap();
        assert!(out.velocity().u().as_slice().iter().all(|&x| (x - 6.0).abs() < 1.0e-6));
    }
}
