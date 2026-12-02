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
}
