//! 湧昇観察のための表示専用診断。
//!
//! - 湧昇中心（ホットスポット）: 鉛直流 w が最も強い上昇を示す水柱を検出し、
//!   3D ビューに「深海から上がる鉛直マーカー」として描く。
//! - 鉛直プロファイル w(z): 各モデル層の水平平均・最大上昇・最大下降を集計し、
//!   コントロールパネルのチャートで「どの深さで湧昇が卓越するか」を示す。
//!
//! どちらも入力快照の w を読むだけで、ソルバー・データは一切変更しない。

use crate::{
    coordinate::GeoConverter,
    flow::FlowVertex,
    flow_display::{vertical_color, GeoRegion},
    flow_generator::Seafloor,
};

use s_field::VelocityField;

/// 湧昇中心。水柱内で最大の上昇流を示した地点。
#[derive(Clone, Copy, Debug)]
pub struct UpwellingHotspot {
    pub longitude: f64,
    pub latitude: f64,
    /// 最大上昇流の深さ [m, 正が下向き]。
    pub depth_m: f32,
    /// その地点の鉛直流 [m/s, 正が上昇]。常に正。
    pub w_mps: f32,
}

/// 1モデル層の鉛直流統計（パネルの w(z) チャート用）。
#[derive(Clone, Copy, Debug, Default)]
pub struct LayerWStat {
    pub depth_m: f32,
    /// 海域セルの水平平均 w [mm/s]。
    pub mean_mm_s: f32,
    /// 層内の最大上昇 [mm/s]（≧0）。
    pub max_up_mm_s: f32,
    /// 層内の最大下降 [mm/s]（≦0）。
    pub max_down_mm_s: f32,
    /// 集計した海域セル数。
    pub water_cells: usize,
}

/// 深度バンド内で上昇流が強い水柱を上から順に探す。
///
/// 各 (lon, lat) 水柱についてバンド内で最大の上昇 w を取り、
/// w の強い順に並べる。隣接格子が同じ湧昇域を重複して埋めないよう、
/// 既選択の中心から `min_separation_deg`（度、経度は cos(lat) 補正）
/// 以上離れた水柱だけを選ぶ。陸域・海底以下のセルは除外する。
pub fn find_hotspots(
    velocity: &VelocityField,
    seafloor: Option<&Seafloor>,
    depth_band: (f32, f32),
    max_count: usize,
    min_separation_deg: f64,
) -> Vec<UpwellingHotspot> {
    find_hotspots_within(
        velocity,
        seafloor,
        depth_band,
        max_count,
        min_separation_deg,
        GeoRegion::full(),
    )
}

/// 表示領域（経度帯・緯度帯）を限定した湧昇中心検出。
/// 領域外の格子水柱は候補にしない。表示専用の診断。
pub fn find_hotspots_within(
    velocity: &VelocityField,
    seafloor: Option<&Seafloor>,
    depth_band: (f32, f32),
    max_count: usize,
    min_separation_deg: f64,
    region: GeoRegion,
) -> Vec<UpwellingHotspot> {
    let mut hotspots = Vec::new();
    if max_count == 0 {
        return hotspots;
    }
    let Some(coordinates) = velocity.coordinates() else {
        return hotspots;
    };
    let w = velocity.w().as_slice();
    let nx = coordinates.width();
    let ny = coordinates.height();

    let mut candidates: Vec<UpwellingHotspot> = Vec::new();
    for iy in 0..ny {
        let Some(lat) = coordinates.latitude_at(iy) else { continue };
        for ix in 0..nx {
            let Some(lon) = coordinates.longitude_at(ix) else { continue };
            if !region.contains(lon, lat) {
                continue;
            }
            let mut best: Option<UpwellingHotspot> = None;
            for (iz, &depth) in coordinates.depth().iter().enumerate() {
                if depth < depth_band.0 || depth > depth_band.1 {
                    continue;
                }
                if let Some(seafloor) = seafloor {
                    if !seafloor.is_water(lon, lat, depth) {
                        continue;
                    }
                }
                let Some(&value) = w.get(iz * nx * ny + iy * nx + ix) else { continue };
                if !value.is_finite() || value <= 0.0 {
                    continue;
                }
                if best.map_or(true, |b| value > b.w_mps) {
                    best = Some(UpwellingHotspot {
                        longitude: lon,
                        latitude: lat,
                        depth_m: depth,
                        w_mps: value,
                    });
                }
            }
            if let Some(b) = best {
                candidates.push(b);
            }
        }
    }

    candidates.sort_by(|a, b| b.w_mps.total_cmp(&a.w_mps));
    for candidate in candidates {
        if hotspots.len() >= max_count {
            break;
        }
        let cos_lat = candidate.latitude.to_radians().cos().abs().max(1.0e-6);
        let separated = hotspots.iter().all(|chosen: &UpwellingHotspot| {
            let dx = (candidate.longitude - chosen.longitude) * cos_lat;
            let dy = candidate.latitude - chosen.latitude;
            dx.hypot(dy) >= min_separation_deg
        });
        if separated {
            hotspots.push(candidate);
        }
    }
    hotspots
}

