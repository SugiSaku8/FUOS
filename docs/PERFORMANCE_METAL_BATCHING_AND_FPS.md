# 性能改善: Metal バッチ化・スカラー輸送キャッシュ・FPS

対象ログ: `cargo run -p simulator -- --metal --fresh`（debug ビルド）で FPS ≈ 12、
シミュレーション時間 advances ≈ 2 step/s。目標: 描画 FPS ≈ 60。

## 診断

1. **テスト3件の失敗は物理バグではなくテスト期待値の精度問題。**
   - `rk4_follows_uniform_east_north_and_upward_velocity`:
     w=0.1 は f32 では 0.10000000149… 。深さ期待値をリテラル `49.0` にすると
     約 1.5e-8 ずれ、許容 1e-10 を超える。→ 期待値を `0.1_f32 as f64` から導出。
   - `particle_respawns_before_entering_land` / `particle_keeps_trail_in_deep_water`:
     開始点 `138.1_f32` は 138.1000061… で、リテラル 138.1 / 138.55 と約 6.1e-6 ずれる。
     → f32 で厳密な `138.125` を開始点にし、期待値を 138.125 / 138.575 に修正。
   - 実装（RK4・水槽拘束・再配置）は正しい。Python で数値照合済み。

2. **計算が遅い主因は CPU スカラー輸送の地形最近傍探索。**
   `engine.rs::scalar_rhs` が毎セル・毎ステップで GEBCO 軸（経度≈456点）を
   線形探索していた。13,440 セル × 456 × 4 pass ≈ 2,450万比較/step（debug）。
   → 地形と模型座標は実行中不変なので、起動時に1回だけ per-cell 海底標高を
     事前計算（`build_scalar_seabed`）し、ホットループは直接参照に変更。

3. **描画が遅い主因は debug ビルドの流速補間。**
   `VelocityField::sample_interpolated` が毎回 (a) 深度軸を f64 Vec に確保、
   (b) 軸全体の有限性・単調性検証、(c) 線形区間探索を行っていた。
   粒子 3600 × 5 サンプル/フレームで重い。→ 区間探索を二分探索化、
   深度は f32 軸を直接探索（`bracket_axis_f32`、確保なし）。
   検証は維持（契約不变）。Python で線形版と補間値が完全一致することを確認。

4. **Metal の CPU/GPU 同期回数。**
   各オペレータが `commit + wait_until_completed` を行い、1 step で約12回の
   往復があった。→ `MetalContext::set_batching/submit` を追加。 solver step 中は
   commit のみ（同一キューは順序実行）、最後の land_mask 直前に batching を解除して
   1回だけ待機。`sync_cpu_field` の読み戻しは完了済みデータを見る。
   単体オペレータ（examples/tests）は既定で待機するので従来どおり。

5. **ビルドプロファイル。**
   debug（opt-level 0）は数値ループが 10–30 倍遅い。ルート Cargo.toml に
   ホットなローカルクレート（s-field / s-renderer / simulator / s-metal / s-cpu）の
   dev opt-level=2 と release の thin-LTO を追加。最良は `--release`。

## 描画遅延システム（動作確認）

`render.rs` の `render_delay = 3s` は動作している。ワーカーが 100ms ごとに
スナップショットを publish し、`delay_queue` は `published_at.elapsed() >= 3s`
のものだけを表示に回す。ログの最初の FPS 行（実時間≈2s）が step 0 を示すのは、
まだ 3s 経過したスナップショットが無いため（正常）。表示 step が遅れて進むのは
計算自体が遅かったためで、本修正で計算も高速化する。`frame_interval = 10ms`
（最大100 FPS）は設定どおり。実 FPS は CPU 仕事量に律速されていた。

## 変更ファイル

- `crates/s-renderer/src/flow_generator.rs` — テスト期待値を f32 精度に整合。
- `crates/s-field/src/velocity.rs` — 二分探索 + `bracket_axis_f32`（確保削減）。
- `crates/s-metal/src/context.rs` — `set_batching` / `submit`。
- `crates/s-metal/src/{advection,coriolis,diffusion,bottom_drag,buoyancy,boundary,divergence,gradient_pressure,pressure,land_mask}.rs`
  — `commit+wait` を `context.submit` に置換（land_mask は最終同期を担う）。
- `crates/s-metal/src/solver.rs` — step をバッチ化（末尾で1回待機）。
- `apps/simulator/src/engine.rs` — `build_scalar_seabed` キャッシュ、輸送ループ軽量化。
- `Cargo.toml` — dev/release プロファイル。

## 確認コマンド（Mac 上・行末コメントなし）

```
cargo test -p s-renderer
cargo test -p s-field
cargo test -p s-cpu
cargo test -p simulator
cargo check --workspace
cargo run --release -p simulator -- --metal --fresh
```

debug で試す場合もホットクレートは opt-level=2 でビルドされる。

## 限界（正直に）

