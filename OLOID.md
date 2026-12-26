# Oloid GPUI fork

The development branch is `oloid`. Follow `zed-industries/gpui` on `main`.
The application pins this repository at `gpuix/gpui` through the GPUIX gitlink.

## Migration baseline

The standalone GPUI history at `a625232843494e97afddb61ea64c173459d90c7e`
has the same GPUI sources as Zed `1d7e5f1d014acf0d288c6d11be93c31fe647e725`.
The Oloid changes are the complete diff under `crates/gpui*` between that Zed
revision and [oloid-zed b7942f66](https://github.com/Stardusten/oloid-zed/commit/b7942f666f0bd59a253af379ed6bcfde38fd2b33).
The old fork retains the per-commit history.

The baseline predates the independent workspace. Starting with the integration
of `ae352876`, use the upstream workspace and Rust 1.100.0. Of the local Zed
support crates only `reqwest_client` and `http_client_tls` are still needed.
Both use the upstream `gpui_http_client` interface. GPUIX pins the native and
terminal dependency graphs in their Cargo lockfiles.

## Adaptations for GPUI 0.3

- Keep automatic redraws for ordinary cached views when inherited opacity
  changes. Isolated views apply transient opacity when replaying the recorded
  primitives. Nested ranges track every indexed buffer, including image
  ownership, native view hitboxes and the font generation.
- Keep the fork's gesture latching on the new scroll event. Track the
  mounted hitbox so replacing a list cannot swallow a new wheel tick.
- Use the shared touch recognizer and viewport on the web. Keep explicit
  keyboard intent, caret positioning and the invisible textarea.
- The native host needs its window handle before it starts driving AppKit.
  Use `open_embedded_window` there. The regular `open_window` API remains
  asynchronous. A registration token guards deferred callbacks after shutdown.
- The upstream headless renderers replace the old custom pixel readback
  methods. Host code must convert BGRA to RGBA for PNG or Kitty output.
  Metal frame guards fence in-place updates to atlas textures.

## Validation

Build from the Oloid3 root with `scripts/build-gpuix-dev.sh --solid`.
Run the renderer cache and list tests, then the Oloid3 headless checks with
temporary libraries. Keep the previous gitlink until the candidate passes.
On later upstream merges, review cache replay, scroll latching and edge flags,
composition, embedded event pumping, frame wakeups and Metal backpressure.
