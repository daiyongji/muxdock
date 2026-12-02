# MuxDock patch

Base: crates.io `cryoglyph` 0.1.0.

MuxDock updates the dependency from wgpu 27 to wgpu 30.0.1 and applies the
corresponding staging-belt, mapped-buffer, sampler, pipeline-layout, and
render-pipeline descriptor API migrations. It also removes `@invariant` from
the vertex position: naga otherwise emits `invariant gl_FragCoord` for the
fragment stage, which ANGLE's OpenGL ES compiler rejects. This keeps iced 0.14
and the custom terminal shader on one wgpu device/type graph that works on the
Windows ANGLE path.

See ADR-0075.