/// 各モデル層の鉛直流統計（水平平均・最大上昇・最大下降）。
///
/// 海域セルだけを集計するので、陸域のゼロセルが平均を薄めない。
pub fn vertical_w_profile(velocity: &VelocityField, seafloor: Option<&Seafloor>) -> Vec<LayerWStat> {
    vertical_w_profile_within(velocity, seafloor, GeoRegion::full())
}

/// 表示領域（経度帯・緯度帯）を限定した鉛直プロファイル。
/// 領域内の海域セルだけを集計する。表示専用の診断。
pub fn vertical_w_profile_within(
    velocity: &VelocityField,
    seafloor: Option<&Seafloor>,
    region: GeoRegion,
) -> Vec<LayerWStat> {
    let mut profile = Vec::new();
    let Some(coordinates) = velocity.coordinates() else {
        return profile;
    };
    let w = velocity.w().as_slice();
    let nx = coordinates.width();
    let ny = coordinates.height();

    for (iz, &depth) in coordinates.depth().iter().enumerate() {
        let mut sum = 0.0_f64;
        let mut count = 0_usize;
        let mut max_up = 0.0_f32;
        let mut max_down = 0.0_f32;
        for iy in 0..ny {
            let Some(lat) = coordinates.latitude_at(iy) else { continue };
            for ix in 0..nx {
                let Some(lon) = coordinates.longitude_at(ix) else { continue };
                if !region.contains(lon, lat) {
                    continue;
                }
                if let Some(seafloor) = seafloor {
                    if !seafloor.is_water(lon, lat, depth) {
                        continue;
                    }
                }
                let Some(&value) = w.get(iz * nx * ny + iy * nx + ix) else { continue };
                if !value.is_finite() {
                    continue;
                }
                sum += value as f64;
                count += 1;
                if value > max_up {
                    max_up = value;
                }
                if value < max_down {
                    max_down = value;
                }
            }
        }
        profile.push(LayerWStat {
            depth_m: depth,
            mean_mm_s: if count > 0 { (sum / count as f64 * 1000.0) as f32 } else { 0.0 },
            max_up_mm_s: max_up * 1000.0,
            max_down_mm_s: max_down * 1000.0,
            water_cells: count,
        });
    }
    profile
}

