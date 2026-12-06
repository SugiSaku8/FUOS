//! 表層プランクトン（植物プランクトン P）の水平ヒートマップ。
//!
//! NPZ モデル（s-bio）の P 場を、指定深度の水平カーテンとして描く。
//! 湧昇域のブルームが表層流とどう対応するかを一目で把握するための
//! 表示専用オーバーレイ。既存の半透明 TriangleList パイプライン
//! （断面背景と同じ）でそのまま描ける `FlowVertex` を返す。
//!
//! ソルバー・入力データには一切影響しない。プランクトンは観測では
//! なく、海流に駆動されるモデル値である。

use crate::{
    coordinate::GeoConverter,
    flow::FlowVertex,
    flow_display::{plankton_color, GeoRegion},
    flow_generator::Seafloor,
};

use s_field::Coordinates;

/// 指定深度の表層 P ヒートマップ（TriangleList 頂点）を生成する。
///
/// `p_field` は [z][y][x] 配置（mmol/m³）。`depth_m` の最近傍モデル層を
/// 選び、海域かつ表示領域内の格子セルごとに1枚の四辺形（三角形2枚）を
/// 敷く。色は `plankton_color`（低い=暗青緑 → 高い=黄緑）。
pub fn build_plankton_surface_vertices(
    p_field: &[f32],
    coordinates: &Coordinates,
    converter: &GeoConverter,
    seafloor: Option<&Seafloor>,
    vertical_scale: f32,
    depth_m: f32,
    region: GeoRegion,
    reference_mmol: f32,
) -> Vec<FlowVertex> {
    let mut vertices = Vec::new();
    let nx = coordinates.width();
    let ny = coordinates.height();
    let nz = coordinates.depth_levels();
    if nx < 1 || ny < 1 || nz < 1 || p_field.len() < nx * ny * nz {
        return vertices;
    }
    let plane = nx * ny;
    // 最近傍モデル層。
    let iz = coordinates
        .depth()
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (**a - depth_m).abs().total_cmp(&(**b - depth_m).abs()))
        .map(|(i, _)| i)
        .unwrap_or(0);
    let vscale = if vertical_scale.is_finite() && vertical_scale > 0.0 {
        vertical_scale
    } else {
        5.0
    };
    let y = -depth_m.max(0.0) * vscale;

    let lon_step = mean_step(coordinates.longitude());
    let lat_step = mean_step(coordinates.latitude());
    let half_lon = lon_step * 0.5;
    let half_lat = lat_step * 0.5;

    for iy in 0..ny {
        let Some(lat) = coordinates.latitude_at(iy) else { continue };
        for ix in 0..nx {
            let Some(lon) = coordinates.longitude_at(ix) else { continue };
            if !region.contains(lon, lat) {
                continue;
            }
            if let Some(seafloor) = seafloor {
                if !seafloor.is_water(lon, lat, depth_m) {
                    continue;
                }
            }
            let p = p_field[iz * plane + iy * nx + ix];
            if !p.is_finite() {
                continue;
            }
            let color = plankton_color(p, reference_mmol);
            // セル中心の四辺形。表示領域で端をクランプする。
            let lon_w = (lon - half_lon).max(region.lon.0 as f64);
            let lon_e = (lon + half_lon).min(region.lon.1 as f64);
            let lat_s = (lat - half_lat).max(region.lat.0 as f64);
            let lat_n = (lat + half_lat).min(region.lat.1 as f64);
            if lon_w >= lon_e || lat_s >= lat_n {
                continue;
            }
            let sw = world_point(converter, lon_w, lat_s, y);
            let se = world_point(converter, lon_e, lat_s, y);
            let nw = world_point(converter, lon_w, lat_n, y);
            let ne = world_point(converter, lon_e, lat_n, y);
            for position in [sw, se, nw, se, ne, nw] {
                vertices.push(FlowVertex { position, color });
            }
        }
    }
    vertices
}

