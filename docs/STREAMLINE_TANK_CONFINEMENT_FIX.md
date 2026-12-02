# 流線が「水槽の外へ流れ出る」問題の修正

## 症状

黒潮の流向（南側=西向き還流 / 東側=北向き流入）は実データどおり表示される
ようになったが、流線の軌道が水槽（描画されている海底地形の箱）の外側へ
流れ出るように見えた。特に海底斜面や伊豆半島などの陸地を流線が突き抜け、
地形の上に透けて描画されていた。

## 原因（仕様上のアーティファクト。物理データは変更しない）

1. **粒子表示が描画地形の水柱を拘束していなかった。**
   粒子の移動は粗い HYCOM 格子（24×35×16）の `coordinates.contains` と
   水平 bounds だけで判定していた。HYCOM の陸海マスクは 0.08°（約8km）
   格子の最近傍1点で決まるため、細かい GEBCO 地形（約400m格子）の海底斜面や
   陸地を解像しない。その結果、深度1000〜3750mの粒子が、描画上は海底より
   浅い領域や陸地の中へそのまま進入していた。

2. **流線パイプラインが `depth_compare: Always`（常に最前面）だった。**
   前回の「流線が見えない」修正で導入した Always は、海底に潜り込んだ
   流線や地形の裏側の流線まで地形の上に描いてしまう。これにより (1) の
   地下・陸地内線分が可視化され、「水槽の外を流れる」ように見えていた。

なお、海面は半透明で深度バッファに書き込まない（`depth_write_enabled: false`）
ため、海面が水中の流線を隠すことはない。

## 修正内容（可視化のみ。ソルバー・入力データは不変更）

### `crates/s-renderer/src/flow_generator.rs`

- **`Seafloor` サンプラーを追加。** 描画地形（GEBCO）と同じ経度・緯度軸で
  海底標高を双線形補間する。`is_water(lon, lat, depth)` が
  「海域（標高<0）かつ 深度が海面と海底の間（5mクリアランス込み）」を判定。
  昇順・降順どちらの軸にも対応。
- **`FlowParticleSystem::with_seafloor(...)` を追加。** 粒子を描画地形の
  水柱に拘束する。
  - 現在位置が水柱外なら開始点へ再配置（respawn）。
  - 次の位置だけでなく、**線分の内部3点（25/50/75%）**も検査し、
    海底斜面や狭い陸地をまたぐトンネリングを拒否。該当線分は描画せず、
    粒子は開始点へ戻して流線を供給し続ける（軌跡はクリアされ、
    境界を横切るジャンプ線は生じない）。
- 静的流線 `FlowGenerator` にも `generate_with_seafloor(...)` を追加し、
  同じ拘束を適用（既存 `generate` は拘束なしで委譲）。

### `crates/s-renderer/src/flow_pipeline.rs`

- 流線の深度テストを `Always` → **`LessEqual`** に戻した。
  海底地形が流線を正しく遮蔽し、水槽が固体として見える。
  海面は深度を書かないため水中の流線は隠れない。
  以前の「見えない」問題は軌跡がサブピクセル長だったことが原因で、
  見た目歩幅の正規化（格子幅の30%）で解決済みのため、Always は不要。

### `apps/simulator/src/render.rs`

- 地形から `Seafloor` を構築し、初期化・流線スライダー変更・時間シークの
  すべてで `make_particles(...)` 経由で同じ拘束を適用。

## 物理的な注記（データ忠実性の維持）

- **側方境界（西・南など）からの流出は実データどおりであり、正しい。**
  駿河湾南側の大蛇行期還流は西向きで、領域西端から流出する。これは
  「開放境界を持つ海域」であって閉じた水槽ではない。流線は境界面で
  途切れ（再配置）、境界を突き抜けて外へ描かれることはない。
- 今回の修正は「地形を突き抜ける／地形の上に透ける」という**表示上の
  アーティファクト**を取り除くものであって、流向や流速のデータは
  一切変更していない。

## 確認方法（Apple Silicon Mac 上で実行）

