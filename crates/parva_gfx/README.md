# parva_gfx

GPU abstraction over `wgpu`: resources, pass list, shader loading and batchers.

- **Layer:** presentation
- **Workspace dependencies:** no other workspace crate

## What is in it

- `Gpu` owns the device and watches it. After a device loss, `Gpu::recover` builds a new adapter and device and bumps `Gpu::generation`; every GPU-owning object rebuilds itself on its next `prepare` or `sync`.
- `Resources`, `Batcher2d`, `OffscreenTarget`, `ShaderLibrary`, `DrawList`.
- `ShaderLibrary::reload` replaces a shader at run time; a shader that does not compile is refused and the old one stays.
- `capture`: `read_texture` reads a colour texture back as an RGBA `Image`, `encode_png`, `write_png` and `decode_png` move it to and from PNG, and `compare` decides whether two images match under a `Tolerance` (a per-pixel noise threshold and absolute pixel budgets) and returns a difference image.
- `wgpu` is re-exported as `parva_gfx::wgpu`, so other crates build pipelines with the version this crate pins.

`wgpu` is used only in this crate. Nothing here converts colour spaces; the surface prefers a non-sRGB format so UI colours blend in gamma space. Offscreen tests need a GPU adapter (a software one is enough) and skip with a message without one; `PARVA_REQUIRE_GPU=1` turns the skip into an error.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_gfx
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_gfx --open`.