/// 複数層の P を「ボリューム」として 3D 表示する（全層カーテン）。
///
/// 深度バンド内の各モデル層に水平カーテンを敷き、その層の P 濃度で
/// 色分けする。`min_visible_mmol` 未満のセルは描かない（低濃度の水は
/// 透明に見せ、ブルームだけが実際の深さに浮かぶようにする）。これにより
/// 表層だけでなく亜表層・中層のブルームや沈降構造を立体的に観察できる。
/// 層数が多すぎるときは最大 16 層に間引く（表示専用・物理は不変）。
pub fn build_plankton_volume_vertices(
    p_field: &[f32],
    coordinates: &Coordinates,
    converter: &GeoConverter,
    seafloor: Option<&Seafloor>,
    vertical_scale: f32,
    depth_band: (f32, f32),
    region: GeoRegion,
    reference_mmol: f32,
    min_visible_mmol: f32,
) -> Vec<FlowVertex> {
    let mut vertices = Vec::new();
    let nx = coordinates.width();
    let ny = coordinates.height();
    let nz = coordinates.depth_levels();
    if nx < 1 || ny < 1 || nz < 1 || p_field.len() < nx * ny * nz {
        return vertices;
    }
    let plane = nx * ny;
    let vscale = if vertical_scale.is_finite() && vertical_scale > 0.0 {
        vertical_scale
    } else {
        5.0
    };
    let (shallow, deep) = (depth_band.0.min(depth_band.1), depth_band.0.max(depth_band.1));
    let mut layers: Vec<usize> = (0..nz)
        .filter(|&z| {
            let d = coordinates.depth()[z];
            d >= shallow && d <= deep
        })
        .collect();
    if layers.is_empty() {
        return vertices;
    }
    const MAX_LAYERS: usize = 16;
    if layers.len() > MAX_LAYERS {
        let n = layers.len();
        layers = (0..MAX_LAYERS).map(|i| layers[i * (n - 1) / (MAX_LAYERS - 1)]).collect();
    }
    let lon_step = mean_step(coordinates.longitude());
    let lat_step = mean_step(coordinates.latitude());
    let half_lon = lon_step * 0.5;
    let half_lat = lat_step * 0.5;
    let min_visible = min_visible_mmol.max(0.0);

    for iz in layers {
        let depth_m = coordinates.depth()[iz];
        let y = -depth_m.max(0.0) * vscale;
        for iy in 0..ny {
            let Some(lat) = coordinates.latitude_at(iy) else { continue };
            for ix in 0..nx {
                let Some(lon) = coordinates.longitude_at(ix) else { continue };
                if !region.contains(lon, lat) {
                    continue;
                }
                if let Some(seafloor) = seafloor {
                    if !seafloor.is_water(lon, lat, depth_m) {
                        continue;
                    }
                }
                let p = p_field[iz * plane + iy * nx + ix];
                if !p.is_finite() || p < min_visible {
                    continue;
                }
                let color = plankton_color(p, reference_mmol);
                let lon_w = (lon - half_lon).max(region.lon.0 as f64);
                let lon_e = (lon + half_lon).min(region.lon.1 as f64);
                let lat_s = (lat - half_lat).max(region.lat.0 as f64);
                let lat_n = (lat + half_lat).min(region.lat.1 as f64);
                if lon_w >= lon_e || lat_s >= lat_n {
                    continue;
                }
                let sw = world_point(converter, lon_w, lat_s, y);
                let se = world_point(converter, lon_e, lat_s, y);
                let nw = world_point(converter, lon_w, lat_n, y);
                let ne = world_point(converter, lon_e, lat_n, y);
                for position in [sw, se, nw, se, ne, nw] {
                    vertices.push(FlowVertex { position, color });
                }
            }
        }
    }
    vertices
}

fn world_point(converter: &GeoConverter, lon: f64, lat: f64, y: f32) -> [f32; 3] {
    let mut p = converter.geo_to_world(lon, lat);
    p[1] = y;
    p
}

