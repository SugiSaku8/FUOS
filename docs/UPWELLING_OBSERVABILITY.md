# 湧昇観察の強化（Upwelling Observability）

## 目的

「深海から水が上がる湧昇」を、色分けだけでなく **空間的な位置・深さ・強さ** まで
一目で把握できるようにする。すべて **表示専用** で、ソルバー・入力データ・境界条件は
一切変更しない（「実データに忠実」方針を維持）。

## 追加した機能

### 1. 湧昇中心マーカー（3D）
- `crates/s-renderer/src/upwelling.rs`
  - `find_hotspots(...)`: 深度バンド内で上昇流 w が強い水柱を検出し、強い順にランク。
    隣接格子の重複を避けるため最小間隔（0.15°、経度は cos(lat) 補正）で間引く。
    陸域・海底以下のセルは除外。
  - `build_hotspot_vertices(...)`: 各中心に「源の深さからバンド上端へ上がる鉛直の矢印柱」
    （4本の鉛直線＋矢じり＋上端八角形リング＋源の十字）を描く。1中心 36 頂点。
- パネル: 「湧昇中心マーカーを3D表示」チェック＋「中心の数」スライダー（1–24）。
- パネル: **湧昇中心 TOP リスト**（経度・緯度・深さ・+mm/s）。各行の「断面」ボタンで
  その中心に断面を合わせられる（`ViewState::focus_section_on`）。

### 2. 断面背景ヒートマップ
- `crates/s-renderer/src/section.rs` の `build_section_fill_vertices(...)`:
  w / 水温 / 流速の面内分布を **半透明の TriangleList カーテン** として描く。
  四隅すべてが水柱のセルだけ描画。矢印だけでは拾えない湧昇・下降の空間構造が見える。
- `crates/s-renderer/src/section_fill.wgsl`: アルファ 0.55 の専用シェーダー。
- `Renderer::render_with_overlays(...)`: 断面背景（TriangleList）→断面矢印→湧昇マーカー
  の順で描画。既存 `render_with_section` / `render_with_ocean_and_particles` は互換維持。
- パネル: 「背景ヒートマップ」チェック（`SectionState.fill`、既定オン）。

### 3. w(z) 鉛直プロファイルチャート
- `upwelling::vertical_w_profile(...)`: 各モデル層の海域セル水平平均・最大上昇・最大下降。
- パネル: 横棒チャート（太線=平均、細線=最大上昇/下降、青帯=深度バンド）。
  層にカーソルを合わせると数値をツールチップ表示。「どの深さで湧昇が卓越するか」が定量でわかる。

### 4. 起源深度モード（キー `5`）
- `FlowColorMode::OriginDepth` / `ViewMode::Origin` / `flow_display::origin_depth_color(...)`:
  粒子の **開始点の深さ** で色を固定（浅い=黄 → 深い=紫）。
  深い起源（紫）の軌跡が浅い層まで上がって見えれば、それが湧昇の直接の証拠。
- `TrailPoint.origin_depth_m` を保持し、描画時に色分け（ライブ切替可）。

### 5. ワンクリック「湧昇観察を開始」プリセット
- `ViewState::apply_upwelling_preset(max_up_mm_s, hotspot)`:
  湧昇モード＋鉛直強調50×＋**データ依存の抽出しきい値**（最大上昇の30%、0.05–5 mm/s に
  クランプ）＋上昇のみ＋中心マーカー＋最強中心への断面（背景ヒートマップ付き）を一括設定。
  しきい値がデータに追従するので、弱い湧昇でも流線が消えない。

## 変更ファイル
- `crates/s-renderer/src/upwelling.rs`（新規）
- `crates/s-renderer/src/section_fill.wgsl`（新規）
- `crates/s-renderer/src/section.rs`（`section_frame` 共通化＋背景ヒートマップ）
- `crates/s-renderer/src/flow_display.rs`（起源深度カラー）
- `crates/s-renderer/src/flow_generator.rs`（軌跡点に起源深度）
- `crates/s-renderer/src/renderer.rs`（`render_with_overlays`＋2パス）
- `crates/s-renderer/src/lib.rs`（エクスポート）
- `apps/simulator/src/view_state.rs`（Origin モード・プリセット・統計拡張）
- `apps/simulator/src/control_panel.rs`（TOP リスト・プロファイル・各トグル）
- `apps/simulator/src/render.rs`（配線・キー5）

## テスト
- `upwelling`: ランク順・深度バンド・最小間隔・陸域除外・マーカー幾何・プロファイル平均（7件）。
- `section`: 背景ヒートマップの水域限定・2層要件（2件）。
- `flow_display`: 起源深度ランプ（1件）。
- `flow_generator`: 起源色が開始点深度に固定される（1件）。
- `view_state`: Origin マッピング・プリセット・しきい値クランプ・断面フォーカス（4件）。

## 確認方法（Mac 上・行末コメントなし）
```bash
cargo test -p s-renderer
cargo test -p simulator
cargo check --workspace
cargo run --release -p simulator -- --metal --fresh
```
期待される見え方:
- パネル「▶ 湧昇観察を開始」を押すと、湧昇モード・中心マーカー・最強中心への断面が一度に立つ。
- 3D ビューに深海から上がる暖色の矢印柱（湧昇中心）が現れる。
- 断面に半透明のヒートマップが敷かれ、上向き矢印（湧昇）の空間構造が見える。
- w(z) チャートで湧昇が卓越する深さがわかり、深度バンドを狭めるとその帯だけ表示される。
- キー `5`（起源）で、深い起源の紫い軌跡が浅層へ上がる様子が見える。

## 正直な限界
- この編集環境には Rust/Metal がなく、コンパイル・実行は未確認（静的検証＋数値照合まで）。
- 湧昇中心・プロファイル・断面は入力快照の w を読む **診断** であり、予報精度を変えるものではない。
- 中心検出は格子水柱単位の最大 w に基づくため、隣接する広い湧昇域は最小間隔で代表点に間引かれる。
- 鉛直強調・抽出は表示のみ。w の物理値は変わらない。
