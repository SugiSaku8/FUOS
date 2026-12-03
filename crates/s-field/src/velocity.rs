//! Velocity field.

use crate::{Coordinates, Grid4D, ScalarField};

/// 3次元流速場.
///
/// Components:
///
/// u : east-west velocity
/// v : north-south velocity
/// w : vertical velocity
///
#[derive(Clone, Debug)]
pub struct VelocityField {
    grid: Grid4D,

    coordinates: Option<Coordinates>,

    u: ScalarField<f32>,

    v: ScalarField<f32>,

    w: ScalarField<f32>,
}

impl VelocityField {
    /// Creates empty velocity field.
    pub fn new(grid: Grid4D) -> Self {
        Self {
            u: ScalarField::zeros(grid.clone()),

            v: ScalarField::zeros(grid.clone()),

            w: ScalarField::zeros(grid.clone()),

            coordinates: None,

            grid,
        }
    }

    /// Creates velocity field with coordinates.
    pub fn with_coordinates(grid: Grid4D, coordinates: Coordinates) -> Self {
        Self {
            u: ScalarField::zeros(grid.clone()),

            v: ScalarField::zeros(grid.clone()),

            w: ScalarField::zeros(grid.clone()),

            coordinates: Some(coordinates),

            grid,
        }
    }

    #[inline]
    pub fn grid(&self) -> &Grid4D {
        &self.grid
    }

    #[inline]
    pub fn shape(&self) -> [usize; 3] {
        [self.grid.depth(), self.grid.height(), self.grid.width()]
    }

    /// Returns grid spacing.

    #[inline]

    pub fn spacing(&self) -> [f32; 4] {
        self.grid.spacing()
    }

    #[inline]
    pub fn coordinates(&self) -> Option<&Coordinates> {
        self.coordinates.as_ref()
    }

    #[inline]
    pub fn coordinates_mut(&mut self) -> Option<&mut Coordinates> {
        self.coordinates.as_mut()
    }

    #[inline]
    pub fn set_coordinates(&mut self, coordinates: Coordinates) {
        self.coordinates = Some(coordinates);
    }

    #[inline]
    pub fn u(&self) -> &ScalarField<f32> {
        &self.u
    }

    #[inline]
    pub fn v(&self) -> &ScalarField<f32> {
        &self.v
    }

    #[inline]
    pub fn w(&self) -> &ScalarField<f32> {
        &self.w
    }

    #[inline]
    pub fn u_mut(&mut self) -> &mut ScalarField<f32> {
        &mut self.u
    }

    #[inline]
    pub fn v_mut(&mut self) -> &mut ScalarField<f32> {
        &mut self.v
    }

    #[inline]
    pub fn w_mut(&mut self) -> &mut ScalarField<f32> {
        &mut self.w
    }

    /// Borrow the three components simultaneously as disjoint mutable refs.
    ///
    /// This lets a caller hold mutable slices of u, v and w at the same time
    /// (e.g. when applying river momentum sources) without tripping the borrow
    /// checker on repeated `u_mut()` / `v_mut()` calls.
    #[inline]
    pub fn components_mut(
        &mut self,
    ) -> (&mut ScalarField<f32>, &mut ScalarField<f32>, &mut ScalarField<f32>) {
        (&mut self.u, &mut self.v, &mut self.w)
    }

    /// Returns velocity by linear index.
    pub fn velocity_at_index(&self, time: usize, index: usize) -> Option<[f32; 3]> {
        Some([
            *self.u.time_slice(time)?.get(index)?,
            *self.v.time_slice(time)?.get(index)?,
            *self.w.time_slice(time)?.get(index)?,
        ])
    }

    /// Returns velocity by grid index.
    pub fn velocity(&self, time: usize, x: usize, y: usize, z: usize) -> Option<[f32; 3]> {
        if x >= self.grid.width() || y >= self.grid.height() || z >= self.grid.depth() {
            return None;
        }

        let index = z * self.grid.width() * self.grid.height() + y * self.grid.width() + x;

        self.velocity_at_index(time, index)
    }

