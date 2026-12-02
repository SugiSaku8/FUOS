use crate::{Grid4D, VelocityField};

/// 駿河湾へ流入する黒潮の簡易モデルを生成する。
///
/// 南側境界から北東方向へ流入し、北向き成分は湾口側（南側）で強く、
/// 北へ向かうほど減衰する。表層ほど強く、深度とともに減衰する。
///
/// 注意: これは観測値ではなく、ソースデータがないテスト・例題用の
/// 合成初期場である。実データがある場合はそちらを優先すること。
pub fn create_kuroshio(grid: Grid4D) -> VelocityField {
    let mut velocity = VelocityField::new(grid);

    // shape() は [depth, latitude, longitude] = [nz, ny, nx] を返す。
    let shape = velocity.shape();
    let nz = shape[0];
    let ny = shape[1];
    let nx = shape[2];

    let count = nx * ny * nz;
    let mut u = vec![0.0_f32; count];
    let mut v = vec![0.0_f32; count];
    let w = vec![0.0_f32; count];

    for z in 0..nz {
        // 表層ほど強い。
        let depth_factor = if nz > 1 { 1.0 - z as f32 / (nz - 1) as f32 } else { 1.0 };
        for y in 0..ny {
            // 南側（湾口）ほど強い流入。北向きほど減衰。
            let south_factor = if ny > 1 { 1.0 - y as f32 / (ny - 1) as f32 } else { 1.0 };
            for x in 0..nx {
                let index = z * nx * ny + y * nx + x;
                if index >= count {
                    continue;
                }
                // 東向き + 北向き = 北東向きの黒潮流入。
                u[index] = 0.8 * depth_factor * south_factor;
                v[index] = 0.4 * depth_factor * south_factor;
            }
        }
    }

    velocity.u_mut().replace(u);
    velocity.v_mut().replace(v);
    velocity.w_mut().replace(w);

    velocity
}