- この編集環境には Rust/Metal が無く、コンパイル・実行は未確認。静的検証と
  数値照合（Python）まで。実機での FPS 計測はユーザーにお願いする。
- 物理・データは変更していない。流向は引き続き HYCOM 快照が決定する。
- バッチ化は同一キューの順序実行に依存する。将来オペレータが CPU 読み戻しを
  step 内部で行う場合は、その直前に同期を入れること。

## 追記: E0308 コンパイルエラーの修正（CommandBuffer / CommandBufferRef）

バッチ化の初版で `MetalContext::submit` の引数を `&CommandBuffer`（所有型）と
定義したが、metal-rs の `CommandQueueRef::new_command_buffer()` が返すのは
借用型 `&CommandBufferRef` であり、所有型とは別の型。呼び出し側の
`context.submit(&command_buffer)` は `&&CommandBufferRef` となり、
`&CommandBuffer` へは変換できず 10 件の E0308 になった。

修正: `submit` の引数を `&CommandBufferRef` に変更（context.rs の1箇所）。
- `&&CommandBufferRef` の呼び出し側は `&T: Deref<Target = T>` により
  `&CommandBufferRef` へ自動変換されるため、10 の呼び出し側は変更不要。
- 所有型 `&CommandBuffer` を渡す場合は `CommandBuffer: Deref<Target = CommandBufferRef>`
  により同様に適合する。
- `land_mask.rs` は `command_buffer`（`&CommandBufferRef`）を直接渡す。

検証（静的 + 数値照合）:
- 10 呼び出し側すべてが `new_command_buffer()` の戻り値を渡していることを確認。
- バッチ中に CPU 読み戻しが無いことを確認（密度は CPU 常駐配列から計算、
  アップロードは `new_buffer_with_data` で即時コピー、`sync_cpu_field` は
  最終 land_mask の待機後）。圧力 Jacobi 80 反復は元から1コマンドバッファ。
- s-renderer テスト期待値を Python で再照合: RK4 深さ誤差 0.0（許容 1e-10）、
  見た目歩幅 0.15°/frame、3フレーム目の線分は 25% 点（138.4625°E, 海底 -103.75m）
  でクリアランス違反 → 開始点 138.125 へ再配置・軌跡クリア、深水では軌跡4点・
  138.575（誤差 2.8e-14、許容 1e-9）、マーカー込み最大 x=43200 < 46300。
- `examples/terrain.rs` の未使用 `mut`（gpu_particle_dots）を削除。
  マーカーは `vertices()` に含まれるためこのバッファは更新されない。

## 追記: 実機計測結果（release ビルド）とテスト期待値の修正

ユーザー実機（MacBook Air, `cargo run --release -p simulator -- --metal --fresh`）:

- **描画 FPS ≈ 60 で安定**（目標達成）。シミュレーションは 6001 step / 60.01 s を完走し、
  `final.sof` とチェックポイント（600 step ごと）を保存。
- 計算速度は約 200 step/s（修正前の debug 実行は約 3 step/s）。
- **描画遅延システムは動作確認済み**: 表示 step はワーカーより約 600 step（≈3 s）
  一定に遅れ、ワーカー終了（6001）後に表示が 6001 へ追いついて停止。
  起動直後の `step: 0` 表示は 3 s 未満のため正常。
- 終了後の FPS 表示ゆらぎ（29.6 → 93.1 など）は FPS カウンタの窓計算による
  表示上のアーティファクトで、物理・描画内容には影響しない。

### `terrain_clipping_uses_hycom_domain_and_preserves_row_major_values` の失敗

simulator のテストが初めて実行された今回、既存テストの期待値バグが顕在化した。
**実装（`clip_terrain_to_bounds`）は正しい。**

- 入力: lon=[137.0,137.5,138.0,138.5,139.0], lat=[33.0,33.5,34.0,34.5],
  elevation=-(0..20)（row-major, width=5）。窓 (137.5..138.5, 33.5..34.5)。
- 選択 index は x∈{1,2,3}, y∈{1,2,3}。よって正しい切り出しは
  `[-6,-7,-8, -11,-12,-13, -16,-17,-18]`（先頭 = -(1*5+1) = -6）。
- 旧期待値 `[-5,-6,-7, ...]` は列 0..2 の値で、テスト自身の
  `longitude == [137.5,138.0,138.5]` アサーション（こちらは合格していた）と
  内部矛盾していた。境界値 137.5/138.5/33.5/34.5 は f64 で厳密表現可能で、
  包含比較に丸め問題はない（Python で照合済み）。
- 修正: テスト期待値を正しい切り出しに変更し、index 計算のコメントを追加。
  実行時の地形クリップ・HYCOM 整合には一切影響しない（物理・データ不変）。

### 残りの警告（エラーではない）

- `apps/simulator/src/pipeline.rs::build` / `netcdf_pipeline.rs::is_configured` の
  dead-code 警告は本修正以前から存在するもの。未配線の代替パイプライン用で、
  実行パスには影響しない。
