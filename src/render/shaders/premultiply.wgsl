// Premultiply pass: drawn over a finished translucent frame with
// `vs_corner` (shader.wgsl). The blend state multiplies each pixel's color
// by its alpha, because compositors read the frame as premultiplied; this
// output only feeds factors that ignore it.
//
// premultiply.spv is generated from this file; `../shader_tests.rs` holds naga's
// options and checks that the two match. Regenerate with
// `LITTY_WRITE_SPV=1 cargo test regenerate_spirv -- --ignored`.

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}