    /// Samples velocity from physical coordinates.
    ///
    /// Coordinates:
    ///
    /// longitude
    /// latitude
    /// depth
    ///
    pub fn sample(&self, longitude: f64, latitude: f64, depth: f32, time: f64) -> Option<[f32; 3]> {
        let coord = self.coordinates.as_ref()?;

        let x = coord.nearest_longitude(longitude);

        let y = coord.nearest_latitude(latitude);

        let z = coord.nearest_depth(depth);

        let t = coord.nearest_time(time);

        self.velocity(t, x, y, z)
    }
    /// Samples velocity using 4D multilinear interpolation.
    ///
    /// Interpolates across longitude, latitude, depth, and time.
    ///
    /// Returns None when:
    /// - Spatial coordinates are outside the dataset.
    /// - The requested time is outside the available time range.
    /// - Coordinates are invalid or non-monotonic.
    /// - A required velocity value is non-finite.
    pub fn sample_interpolated(
        &self,
        longitude: f64,
        latitude: f64,
        depth: f32,
        time: f64,
    ) -> Option<[f32; 3]> {
        let coord = self.coordinates.as_ref()?;

        if !longitude.is_finite()
            || !latitude.is_finite()
            || !depth.is_finite()
            || !time.is_finite()
        {
            return None;
        }

        if !coord.contains(longitude, latitude, depth) {
            return None;
        }

        // Find the two surrounding grid indices on each axis.
        let (x0, x1, wx) = bracket_axis(coord.longitude(), longitude)?;

        let (y0, y1, wy) = bracket_axis(coord.latitude(), latitude)?;

        let (z0, z1, wz) = bracket_axis_f32(coord.depth(), depth as f64)?;

        // A single time slice represents a time-independent field.
        let (t0, t1, wt) = if coord.time_steps() == 1 {
            (0, 0, 0.0)
        } else {
            bracket_axis(coord.time(), time)?
        };

        let xs = [(x0, 1.0 - wx), (x1, wx)];
        let ys = [(y0, 1.0 - wy), (y1, wy)];
        let zs = [(z0, 1.0 - wz), (z1, wz)];
        let ts = [(t0, 1.0 - wt), (t1, wt)];

        let mut result = [0.0_f64; 3];

        for &(t, tw) in &ts {
            for &(z, zw) in &zs {
                for &(y, yw) in &ys {
                    for &(x, xw) in &xs {
                        let weight = tw * zw * yw * xw;

                        // Avoid reading unnecessary corners when a query
                        // lies exactly on a grid coordinate.
                        if weight == 0.0 {
                            continue;
                        }

                        let velocity = self.velocity(t, x, y, z)?;

                        for component in 0..3 {
                            let value = velocity[component];

                            if !value.is_finite() {
                                return None;
                            }

                            result[component] += value as f64 * weight;
                        }
                    }
                }
            }
        }

        let interpolated = [result[0] as f32, result[1] as f32, result[2] as f32];

        if interpolated.iter().all(|value| value.is_finite()) {
            Some(interpolated)
        } else {
            None
        }
    }

    /// Clears all velocity values.
    pub fn clear(&mut self) {
        self.u.fill(0.0);

        self.v.fill(0.0);

        self.w.fill(0.0);
    }
    /// Creates velocity field from existing scalar fields.
    pub fn from_fields(
        grid: Grid4D,
        u: ScalarField<f32>,
        v: ScalarField<f32>,
        w: ScalarField<f32>,
    ) -> Self {
        Self {
            grid,
            coordinates: None,
            u,
            v,
            w,
        }
    }

