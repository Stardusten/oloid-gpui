# Oloid GPUI fork

The development branch is `oloid`. Follow `zed-industries/gpui` on `main`.
The application pins this repository at `gpuix/gpui` through the GPUIX gitlink.

## Migration baseline

The standalone GPUI history at `a625232843494e97afddb61ea64c173459d90c7e`
has the same GPUI sources as Zed `1d7e5f1d014acf0d288c6d11be93c31fe647e725`.
The Oloid changes are the complete diff under `crates/gpui*` between that Zed
revision and [oloid-zed b7942f66](https://github.com/Stardusten/oloid-zed/commit/b7942f666f0bd59a253af379ed6bcfde38fd2b33).
The old fork retains the per-commit history.

This baseline predates the standalone workspace manifest. The workspace uses
the dependency definitions, toolchain and local support crates from that same
Oloid revision. Each crate retains its own license. The network client, TLS
support and GPUI share one HTTP interface. GPUIX pins the application dependency
graph in its native and terminal Cargo lockfiles.

## Validation

Build from the Oloid3 root with `scripts/build-gpuix-dev.sh --solid`.
Run the renderer cache and list tests, then the Oloid3 headless checks with
temporary libraries. Keep the previous gitlink until the candidate passes.
On later upstream merges, review cache replay, scroll latching and edge flags,
composition, embedded event pumping, frame wakeups and Metal backpressure.