fn mean_step(axis: &[f64]) -> f64 {
    if axis.len() < 2 {
        return 0.1;
    }
    let mut sum = 0.0;
    for pair in axis.windows(2) {
        sum += (pair[1] - pair[0]).abs();
    }
    sum / (axis.len() - 1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinate::GeoBounds;
    use s_field::Grid4D;

    fn coords() -> Coordinates {
        let grid = Grid4D::new([1, 2, 3, 3], [1.0, 100.0, 1.0, 1.0]);
        Coordinates::new(
            grid,
            vec![34.0, 34.5, 35.0],
            vec![138.0, 138.5, 139.0],
            vec![0.0, 500.0],
            vec![0.0],
        )
    }

    fn converter() -> GeoConverter {
        GeoConverter::new(GeoBounds::new(138.0, 139.0, 34.0, 35.0), 100_000.0)
    }

    fn deep_seafloor() -> Seafloor {
        Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 34.5, 35.0], &[-2000.0; 9]).unwrap()
    }

    #[test]
    fn uniform_p_covers_water_cells_with_one_color() {
        let p = vec![0.8_f32; 18];
        let vertices = build_plankton_surface_vertices(
            &p, &coords(), &converter(), Some(&deep_seafloor()), 5.0, 5.0,
            GeoRegion::full(), 1.0,
        );
        // 3×3 = 9 セル × 6 頂点。
        assert_eq!(vertices.len(), 54);
        assert_eq!(vertices.len() % 6, 0);
        let expected = plankton_color(0.8, 1.0);
        for vertex in &vertices {
            assert_eq!(vertex.color, expected);
            assert!((vertex.position[1] - (-25.0)).abs() < 1.0e-3, "curtain at 5 m × scale 5");
        }
    }

    #[test]
    fn land_cells_are_excluded() {
        let p = vec![0.8_f32; 18];
        let elevation = vec![
            -2000.0, -2000.0, -2000.0,
            -2000.0, 50.0, -2000.0,
            -2000.0, -2000.0, -2000.0,
        ];
        let seafloor =
            Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 34.5, 35.0], &elevation).unwrap();
        let vertices = build_plankton_surface_vertices(
            &p, &coords(), &converter(), Some(&seafloor), 5.0, 5.0, GeoRegion::full(), 1.0,
        );
        assert_eq!(vertices.len(), 8 * 6, "central land cell must be skipped");
    }

    #[test]
    fn region_crops_the_map() {
        let p = vec![0.8_f32; 18];
        let region = GeoRegion { lon: (138.4, 139.0), lat: (34.0, 35.0) };
        let vertices = build_plankton_surface_vertices(
            &p, &coords(), &converter(), Some(&deep_seafloor()), 5.0, 5.0, region, 1.0,
        );
        // 138.5 と 139.0 の2列のみ領域内 → 2×3 = 6 セル。
        assert_eq!(vertices.len(), 6 * 6);
        // 期待値は f32 の領域端から導く（138.4_f32 は 138.39999… であり、
        // f64 リテラル 138.4 とは約 6e-6 度ずれる。実装は f32 端にクランプする）。
        let x_west = converter().geo_to_world(region.lon.0 as f64, 34.5)[0];
        for vertex in &vertices {
            assert!(vertex.position[0] >= x_west - 1.0e-3, "map must stay inside region");
        }
    }

    #[test]
    fn volume_draws_blooms_at_their_actual_depth_and_hides_clear_water() {
        // coords(): nz=2 (0/500 m), ny=3, nx=3 → 18 セル。
        let mut p = vec![0.05_f32; 18];
        for i in 0..9 {
            p[i] = 0.8; // 表層のみブルーム
        }
        // min_visible=0.1 → 表層 9 セルだけ描画、深層の澄んだ水は透明。
        let vol = build_plankton_volume_vertices(
            &p, &coords(), &converter(), Some(&deep_seafloor()), 5.0,
            (0.0, 500.0), GeoRegion::full(), 1.0, 0.1,
        );
        assert_eq!(vol.len(), 9 * 6, "only the surface bloom is drawn");
        for v in &vol {
            assert!((v.position[1] - 0.0).abs() < 1.0e-3, "bloom curtain at surface");
        }
        // min_visible=0 → 両層描画（18 セル）。
        let all = build_plankton_volume_vertices(
            &p, &coords(), &converter(), Some(&deep_seafloor()), 5.0,
            (0.0, 500.0), GeoRegion::full(), 1.0, 0.0,
        );
        assert_eq!(all.len(), 18 * 6);
        // 深度バンドを表層だけにすると深層は描かない。
        let band = build_plankton_volume_vertices(
            &p, &coords(), &converter(), Some(&deep_seafloor()), 5.0,
            (0.0, 100.0), GeoRegion::full(), 1.0, 0.0,
        );
        assert_eq!(band.len(), 9 * 6);
        // 陸セルは除外。
        let elevation = vec![
            -2000.0, -2000.0, -2000.0,
            -2000.0, 50.0, -2000.0,
            -2000.0, -2000.0, -2000.0,
        ];
        let seafloor = Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 34.5, 35.0], &elevation).unwrap();
        let land = build_plankton_volume_vertices(
            &vec![0.8; 18], &coords(), &converter(), Some(&seafloor), 5.0,
            (0.0, 500.0), GeoRegion::full(), 1.0, 0.0,
        );
        assert_eq!(land.len(), 8 * 6 * 2, "central land column skipped on both layers");
    }
}