    /// Extracts the four lateral open-boundary faces from the first time slice.
    ///
    /// The Kuroshio enters the Suruga Bay domain through the southern and western
    /// faces and leaves through the eastern face, so a faithful open-boundary
    /// forcing must preserve all four faces, not only the eastern one.
    ///
    /// Each returned component vector uses the solver's combined layout
    /// `[west(ny*nz), east(ny*nz), south(nx*nz), north(nx*nz)]` where:
    /// - west/east faces are indexed `z*ny + y` (fixed longitude, x=0 / x=nx-1),
    /// - south/north faces are indexed `z*nx + x` (fixed latitude, y=0 / y=ny-1).
    ///
    /// Returns `None` when the field is empty or the component lengths disagree
    /// with the grid, so callers can fall back to a synthetic boundary.
    pub fn prescribed_boundary_faces(&self) -> Option<(Vec<f32>, Vec<f32>, Vec<f32>, [usize; 3])> {
        let [nz, ny, nx] = self.shape();
        if nx == 0 || ny == 0 || nz == 0 {
            return None;
        }
        let plane = nx * ny;
        let count = plane * nz;
        let u = self.u.time_slice(0)?;
        let v = self.v.time_slice(0)?;
        let w = self.w.time_slice(0)?;
        if u.len() != count || v.len() != count || w.len() != count {
            return None;
        }

        let yz = ny * nz;
        let xz = nx * nz;
        let len = 2 * yz + 2 * xz;
        let mut face_u = vec![0.0_f32; len];
        let mut face_v = vec![0.0_f32; len];
        let mut face_w = vec![0.0_f32; len];

        for z in 0..nz {
            for y in 0..ny {
                let west = z * plane + y * nx;
                let east = west + nx - 1;
                let f = z * ny + y;
                face_u[f] = u[west];
                face_v[f] = v[west];
                face_w[f] = w[west];
                face_u[yz + f] = u[east];
                face_v[yz + f] = v[east];
                face_w[yz + f] = w[east];
            }
            for x in 0..nx {
                let south = z * plane + x;
                let north = z * plane + (ny - 1) * nx + x;
                let f = z * nx + x;
                face_u[2 * yz + f] = u[south];
                face_v[2 * yz + f] = v[south];
                face_w[2 * yz + f] = w[south];
                face_u[2 * yz + xz + f] = u[north];
                face_v[2 * yz + xz + f] = v[north];
                face_w[2 * yz + xz + f] = w[north];
            }
        }

        Some((face_u, face_v, face_w, [nx, ny, nz]))
    }
}

/// Finds the surrounding indices and interpolation weight.
///
/// Supports ascending and descending monotonic axes.
///
/// Returns:
/// (lower_index, upper_index, interpolation_weight)
///
/// The weight is 0 at the first index and 1 at the second index.
fn bracket_axis(axis: &[f64], value: f64) -> Option<(usize, usize, f64)> {
    if axis.is_empty() || !value.is_finite() {
        return None;
    }

    if axis.iter().any(|coordinate| !coordinate.is_finite()) {
        return None;
    }

    // A single-coordinate axis has no interval.
    if axis.len() == 1 {
        if value == axis[0] {
            return Some((0, 0, 0.0));
        }

        return None;
    }

    let ascending = axis[1] > axis[0];

    // Reject duplicate or non-monotonic coordinates.
    for pair in axis.windows(2) {
        if ascending {
            if pair[1] <= pair[0] {
                return None;
            }
        } else if pair[1] >= pair[0] {
            return None;
        }
    }

    // Reject values outside the axis range.
    let first = axis[0];
    let last = axis[axis.len() - 1];

    if ascending {
        if value < first || value > last {
            return None;
        }
    } else if value > first || value < last {
        return None;
    }

    // Exact endpoints need no interpolation.
    if value == first {
        return Some((0, 0, 0.0));
    }

    if value == last {
        let index = axis.len() - 1;
        return Some((index, index, 0.0));
    }

    // Locate the interval containing the requested value with a binary search.
    // The axis has already been validated as finite and strictly monotonic.
    let last_index = axis.len() - 1;
    let upper = if ascending {
        axis.partition_point(|&v| v < value).clamp(1, last_index)
    } else {
        axis.partition_point(|&v| v > value).clamp(1, last_index)
    };
    let lower = upper - 1;
    let a = axis[lower];
    let b = axis[upper];
    let span = b - a;
    let weight = if span != 0.0 { (value - a) / span } else { 0.0 };
    Some((lower, upper, weight))
}

