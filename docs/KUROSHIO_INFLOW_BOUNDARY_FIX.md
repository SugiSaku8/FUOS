# Kuroshio inflow into Suruga Bay — open-boundary fix

## Problem

The rendered currents did not show the Kuroshio flowing into Suruga Bay. The
solver prescribed only the **eastern** lateral face from the source data and
re-pinned it around the pressure projection. The southern and western faces —
through which the Kuroshio branch actually enters this domain — were left free.

Geographically the study window (lon 137.5–139.4, lat 33.9–35.3) sits north of
the Kuroshio axis. The current enters through the **south** face (northward branch
east of ~138.6°E in the configured HYCOM snapshot) and the southwest corner of the
**west** face, turns into the bay along the Izu Peninsula side, and leaves through
the **east** face. Holding only the east face open made the volume budget
inconsistent: the projection (which acts every step, zeroing divergence at the
domain edges) choked the bay-mouth exchange, so the inflow was eroded even within
the short 60 s run. The displayed field is the projected model field, not raw
HYCOM, so this mattered immediately.

## Change

Prescribe **all four** lateral faces (west, east, south, north) from the initial
source-data field, and restore them before and after the pressure projection on
both backends. This keeps the inflow forcing alive and the inflow/outflow budget
consistent, so the bay-mouth exchange survives the projection.

- `crates/s-field/src/velocity.rs`: new `VelocityField::prescribed_boundary_faces()`
  extracts the four faces into a combined per-component layout
  `[west(ny*nz), east(ny*nz), south(nx*nz), north(nx*nz)]`. GPU-free unit tests
  cover the layout and the empty-field case.
- `crates/s-metal/shaders/boundary.metal`: `boundary_step` now restores all four
  faces (mode 1). The legacy synthetic fallback (mode 0) was corrected: the
  Kuroshio now enters from the south-west heading north-east and exits east,
  instead of the previous eastward jet imposed on the eastern boundary (which was
  outflow, not inflow).
- `crates/s-metal/src/boundary.rs`: `BoundaryOperator::from_velocity` captures the
  four faces via the shared helper; the legacy `kuroshio_inflow` example field was
  corrected to match.
- `crates/s-cpu/src/lib.rs`: the CPU reference solver captures and restores the
  same four faces (`apply_lateral_faces`). Added an end-to-end test asserting that
  one step preserves the u/v values on all four faces.
- `crates/s-field/src/generator/kuroshio.rs`: fixed a depth/longitude axis swap
  (`shape()` is `[nz, ny, nx]`) and made the synthetic field a south-intensified
  north-eastward inflow.

## Scope and limits

This is a faithful use of the supplied source data, not a forecast. The faces are
still fixed to the initial snapshot (no time-dependent radiation/nudging yet), the
grid is the coarse HYCOM horizontal resolution, and the model remains a lightweight
collocated-grid nonhydrostatic prototype. The fix removes the artificial choking of
the bay inflow; it does not add information absent from the forcing.

## Verify on the target Mac

```bash
cargo test -p s-field
cargo test -p s-cpu
cargo check --workspace
cargo run -p simulator -- --cpu --fresh   # CPU reference, no Metal required
cargo run -p simulator -- --metal --fresh # Metal backend
```

In the live view, streamlines/particles should now trace the Kuroshio branch
entering the bay mouth from the south-east (along the Izu side) rather than being
cut off at the southern boundary.
