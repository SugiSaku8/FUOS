# 海底地形ビュー（深度別カラー）と PNG 書き出し

スライド作成用に、**海底地形だけを深度別カラーで見られるモード**と、
**現在のメインビューを PNG に書き出す機能**を追加しました。どちらも表示専用で、
ソルバー・入力データ（GEBCO 標高 / HYCOM 快照）・境界条件は変更しません。

## 1. 海底地形のみビュー

コントロールパネルの「**海底地形ビュー（スライド用）**」セクション、または
メイン窓のキー **`B`** で切り替えます。有効にすると:

- 流線・粒子・海面・プランクトンヒートマップ・鉛直断面・湧昇中心マーカーなどの
  **動的オーバーレイをすべて隠し**、海底地形だけを描画します。
- 海底を**深度別カラー**で着色し、**陰影起伏（hillshade）**を付けて立体感を出します。
  駿河トラフの深い谷や大陸斜面が一目でわかります。

計算スレッドは裏で継続します（表示だけを切り替えるため）。

### 調整できる項目

| 項目 | 内容 |
|---|---|
| 深度カラー | 深海ブルー / ターコイズ / サーマル / グレースケール の4パレット |
| 深い端 | カラーランプの最深端 [m]。「自動」でデータ最大水深に追従、手動で任意値 |
| 陰影起伏 | 0–1 の強さ。スクリーン空間微分から幾何法線を求め光源で shading |
| 光の方位 / 仰角 | 光源の方向（度）。既定は北西 225°・仰角 45° |
| 等深線バンド | 深度が間隔の整数倍に近い画素をわずかに暗くする帯（間隔 50–1000 m） |
| 等深線（ライン） | 従来の等深線ラインを重ねる |
| 陸地 | ニュートラル（灰褐）/ 非表示 / 緑（従来） |
| 明色背景 | スライド・印刷向きの明るい背景（既定は濃紺） |

パネルには深度カラーの凡例（浅い→深い）と現在の最深端を表示します。

### 実装

- `crates/s-renderer/src/terrain_style.rs`（新規）: `TerrainStyle`（48 バイト Pod
  ユニフォーム・WGSL と 1:1）、`BathymetryPalette` / `LandStyle`、`TerrainStyleBuffer`。
  パレット stop は sRGB で定義し、凡例とシェーダーで共有。
- `crates/s-renderer/src/terrain.wgsl`: `@group(1)` にスタイルユニフォームを追加。
  深度ランプ＋等深線バンド＋陰影起伏。`mode==0` は従来のフラット配色（後方互換）。
  sRGB フレームバッファへ正しく出すため着色前に sRGB→linear 変換。
- `crates/s-renderer/src/pipeline.rs`: `with_extra_layouts()` で group 1 を追加。
- `crates/s-renderer/src/renderer.rs`: `set_terrain_style()` / `set_background()`。
- `apps/simulator/src/view_state.rs`: `BathymetryState` と `terrain_style()` /
  `scene_background()` / `terrain_only()` / `sync_bathymetry_depth()`。
- `apps/simulator/src/control_panel.rs`: `bathymetry_section()`。
- `apps/simulator/src/render.rs`: 地形のみモードではオーバーレイ生成をスキップし、
  毎フレーム `set_terrain_style` / `set_background` を適用。キー `B`。

## 2. PNG 書き出し（システム改良）

メイン窓のキー **`F`**、またはパネルの「**PNG 保存（スライド用）**」ボタンで、
現在のメインビューを PNG に保存します。

- 保存先: `runs/<case>/captures/sos_step<step>_<unixmillis>.png`
- 解像度: ウィンドウのネイティブ（Retina）解像度。スライドにそのまま使えます。
- 地形のみモードと組み合わせると、流線などの無いクリーンな海底地形図になります。
- 通常モードでも使えます（流線・断面などを含めた現在の絵を保存）。

### 実装

- `Renderer::capture_rgba()`: サーフェスと同じ解像度・フォーマットのオフスクリーン
  テクスチャ（`RENDER_ATTACHMENT | COPY_SRC`）へ同一シーンを描画し、
  `copy_texture_to_buffer` → `map_async` + `device.poll(PollType::Wait)` で読み戻す。
  行パディング（256 バイト境界）を除去し、BGRA サーフェスは RGBA へ変換。
- 描画パスは `encode_scene()` に共通化（画面描画とキャプチャで同一の絵）。
- `apps/simulator/src/render.rs::save_capture_png()`: `png` クレートで RGBA8 を保存。
- 依存追加: `apps/simulator` に `png = "0.17"`（純 Rust・システム依存なし）。

## 3. データ忠実性

- 地形のみモードは**表示専用**です。海底の標高データ（GEBCO）は変更せず、
  深度で色分けして陰影起伏を付けているだけです。
- 陰影起伏・等深線バンド・パレットはすべて可視化の選択であり、
  地形の形状や水深値を変えるものではありません。
- PNG は画面に見えているそのままの絵です（オフスクリーンへ同一シーンを描画）。

## 4. 検証（実機実行済み）

| 検証 | 結果 |
|---|---|
| `cargo test -p s-renderer` | 46/46 合格（terrain_style 6件＋WGSL 検証を含む） |
| `cargo test -p simulator` | 57/57 合格（bathymetry 5件を含む） |
| `cargo test -p s-field / s-cpu / s-bio` | 3 / 4 / 26 合格 |
| `cargo check --workspace --examples` | 成功（terrain example も新シェーダーでビルド） |
| `cargo build --release -p simulator` | 成功 |
| `terrain_wgsl_parses_and_validates` | naga で WGSL を解析・検証 → 合格（実行時コンパイルを保証） |

 WGSL の検証テストは `naga`（dev-dependency, `wgsl-in`）で `terrain.wgsl` を
解析・型検証します。これにより、GUI を起動せずにシェーダーが実行時に
コンパイルできることを確認しています。

## 5. 使い方

```bash
cargo run --release -p simulator -- --metal --fresh
```

1. パネルの「海底地形ビュー（スライド用）」で「地形のみ表示」をオン（またはキー `B`）。
2. パレット・陰影起伏・背景を好みに調整。
3. カメラを合わせてキー `F`（または PNG 保存ボタン）。
4. `runs/suruga_bay/captures/` の PNG をスライドに挿入。

## 6. 限界（正直に）

- この編集環境では GUI を起動しての目視確認はできていません（ブロックするため）。
  コンパイル・単体テスト・WGSL 検証・release ビルドまで実機で確認済みです。
- PNG はウィンドウの現在解像度です。任意の大型解像度へのレンダリングは未対応
  （必要ならオフスクリーン解像度を上げる次段階の改良が可能です）。
- 画像内に凡例テキストは描いていません（パネルの凡例を参照）。スライド側で
  深度スケールを付記してください。
