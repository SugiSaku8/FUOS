# Flow trajectory alignment update

## Changes

- Replaced forward-Euler particle movement with fourth-order Runge-Kutta (RK4).
  The velocity field is sampled at the beginning, midpoint(s), and end of each
  step, so particles respond to horizontal shear and curved flow instead of
  following only the velocity at the start of a frame.
- Applied the same RK4 integrator to the static `FlowGenerator` path.
- Kept the physical conversion explicit: `u` is eastward m/s, `v` is northward
  m/s, and `w` is upward-positive m/s. Longitude conversion includes
  `cos(latitude)`; depth increases downward.
- When an RK4 sample leaves the valid velocity domain, the particle now stops
  at its last valid point instead of jumping back to its seed and deleting its
  trajectory.
- A low-speed interval no longer clears an already accumulated trail.
- Enforced `max_trail_points` in `FlowParticleSystem`, matching the GPU vertex
  capacity calculation in `apps/simulator/src/render.rs`.
- Added a unit test for uniform eastward, northward, and upward flow.

## Important interpretation

The live renderer advances particles using `displayed_field.velocity()`. This
is the velocity in the currently displayed SOS simulation snapshot. It is not
necessarily identical to the original HYCOM input after the SOS solver has
advanced the model. Therefore:

- To compare streamlines with the **current SOS model flow**, compare them with
  the same displayed snapshot velocity field; this implementation now
  integrates that field with RK4.
- To compare streamlines with the **original HYCOM current**, the renderer must
  deliberately use and display the preserved source HYCOM field instead of the
  evolving SOS solver field. That is a separate source-vs-simulation display
  choice and should not be silently conflated.

## Verification

The editing environment does not have `cargo` or `rustc`, so Rust compilation,
unit tests, and Apple Metal runtime verification have not been performed here.
Run on the target Mac:

```bash
cargo fmt --all
cargo test -p s-renderer
cargo check --workspace
cargo run -p simulator -- --simulation
```

## Follow-up: HYCOM fill-value contamination

The user's Metal run reached step 108 and then stopped with estimated CFL 130.991
(292 substeps required, while the solver safety cap was 128). Inspection of the
source diagnostics showed `u`, `v`, temperature, and salinity containing the
finite HYCOM packed fill marker `-30000`. Since it is finite, the previous
finite-value checks did not reject it. The old SOF loader also treated those
cells as wet because temperature/salinity were not both zero.

The dataset loader now sanitizes both newly generated source bundles and legacy
`input.sof` packages before creating the Metal state. If any of u/v/w/T/S in a
cell is a non-finite value or has magnitude >= 1000, all five values in that
cell are set to zero, making the cell dry under the existing wet-mask convention.
This prevents packed fill markers from contaminating vertical interpolation,
Metal momentum updates, and the CFL estimate. A unit test covers the -30000 case.

This is a targeted correction for the observed HYCOM fill marker; it is not a
claim that the entire ocean model is now validated. Rust/Metal tests still need
to be run on the target Mac. The existing `input.sof` can be used directly:
the `simulate` path now sanitizes it during loading, so regenerating SOF is not
required for this particular fix.

## Follow-up: prevent stationary streamlines after fill-value sanitization

- Fill markers are now sanitized per variable instead of zeroing all five
  variables in a cell. A missing temperature/salinity value can no longer erase
  valid horizontal velocity in that cell.
- RK4 integration retries with progressively smaller substeps when an
  intermediate sample touches a masked neighboring cell. A temporary
  interpolation failure no longer permanently marks the particle as stopped.
- The default streamline disappearance-speed threshold is set to 0 m/s so
  weak but valid HYCOM currents remain traceable. Users can raise it for visual
  filtering if desired.