/// f32 軸版の `bracket_axis`。深度軸のように f32 で格納された軸を、
/// 毎回の f64 ベクタ確保なしに直接二分探索する。
fn bracket_axis_f32(axis: &[f32], value: f64) -> Option<(usize, usize, f64)> {
    if axis.is_empty() || !value.is_finite() {
        return None;
    }
    if axis.iter().any(|coordinate| !coordinate.is_finite()) {
        return None;
    }
    if axis.len() == 1 {
        return if value == axis[0] as f64 { Some((0, 0, 0.0)) } else { None };
    }
    let ascending = axis[1] > axis[0];
    for pair in axis.windows(2) {
        if ascending {
            if pair[1] <= pair[0] {
                return None;
            }
        } else if pair[1] >= pair[0] {
            return None;
        }
    }
    let first = axis[0] as f64;
    let last_value = axis[axis.len() - 1] as f64;
    if ascending {
        if value < first || value > last_value {
            return None;
        }
    } else if value > first || value < last_value {
        return None;
    }
    if value == first {
        return Some((0, 0, 0.0));
    }
    if value == last_value {
        let index = axis.len() - 1;
        return Some((index, index, 0.0));
    }
    let last = axis.len() - 1;
    let upper = if ascending {
        axis.partition_point(|&v| (v as f64) < value).clamp(1, last)
    } else {
        axis.partition_point(|&v| (v as f64) > value).clamp(1, last)
    };
    let lower = upper - 1;
    let a = axis[lower] as f64;
    let b = axis[upper] as f64;
    let span = b - a;
    let weight = if span != 0.0 { (value - a) / span } else { 0.0 };
    Some((lower, upper, weight))
}

#[cfg(test)]
mod boundary_face_tests {
    use super::VelocityField;
    use crate::Grid4D;

    /// Build a field whose value encodes its (x, y, z) so each face is distinguishable.
    fn encoded_field(nx: usize, ny: usize, nz: usize) -> VelocityField {
        let grid = Grid4D::new([1, nz, ny, nx], [1.0, 1.0, 1.0, 1.0]);
        let mut velocity = VelocityField::new(grid);
        let plane = nx * ny;
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    let i = z * plane + y * nx + x;
                    let value = (100 * z + 10 * y + x) as f32;
                    velocity.u_mut().as_mut_slice()[i] = value;
                    velocity.v_mut().as_mut_slice()[i] = value + 0.5;
                    velocity.w_mut().as_mut_slice()[i] = value + 0.25;
                }
            }
        }
        velocity
    }

    #[test]
    fn captures_all_four_lateral_faces_with_correct_layout() {
        let (nx, ny, nz) = (4, 3, 2);
        let velocity = encoded_field(nx, ny, nz);
        let (fu, fv, fw, dims) = velocity.prescribed_boundary_faces().unwrap();
        assert_eq!(dims, [nx, ny, nz]);
        let yz = ny * nz;
        let xz = nx * nz;
        assert_eq!(fu.len(), 2 * yz + 2 * xz);

        let plane = nx * ny;
        for z in 0..nz {
            for y in 0..ny {
                let f = z * ny + y;
                let west = (100 * z + 10 * y) as f32;
                let east = (100 * z + 10 * y + (nx - 1)) as f32;
                assert_eq!(fu[f], west, "west face u");
                assert_eq!(fv[f], west + 0.5);
                assert_eq!(fw[f], west + 0.25);
                assert_eq!(fu[yz + f], east, "east face u");
            }
            for x in 0..nx {
                let f = z * nx + x;
                let south = (100 * z + x) as f32;
                let north = (100 * z + 10 * (ny - 1) + x) as f32;
                assert_eq!(fu[2 * yz + f], south, "south face u");
                assert_eq!(fu[2 * yz + xz + f], north, "north face u");
            }
        }
        let _ = plane;
    }

    #[test]
    fn empty_field_returns_none() {
        let grid = Grid4D::new([1, 0, 0, 0], [1.0, 1.0, 1.0, 1.0]);
        let velocity = VelocityField::new(grid);
        assert!(velocity.prescribed_boundary_faces().is_none());
    }
}
