# 表示領域の切り出し・湧昇解除モード・パネル文字の高精細化

すべて**表示専用**の変更。ソルバー・入力データ・境界条件は変更していない
（「実データに忠実」方針を維持）。

## 1. 表示領域（どこからどこまでだけ表示するか）

広い計算領域（lon 137.5–139.4 / lat 33.9–35.3）のうち、指定した経度帯・緯度帯
だけを表示できるようにした。シミュレーション表示中でもライブ変更できる。

- `crates/s-renderer/src/flow_display.rs`
  - `GeoRegion { lon: (f32,f32), lat: (f32,f32) }` を追加（既定は全世界）。
  - `FlowDisplayOptions.region` と `passes_geo(lon, lat, depth, w)` を追加。
    領域・深度バンド・湧昇抽出を AND で判定する。
- `crates/s-renderer/src/flow_generator.rs`
  - `TrailPoint` に経度・緯度を保持し、`vertices()` は線分・マーカーを
    `passes_geo` で描画時にフィルタ（モード切替同様、即時反映）。
  - `FlowParticleSystem::with_region(...)` で粒子の移動を領域に拘束。
    領域外へ出た粒子は開始点へ再配置（軌跡クリアでジャンプ線なし）。
- `apps/simulator/src/render.rs`
  - `band_seeds` が領域内のシードだけを選ぶ → 狭い領域でも流線密度が保たれる。
  - 領域変更は `particles_revision` を進め、粒子を再構築。
- `crates/s-renderer/src/section.rs`
  - `SectionOptions.region` を追加。断面カーテンの水平範囲を領域で切り出し、
    固定軸位置も領域内にクランプ。領域が軸と交差しなければカーテン無し。
- `crates/s-renderer/src/upwelling.rs`
  - `find_hotspots_within` / `vertical_w_profile_within` を追加。
    湧昇中心・w(z) プロファイルは領域内の水柱だけを集計。
    旧関数は全世界ラッパーとして互換維持。
- `apps/simulator/src/view_state.rs`
  - `display_lon` / `display_lat`、`set_region`（クランプ・順序整理・最小幅
    0.05°）、`reset_region`、`apply_region_center_half`、`region_active`。
  - 断面位置のクランプ・軸切替の再中心化は表示領域基準に変更。
- `apps/simulator/src/control_panel.rs`
  - 「表示領域（この範囲だけ表示）」セクション: 西端/東端/南端/北端スライダー、
    「全域」「中央半分」プリセット、切り出し中バッジ、シード本数表示。
- メイン窓ショートカット: **R = 全域表示**。

## 2. 湧昇解除モード（キー 0）

`ViewState::release_upwelling()` を追加。湧昇観察プリセットが変えた設定
（モード・鉛直強調・抽出しきい値・上昇のみ・中心マーカー・断面）だけを
通常へ戻す。**深度バンド・表示領域・流線本数などユーザーの独立設定は保持**。

- パネル: 「■ 湧昇を解除（通常表示へ戻す）」ボタン。
- メイン窓ショートカット: **0 = 湧昇解除**。
- 解除は粒子を再構築しない（`particles_revision` を進めない）。

## 3. パネル文字の高精細化（「文字が荒い」問題）

原因: `ControlPanel` が `ctx.set_pixels_per_point(...)` を呼んでおらず、
フォントアトラスが常に 1x でラスタライズされていた。Retina（scale factor 2）
では tessellate 時に 2x へ引き伸ばされるため、グリフがぼやけて荒く見えた。

修正（`apps/simulator/src/control_panel.rs`）:
- `new()` と `draw()` で `ctx.set_pixels_per_point(ppp)` を設定。
  フォントアトラスがネイティブ解像度で焼かれ、スケールファクタ変化にも追従。
- 文字サイズを少し拡大（Small 11 / Body 14 / Button 14 / Heading 17 /
  Monospace 12.5）して可読性を向上。
- フォント候補にヒラギノ角ゴシック W4 を追加（無ければ従来どおり W3）。
- サンプラーは従来どおり Linear（変更なし）。

## テスト（新規10件）

- flow_display: `geo_region_filters_points_and_full_region_passes_everything`
- flow_generator: `region_respawns_particle_at_origin_when_leaving` /
  `region_filter_hides_out_of_region_streamlines`
- upwelling: `hotspots_and_profile_respect_display_region`
- section: `region_crops_the_curtain_and_clamps_position`
- view_state: `region_is_ordered_clamped_and_bumps_revision_only_on_change` /
  `region_flows_into_display_and_section_options` /
  `section_position_clamps_to_display_region` /
  `center_half_preset_crops_the_middle` /
  `release_upwelling_restores_normal_display_but_keeps_user_settings`

期待値は Python で数値照合済み（見た目歩幅 0.15°/frame、138.425 > 138.4 で
再配置、領域内線分のみ 2 頂点、中央半分 137.975–138.925 / 34.25–34.95、
断面 fill 90 頂点、東側領域 3 セル/層・中心 1 件、など）。

## 限界

- 領域切り出しは表示用のフィルタ・シード再選定であり、計算領域は変わらない。
- 領域が完全に陸域の場合はシードが無く流線は表示されない（正しい挙動）。
- この編集環境には Rust/Metal が無く、コンパイル・実行は未確認
  （静的検証＋数値照合まで）。
