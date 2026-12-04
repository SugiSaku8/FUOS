# 実河道データ（表示専用）

`osm_channels.json` は陸地に描く河川の中心線（河口→上流、蛇行・分流を含む）。

- **出典**: © OpenStreetMap contributors（[ODbL 1.0](https://www.openstreetmap.org/copyright)）。
  Overpass API から `waterway=river` の relation（main_stream）と名前付き way を取得。
- **取得**: `cargo run -p simulator -- get --river-channels [--force]`
  （`render.river_channels_file` で保存先を変更可能。`--offline` で
  `target/overpass_river_channels.json` の生レスポンスから再処理）。
- **処理**: 端点グラフ＋河口からの最短経路で本流を抽出（ループ・往復なし）。
  小さなマッピング欠落（< ~400 m）は橋渡し。Douglas–Peucker で ~25 m まで簡略化。
- **描画**: 中心線を地形標高（GEBCO）にドレープした幅付きリボン＋岸線。
  幅は OSM `width` タグ優先、無ければ河川別の假定値で上流へ細る（表示専用の近似）。
  中心線形状そのものは改変しない。ソルバー・海洋入力データには一切影響しない。

ODbL の帰属表示として、このデータを用いた公開物には
「© OpenStreetMap contributors」の表記を含めてください。