この編集環境には Rust / Metal がないため、コンパイル・実行は未確認。
以下で検証してください（行末コメントは付けない）:

```bash
cargo test -p s-renderer
cargo check --workspace
cargo run -p simulator -- --metal --fresh
```

期待される結果:
- 流線が海底斜面・陸地を突き抜けず、地形の手前（水柱の中）だけに描かれる。
- 地形の裏側の流線は地形に隠れ、水槽が固体として見える。
- 南側境界から湾口へ向かう流入、伊豆側沿いの湾内への入り込みは引き続き見える。
- `cargo test -p s-renderer` の拘束テスト
  （`particle_respawns_before_entering_land` ほか）が合格する。

## 限界

- 拘束は表示用の幾何処理であり、粒子の深度を海底に沿って滑らせる
  （terrain-following）ものではない。地形へ向かう流れはその場で打ち切る。
- 双線形補間と描画三角形メッシュの補間差は5mクリアランスと深度テストで
  吸収するが、急峻な斜面で数m規模の差が残る場合がある（深度テストが遮蔽）。
- 流速の大小は流線の長さでは表れない（見た目歩幅を一定に正規化している）。
  强弱は温度カラーで読む。`particle_speed_multiplier` で歩幅を調整可能。

## 追記: 上記修正に伴うビルドエラーの解消

水槽拘束の修正を入れる際に以下の不整合が生じ、`cargo test -p s-renderer` /
`cargo check --workspace` が失敗していた。いずれも解消済み。

1. **`crates/s-renderer/examples/terrain.rs` (E0061)**
   `GpuFlowMesh::update_vertices` は容量超過時にバッファを自動拡張するため
   署名が `(device, queue, vertices)` の3引数になっていたが、example 側が
   旧2引数 `(queue, vertices)` のままだった。
   → `gpu_flow.update_vertices(renderer.device(), renderer.queue(), &flow_vertices)`
   に修正。あわせて `async fn run()` に `#[allow(deprecated)]` を付与し、
   winit 0.30 の旧ブートストラップ警告を apps/simulator/src/render.rs と
   同じ方針で抑制（ApplicationHandler への移行は別リファクタ）。

2. **`apps/simulator/src/dataset.rs` (E0425)**
   `load_existing_sof` が `report_surface_flow_regime(&field)` を呼び出して
   いたが、関数本体が未定義だった。
   → 読み取り専用の表層流向レジーム診断を実装:
   - `summarize_surface_flow`: 表層(z=0)の有効セル（マスク済みの完全ゼロ
     セルを除外）から、南側1/4帯の平均 u/v と表層最強流の位置・流速を集計。
   - `regime_label`: 平均 u の符号で「西向き卓越（大蛇行期の還流と整合）」
     「東向き卓越（通常流路の向き）」「判定保留」をラベル化。
   - SOF 読み込み時に `[流向レジーム] ...` として1回だけ表示。
     **初期場を一切変更しない**（データ忠実性の維持）。
   - 単体テスト3件（西向き帯+北向きジェットの集計、ゼロセルが平均を
     希釈しないこと、軸不整合で None）を追加。

3. **`crates/s-renderer/src/flow_generator.rs` (dead_code 警告)**
   `Seafloor` の未使用フィールド `height` を削除（行幅 `width` と
   `elevation.len()` で足りる）。見た目歩幅の正規化で不要になった
   `dt_seconds` / `accepted_dt` は `let _ = ...` / `_accepted_dt` で
   明示的に無視し、unused 警告も解消。

### 再検証コマンド（行末コメントを付けずに実行）

```bash
cargo test -p s-renderer
cargo test -p s-field
cargo test -p s-cpu
cargo check --workspace
cargo run -p simulator -- --cpu --fresh
cargo run -p simulator -- --metal --fresh
```

起動時に `[流向レジーム] 南側帯 ... 平均 u=-0.26 ... → 西向き卓越（大蛇行期の還流と整合）`
の診断行が表示されれば、表示されている流向が HYCOM 快照由来であることの
確認になる（2019-09-04 スナップショット、大蛇行期）。