/// プランクトン場を粒子（PointList）として 3D 表示する。
///
/// 深度バンド内の各セルに、濃度に応じた色の粒子を配置する。
/// `min_visible_mmol` 未満のセルは描かない（低濃度の水は透明）。
/// 表層だけでなく亜表層・中層のブルームや沈降構造を、粒子の雲として
/// 立体的に観察できる。四辺形カーテンと違い、粒子が海流に流されている
/// ような動きを感じられる。
pub fn build_plankton_particle_vertices(
    p_field: &[f32],
    coordinates: &Coordinates,
    converter: &GeoConverter,
    seafloor: Option<&Seafloor>,
    vertical_scale: f32,
    depth_band: (f32, f32),
    region: GeoRegion,
    reference_mmol: f32,
    min_visible_mmol: f32,
) -> Vec<FlowVertex> {
    let mut vertices = Vec::new();
    let nx = coordinates.width();
    let ny = coordinates.height();
    let nz = coordinates.depth_levels();
    if nx < 1 || ny < 1 || nz < 1 || p_field.len() < nx * ny * nz {
        return vertices;
    }
    let plane = nx * ny;
    let vscale = if vertical_scale.is_finite() && vertical_scale > 0.0 {
        vertical_scale
    } else {
        5.0
    };
    let (shallow, deep) = (depth_band.0.min(depth_band.1), depth_band.0.max(depth_band.1));
    let layers: Vec<usize> = (0..nz)
        .filter(|&z| {
            let d = coordinates.depth()[z];
            d >= shallow && d <= deep
        })
        .collect();
    if layers.is_empty() {
        return vertices;
    }
    let min_visible = min_visible_mmol.max(0.0);

    for iz in layers {
        let depth_m = coordinates.depth()[iz];
        let y = -depth_m.max(0.0) * vscale;
        for iy in 0..ny {
            let Some(lat) = coordinates.latitude_at(iy) else { continue };
            for ix in 0..nx {
                let Some(lon) = coordinates.longitude_at(ix) else { continue };
                if !region.contains(lon, lat) {
                    continue;
                }
                if let Some(seafloor) = seafloor {
                    if !seafloor.is_water(lon, lat, depth_m) {
                        continue;
                    }
                }
                let p = p_field[iz * plane + iy * nx + ix];
                if !p.is_finite() || p < min_visible {
                    continue;
                }
                let color = plankton_color(p, reference_mmol);
                let position = world_point(converter, lon, lat, y);
                vertices.push(FlowVertex { position, color });
            }
        }
    }
    vertices
}

#[cfg(test)]
mod particle_tests {
    use super::*;
    use crate::coordinate::GeoBounds;
    use s_field::Grid4D;

    fn coords() -> Coordinates {
        let grid = Grid4D::new([1, 2, 3, 3], [1.0, 100.0, 1.0, 1.0]);
        Coordinates::new(
            grid,
            vec![34.0, 34.5, 35.0],
            vec![138.0, 138.5, 139.0],
            vec![0.0, 500.0],
            vec![0.0],
        )
    }

    fn converter() -> GeoConverter {
        GeoConverter::new(GeoBounds::new(138.0, 139.0, 34.0, 35.0), 100_000.0)
    }

    fn deep_seafloor() -> Seafloor {
        Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 34.5, 35.0], &[-2000.0; 9]).unwrap()
    }

    #[test]
    fn particle_vertices_place_one_point_per_cell() {
        let p = vec![0.8_f32; 18];
        let vertices = build_plankton_particle_vertices(
            &p, &coords(), &converter(), Some(&deep_seafloor()), 5.0,
            (0.0, 500.0), GeoRegion::full(), 1.0, 0.1,
        );
        // 2 層 × 9 セル = 18 頂点
        assert_eq!(vertices.len(), 18);
    }

    #[test]
    fn particle_vertices_exclude_low_concentration() {
        let mut p = vec![0.05_f32; 18];
        for i in 0..9 {
            p[i] = 0.8; // 表層のみブルーム
        }
        let vertices = build_plankton_particle_vertices(
            &p, &coords(), &converter(), Some(&deep_seafloor()), 5.0,
            (0.0, 500.0), GeoRegion::full(), 1.0, 0.1,
        );
        // 表層 9 セルだけ描画
        assert_eq!(vertices.len(), 9);
    }
}