/// 湧昇中心の 3D マーカー（LineList 頂点）を生成する。
///
/// 各中心に「最大上昇流の深さからバンド上端へ上がる鉛直の矢印柱」を描く:
/// - 4本の鉛直線（どの角度からも見える束）
/// - 上端の矢じり4本
/// - 上端の八角形リング（到達面）
/// - 下端の十字（上昇の源の深さ）
/// 1中心あたり 18線分 = 36頂点。色は鉛直流カラー（暖色=上昇）。
pub fn build_hotspot_vertices(
    hotspots: &[UpwellingHotspot],
    converter: &GeoConverter,
    vertical_scale: f32,
    top_depth_m: f32,
    reference_mps: f32,
) -> Vec<FlowVertex> {
    let mut vertices = Vec::new();
    let vscale = if vertical_scale.is_finite() && vertical_scale > 0.0 {
        vertical_scale
    } else {
        5.0
    };
    let top = top_depth_m.max(0.0);
    let reference = reference_mps.max(1.0e-9);

    for hotspot in hotspots {
        if !hotspot.longitude.is_finite()
            || !hotspot.latitude.is_finite()
            || !hotspot.depth_m.is_finite()
            || !hotspot.w_mps.is_finite()
            || hotspot.depth_m <= top
        {
            continue;
        }
        let world = converter.geo_to_world(hotspot.longitude, hotspot.latitude);
        let (x, z) = (world[0], world[2]);
        let y_bottom = -hotspot.depth_m * vscale;
        let y_top = -top * vscale;
        // 弱い湧昇でもマーカーが灰に沈まないよう、色だけ下限を持たせる。
        let color = vertical_color(hotspot.w_mps.max(reference * 0.45), reference);
        let r = 350.0_f32;

        let mut line = |a: [f32; 3], b: [f32; 3]| {
            vertices.push(FlowVertex { position: a, color });
            vertices.push(FlowVertex { position: b, color });
        };

        // 鉛直の束（4本）。
        for (dx, dz) in [(r, 0.0), (-r, 0.0), (0.0, r), (0.0, -r)] {
            line([x + dx, y_bottom, z + dz], [x + dx, y_top, z + dz]);
        }
        // 矢じり（先端は上端）。
        let a = r * 2.0;
        for (dx, dz) in [(a, 0.0), (-a, 0.0), (0.0, a), (0.0, -a)] {
            line([x, y_top, z], [x + dx, y_top - a, z + dz]);
        }
        // 上端の八角形リング。
        let ring_r = r * 2.5;
        let mut previous: Option<[f32; 3]> = None;
        for k in 0..=8 {
            let angle = std::f32::consts::TAU * (k % 8) as f32 / 8.0;
            let point = [x + ring_r * angle.cos(), y_top, z + ring_r * angle.sin()];
            if let Some(q) = previous {
                line(q, point);
            }
            previous = Some(point);
        }
        // 源の深さの十字。
        line([x - r * 1.5, y_bottom, z], [x + r * 1.5, y_bottom, z]);
        line([x, y_bottom, z - r * 1.5], [x, y_bottom, z + r * 1.5]);
    }

    vertices
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinate::GeoBounds;
    use s_field::{Coordinates, Grid4D};

    /// 3×3×3 の場。上昇パッチ2つ:
    /// (138.5°E, 34.5°N) 500 m で +2.0 mm/s（最強）、1000 m で +1.5 mm/s。
    /// (139.0°E, 35.0°N) 500 m で +1.0 mm/s。
    fn patch_field() -> VelocityField {
        let grid = Grid4D::new([1, 3, 3, 3], [1.0, 500.0, 1.0, 1.0]);
        let coordinates = Coordinates::new(
            grid.clone(),
            vec![34.0, 34.5, 35.0],
            vec![138.0, 138.5, 139.0],
            vec![0.0, 500.0, 1000.0],
            vec![0.0],
        );
        let mut velocity = VelocityField::with_coordinates(grid, coordinates);
        velocity.w_mut().fill(0.0);
        let w = velocity.w_mut().as_mut_slice();
        w[1 * 9 + 1 * 3 + 1] = 0.002; // iz=1, iy=1, ix=1
        w[2 * 9 + 1 * 3 + 1] = 0.0015; // iz=2, iy=1, ix=1
        w[1 * 9 + 2 * 3 + 2] = 0.001; // iz=1, iy=2, ix=2
        velocity
    }

    fn converter() -> GeoConverter {
        GeoConverter::new(GeoBounds::new(138.0, 139.0, 34.0, 35.0), 100_000.0)
    }

    #[test]
    fn hotspots_are_ranked_by_upward_w() {
        let field = patch_field();
        let hotspots = find_hotspots(&field, None, (0.0, f32::MAX), 8, 0.1);
        assert_eq!(hotspots.len(), 2);
        assert_eq!(hotspots[0].w_mps, 0.002);
        assert_eq!(hotspots[0].depth_m, 500.0);
        assert!((hotspots[0].longitude - 138.5).abs() < 1.0e-9);
        assert_eq!(hotspots[1].w_mps, 0.001);
    }

    #[test]
    fn hotspots_respect_depth_band_and_count() {
        let field = patch_field();
        let deep = find_hotspots(&field, None, (600.0, f32::MAX), 8, 0.1);
        assert_eq!(deep.len(), 1);
        assert_eq!(deep[0].depth_m, 1000.0);
        assert_eq!(deep[0].w_mps, 0.0015);
        let top1 = find_hotspots(&field, None, (0.0, f32::MAX), 1, 0.1);
        assert_eq!(top1.len(), 1);
        assert_eq!(top1[0].w_mps, 0.002);
    }

    #[test]
    fn hotspots_keep_minimum_separation() {
        let field = patch_field();
        // 2中心の間隔は約 0.65°。しきい値 1.0° なら弱い方は選ばれない。
        let hotspots = find_hotspots(&field, None, (0.0, f32::MAX), 8, 1.0);
        assert_eq!(hotspots.len(), 1);
        assert_eq!(hotspots[0].w_mps, 0.002);
    }

    #[test]
    fn hotspots_exclude_land_columns() {
        let field = patch_field();
        let elevation = vec![
            -2000.0, -2000.0, -2000.0,
            -2000.0, 50.0, -2000.0,
            -2000.0, -2000.0, -2000.0,
        ];
        let seafloor =
            Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 34.5, 35.0], &elevation).unwrap();
        let hotspots = find_hotspots(&field, Some(&seafloor), (0.0, f32::MAX), 8, 0.1);
        assert_eq!(hotspots.len(), 1);
        assert!((hotspots[0].longitude - 139.0).abs() < 1.0e-9);
    }

    #[test]
    fn hotspot_markers_rise_from_source_depth_to_band_top() {
        let field = patch_field();
        let hotspots = find_hotspots(&field, None, (0.0, f32::MAX), 8, 0.1);
        let vertices = build_hotspot_vertices(&hotspots, &converter(), 5.0, 0.0, 0.002);
        assert_eq!(vertices.len(), hotspots.len() * 36);
        for pair in vertices.chunks_exact(2) {
            assert!(pair[0].color[0] > pair[0].color[2], "upwelling marker must be warm");
        }
        let min_y = vertices.iter().map(|v| v.position[1]).fold(f32::INFINITY, f32::min);
        let max_y = vertices.iter().map(|v| v.position[1]).fold(f32::NEG_INFINITY, f32::max);
        assert!(max_y.abs() < 1.0e-3, "ring must sit at the band top (surface)");
        assert!((min_y - (-2500.0)).abs() < 1.0e-3, "source cross at 500 m × scale 5");
        // バンド上端が源より深ければ描かない。
        let skipped = build_hotspot_vertices(&hotspots, &converter(), 5.0, 600.0, 0.002);
        assert!(skipped.is_empty());
    }

    #[test]
    fn profile_averages_only_water_cells() {
        let mut field = patch_field();
        field.w_mut().fill(0.001);
        let profile = vertical_w_profile(&field, None);
        assert_eq!(profile.len(), 3);
        for layer in &profile {
            assert!((layer.mean_mm_s - 1.0).abs() < 1.0e-3);
            assert!((layer.max_up_mm_s - 1.0).abs() < 1.0e-3);
            assert_eq!(layer.max_down_mm_s, 0.0);
            assert_eq!(layer.water_cells, 9);
        }
        // 中央を陸にすると海域セルは 8 になり、平均は陸のゼロを含まない。
        let elevation = vec![
            -2000.0, -2000.0, -2000.0,
            -2000.0, 50.0, -2000.0,
            -2000.0, -2000.0, -2000.0,
        ];
        let seafloor =
            Seafloor::from_axes(&[138.0, 138.5, 139.0], &[34.0, 34.5, 35.0], &elevation).unwrap();
        let masked = vertical_w_profile(&field, Some(&seafloor));
        for layer in &masked {
            assert_eq!(layer.water_cells, 8);
            assert!((layer.mean_mm_s - 1.0).abs() < 1.0e-3);
        }
    }

    #[test]
    fn profile_reports_downwelling_negative() {
        let mut field = patch_field();
        field.w_mut().fill(-0.001);
        let profile = vertical_w_profile(&field, None);
        for layer in &profile {
            assert!((layer.mean_mm_s - (-1.0)).abs() < 1.0e-3);
            assert_eq!(layer.max_up_mm_s, 0.0);
            assert!((layer.max_down_mm_s - (-1.0)).abs() < 1.0e-3);
        }
    }

    #[test]
    fn hotspots_and_profile_respect_display_region() {
        let field = patch_field();
        // 最強中心 (138.5, 34.5) だけを含まない東側領域。
        let east = GeoRegion { lon: (138.75, 139.0), lat: (34.0, 35.0) };
        let hotspots = find_hotspots_within(&field, None, (0.0, f32::MAX), 8, 0.1, east);
        assert_eq!(hotspots.len(), 1);
        assert!((hotspots[0].longitude - 139.0).abs() < 1.0e-9);
        assert_eq!(hotspots[0].w_mps, 0.001);

        // 領域内の海域セルは 3列×3行のうち 1列×3行 = 3 セル/層。
        let mut uniform = patch_field();
        uniform.w_mut().fill(0.001);
        let profile = vertical_w_profile_within(&uniform, None, east);
        assert_eq!(profile.len(), 3);
        for layer in &profile {
            assert_eq!(layer.water_cells, 3);
            assert!((layer.mean_mm_s - 1.0).abs() < 1.0e-3);
        }

        // 領域外だけの帯では中心もセルもゼロ。
        let outside = GeoRegion { lon: (130.0, 131.0), lat: (30.0, 31.0) };
        assert!(find_hotspots_within(&field, None, (0.0, f32::MAX), 8, 0.1, outside).is_empty());
        let empty = vertical_w_profile_within(&uniform, None, outside);
        for layer in &empty {
            assert_eq!(layer.water_cells, 0);
            assert_eq!(layer.mean_mm_s, 0.0);
        }
    }
}
