gpui: Keep isolated view reuse across translations and opacity changes on the
new window recording path. Embedded applications can open their initial window
with `App::open_embedded_window` before starting their host event loop.
