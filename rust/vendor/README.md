# Patched Rune crates

`rune-runtime-paint` is Rune's crate at the pinned revision, without its tests, plus
one line in `src/runtime/paint/keep_scan.rs`: it sorts `virtual_list_nodes`. Without
it, a window with several virtual lists can paint one from a stale cache, and debug
builds panic with "clean span own mismatch" (github.com/anomalyco/rune/issues/11867).

Drop this folder and the `[patch]` in `../Cargo.toml` once the pinned revision has a
fix. `scout-app`'s test `hidden_files_sorting_and_marks` fails without one.
