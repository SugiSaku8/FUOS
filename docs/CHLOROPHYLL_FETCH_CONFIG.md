# 衛星クロロフィル取得の設定ファイル駆動化（HYCOM と同じ流儀）

## 概要

表層プランクトンの衛星観測アンカー（`docs/PLANKTON_OBSERVATION_ANCHOR.md`）で
使うクロロフィル CSV の**取得ロジックを、HYCOM の `get --hycom` と同じく
設定ファイル（`apps/simulator/config/simulator.json`）から切り替えられる**ようにした。

- 取得コマンド: `cargo run -p simulator -- get --chlorophyll [--force]`
- 設定セクション: `input.observations.chlorophyll`
- 実装: `apps/simulator/src/observation_pipeline.rs`（Rust/curl。Python 不使用）
- 取得は**表示専用の診断入力**。ソルバー・海流データ・境界条件は変更しない。

HYCOM との対応関係:

| | HYCOM | クロロフィル |
|---|---|---|
| 設定 | `input.netcdf`（`hycom_url` / `hycom_time` / `region`） | `input.observations.chlorophyll`（`erddap_url` / `time` / `region`） |
| 取得 | `get --hycom [--force]` | `get --chlorophyll [--force]` |
| 転送 | curl（NCSS） | curl（ERDDAP griddap CSV） |
| 再利用 | 既存ファイルは再利用、`--force` で再取得 | 同じ |
| 保存前検証 | NetCDF 解析 | SOS CSV をパーサでラウンドトリップ検証 |
| 一括実行 | `--all` が地形のみ存在時に自動取得 | `get --hycom --chlorophyll` の併用指定が可能 |

## 設定キー（`input.observations.chlorophyll`）

| キー | 既定値 | 役割 |
|---|---|---|
| `enabled` | `true` | `false` で取得・読み込みとも無効化 |
| `erddap_url` | CoastWatch `erdMH1chla8day` の griddap endpoint | 取得先データセット（`.csv` は付けない） |
| `variable` | `"chlorophyll"` | ERDDAP の変数 ID |
| `time` | なし（取得時必須） | 要求時刻（ISO-8601）。8日合成は合成の代表時刻 |
| `window` | なし | 合成期間などの注記（CSV メタデータとパネルに記録） |
| `region` | なし | 明示的な取得領域。未設定なら `input.netcdf.region` + `margin_deg` |
| `margin_deg` | `0.05` | `netcdf.region` から外側へ広げるマージン [度] |
| `file` | なし | SOS CSV の保存・読み込みパス（ワークスペース相対可）。未設定なら `<output.root>/observations/chl_<dataset>_<date>.csv` |
| `background_mg_m3` | `0.10` | 観測が得られない水柱のフォールバック クロロフィル [mg/m³]（仮定） |
| `nearest_radius_deg` | `0.75` | 雲ギャップを最近傍有効セルで補う半径 [度]（仮定） |
| `c_chl_g_g` | `50.0` | クロロフィル→窒素換算の C:Chl 比 [g/g]（仮定。Redfield C:N=106:16 と炭素原子量 12 から係数 50/12×16/106≈0.629 を導く。パネルの mg/m³ 併記もこの値に追従） |
| `doi` | なし | CSV メタデータに記録する DOI |

`time` / `erddap_url` / `variable` / `region` を変えれば、**コードを変更せずに
別のデータセット・時刻・領域へ切り替えられる**（例: デイリー
`erdMH1chla1day`、VIIRS の `erdVH2chla8day` など、ERDDAP の
`[time][latitude][longitude]` 次元順を持つ griddap データセット）。

## 起動時の読み込み順

1. `input.observations.chlorophyll` が未設定 → 従来どおり
   `runs/<case>/observations/chl_*.csv` の自動探索（後方互換）。
2. 設定あり・`enabled=true` → `file`（明示パス）を優先し、
   無ければ自動命名パス、それも無ければ自動探索にフォールバック。
3. `enabled=false` → 観測なし（純 NPZ モデル）。

## データの忠実性

- **サーバーが返した座標・値の文字列をそのまま保存する**（丸め・改変なし）。
  欠測は `NaN` のまま保持し、IDW/最近傍補完は読み込み側のサンプル時のみ。
- クエリ URL の座標は**小数4桁へ丸めて表記する**（`coord_text`）。
  `region + margin_deg` の加算で乗る `35.349999999999994` のような
  浮動小数点ノイズの整形であり、ERDDAP は最近傍格子点へスナップするため
  取得結果には影響しない（実ダウンロードで丸め前後の同一性を確認済み）。
- 変換した SOS CSV は保存前に `s_bio::ChlObservation::from_sos_csv` で
  ラウンドトリップ検証する。矩形格子でない・複数時刻混在・重複座標はエラー。
- HTTP エラー時はサーバー応答の先頭をエラーメッセージに含める
  （データセット ID・時刻・領域の確認を促す）。

## 検証（2026-12-01・実機実行）

- `cargo test -p simulator`: **52/52 合格**
  （設定パース・検証・領域マージン・出力パス・CSV 変換・URL エンコード・
  URL 座標丸め・暦変換のテストを含む）。
- `get --chlorophyll`（再利用パス）: 37×49 セル・有効率 56.1% を確認。
- `get --chlorophyll --force`（**実ダウンロード**）: 整形済み URL
  `...%5B(33.85):(35.35)%5D%5B(137.45):(139.45)%5D` で CoastWatch から
  取得成功。丸め前のノイズ URL と同一の 37×49・56.1% を保存。

## 正直な限界

- 8日合成は快照時刻ぴったりの観測ではない（期間・アンカー率を UI に常時表示）。
- クロロフィルはバイオマスの proxy。表層のみ観測で、以深プロファイル・
  C:Chl 比・雲補完は仮定（`docs/PLANKTON_OBSERVATION_ANCHOR.md` 参照）。
- ERDDAP の次元順が `[time][latitude][longitude]` でないデータセット
  （例: 深度付き BGC リアナリシス）は現状のクエリ生成では扱えない。
  Copernicus Marine 等の 3D BGC 対応は次段階の候補。
