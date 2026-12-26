//! `custom-shader` on Vulkan: the GLSL that `postfx` wraps around a user
//! shader is compiled to SPIR-V with naga when the config loads (Vulkan
//! takes no shader source), in the translator process, then built into a
//! full-screen pass pipeline.

use naga::back::spv;
use naga::ShaderStage;
use std::ops::Range;

use super::device::{shared_pipelines, Blend, Device};
use super::ffi::*;
use crate::render::backend::TextureFormat;

/// One triangle covering the target, from the vertex index alone (as
/// `vs_postfx` on Metal); the pass draws 3 vertices without buffers.
const VERTEX_GLSL: &str = "#version 450
void main() {
    vec2 p = vec2(float((gl_VertexIndex << 1) & 2), float(gl_VertexIndex & 2));
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
";

/// Compile GLSL 450 for `stage` to SPIR-V 1.0 words.
fn compile(src: &str, stage: ShaderStage, user: Range<u32>) -> Result<Vec<u32>, String> {
    let (module, info) = crate::render::glsl::parse(src, stage, user)?;
    // Plain Vulkan conventions (no wgpu coordinate flip), no debug names.
    let options = spv::Options { flags: spv::WriterFlags::empty(), ..spv::Options::default() };
    spv::write_vec(&module, &info, &options, None).map_err(|e| e.to_string())
}

/// Translate a wrapped `custom-shader` for [`Device::create_postfx_pipeline`]:
/// its SPIR-V, little-endian. Runs naga, so only in the translator process
/// (see `render::translator`).
pub fn translate_postfx(glsl_src: &str) -> Result<Vec<u8>, String> {
    let words = compile(glsl_src, ShaderStage::Fragment, crate::render::glsl::user_lines(glsl_src))?;
    Ok(words.into_iter().flat_map(u32::to_le_bytes).collect())
}

impl Device {
    /// Build a `custom-shader` pass from [`translate_postfx`]'s `code`. The
    /// pipeline uses the shared swapchain pass, which offscreen passes of
    /// the same format are compatible with.
    pub fn create_postfx_pipeline(&self, code: &[u8], format: TextureFormat) -> Result<ObjPtr, String> {
        let (words, rest) = code.as_chunks::<4>();
        if words.is_empty() || !rest.is_empty() {
            return Err("invalid translation".into());
        }
        let fragment: Vec<u32> = words.iter().map(|&word| u32::from_le_bytes(word)).collect();
        let vertex = compile(VERTEX_GLSL, ShaderStage::Vertex, 1..u32::MAX)?;
        let Some(vk) = &self.vk else { return Err("no Vulkan device".into()) };
        let render_pass = shared_pipelines(self, format).render_pass_clear;
        if render_pass == 0 {
            return Err("no render pass for the window's format".into());
        }
        // SAFETY: `vk.device` is live; the modules are destroyed once the
        // pipeline holds what it needs from them.
        unsafe {
            let create = |words: &[u32]| super::device::create_shader_module(&vk.lib, vk.device, bytemuck::cast_slice(words));
            let (vs, fs) = (create(&vertex), create(&fragment));
            let pipeline = if vs != 0 && fs != 0 {
                super::device::create_graphics_pipeline(
                    &vk.lib,
                    vk.device,
                    render_pass,
                    vk.postfx_pipe_layout,
                    (vs, c"main"),
                    (fs, c"main"),
                    0,
                    &[],
                    Blend::Replace,
                )
            } else {
                0
            };
            for module in [vs, fs].into_iter().filter(|&m| m != 0) {
                (vk.lib.vkDestroyShaderModule)(vk.device, module, std::ptr::null());
            }
            if pipeline == 0 {
                return Err("the driver could not build the pipeline".into());
            }
            Ok(ObjPtr(pipeline))
        }
    }

    /// Release a pipeline from `create_postfx_pipeline` (config reload or a
    /// closed window). Waits for the GPU, since a frame may still use it.
    pub fn destroy_postfx_pipeline(&self, pipeline: &ObjPtr) {
        let Some(vk) = &self.vk else { return };
        if pipeline.0 == 0 {
            return;
        }
        // SAFETY: once the device is idle no recorded frame refers to it.
        unsafe {
            (vk.lib.vkDeviceWaitIdle)(vk.device);
            (vk.lib.vkDestroyPipeline)(vk.device, pipeline.0, std::ptr::null());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::postfx;

    const INVERT: &str = "void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec4 c = texture(iChannel0, uv);
    fragColor = vec4(1.0 - c.rgb, c.a);
}";

    fn compile_postfx(glsl_src: &str) -> Result<Vec<u32>, String> {
        compile(glsl_src, ShaderStage::Fragment, crate::render::glsl::user_lines(glsl_src))
    }

    fn pipeline(device: &Device, user: &str) -> Result<ObjPtr, String> {
        device.create_postfx_pipeline(&translate_postfx(&postfx::wrap(user))?, TextureFormat::Bgra8Unorm)
    }

    /// SPIR-V starts with its magic number; each Shadertoy uniform and
    /// helper the wrapper offers compiles.
    #[test]
    fn shadertoy_shaders_compile_to_spirv() {
        let words = compile_postfx(&postfx::wrap(INVERT)).unwrap();
        assert_eq!(words[0], 0x0723_0203);
        let everything = "void mainImage(out vec4 o, in vec2 f) {
    vec2 uv = f / iResolution.xy + iMouse.xy * 0.0;
    float t = iTime + iTimeDelta + float(iFrame) + iDate.w;
    o = textureLod(iChannel0, uv, 0.0) * (0.5 + 0.5 * sin(t));
}";
        compile_postfx(&postfx::wrap(everything)).unwrap();
        assert_eq!(compile(VERTEX_GLSL, ShaderStage::Vertex, 1..u32::MAX).unwrap()[0], 0x0723_0203);
    }

    /// A mistake is reported at its line in the user's file, not in the
    /// wrapped source.
    #[test]
    fn errors_point_into_the_users_file() {
        let src = postfx::wrap("void mainImage(out vec4 o, in vec2 f) {\n    o = vec4(1.0);\n    o = nope;\n}");
        let err = compile_postfx(&src).unwrap_err();
        assert!(err.starts_with("line 3: "), "{err}");
        assert!(err.contains("nope"), "{err}");
    }

    /// A mistake that naga finds in the wrapper's `main` (here: `mainImage`
    /// takes the wrong arguments) has no line in the user's file.
    #[test]
    fn errors_after_the_users_code_are_in_the_wrapper() {
        let err = translate_postfx(&postfx::wrap("void mainImage(out vec4 o, in vec3 f) { o = vec4(1.0); }")).unwrap_err();
        assert!(err.starts_with("in the code litty adds: "), "{err}");
    }

    /// Validation is the compile itself, so whatever GLSL naga takes is
    /// accepted (a `#define` here) and nothing touches the GPU.
    #[test]
    fn validation_compiles_without_a_gpu() {
        let defines = "#define PI 3.14159\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(sin(PI)); }";
        translate_postfx(&postfx::wrap(defines)).unwrap();
        let err = translate_postfx(&postfx::wrap("void mainImage(out vec4 o, in vec2 f) {\n o = nope;\n}")).unwrap_err();
        assert!(err.starts_with("line 2: "), "{err}");
    }

    #[test]
    fn a_shader_without_main_image_is_an_error() {
        let src = postfx::wrap("void notMain(out vec4 o, in vec2 f) { o = vec4(1.0); }");
        assert!(compile_postfx(&src).is_err());
    }

    /// The pipeline is built against the shared swapchain pass and works in
    /// offscreen passes; it is released again without errors.
    #[test]
    fn a_compiled_shader_becomes_a_pipeline() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, _queue) = super::super::device::shared_device_and_queue();
        let result = device.create_postfx_pipeline(&translate_postfx(&postfx::wrap(INVERT)).unwrap(), TextureFormat::Bgra8Unorm);
        if device.vk.is_none() {
            assert_eq!(result.err().as_deref(), Some("no Vulkan device"));
            return;
        }
        let pipeline = result.unwrap();
        assert_ne!(pipeline.0, 0);
        device.destroy_postfx_pipeline(&pipeline);
    }

    /// The shipped scanlines example darkens rows but keeps an opaque
    /// window opaque (`Blend::Replace` writes the shader's alpha as is).
    #[test]
    fn scanlines_example_keeps_alpha() {
        let src = include_str!("../../../../examples/shaders/scanlines.glsl");
        let Some(pixels) = shade(src, [0.2, 0.4, 0.6, 1.0], false) else { return };
        for (i, px) in pixels.as_chunks::<4>().0.iter().enumerate() {
            assert_eq!(px[3], 255, "pixel {i}: {px:?}");
        }
    }

    #[test]
    fn example_shaders_compile() {
        for (name, src) in [
            ("invert", include_str!("../../../../examples/shaders/invert.glsl")),
            ("scanlines", include_str!("../../../../examples/shaders/scanlines.glsl")),
        ] {
            translate_postfx(&postfx::wrap(src)).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    /// Run `user` as one pass over a `source` cleared to `clear`, with
    /// `to_screen` set as for the last pass, and read back the 8x4 result
    /// (BGRA rows, top first).
    fn shade(user: &str, clear: [f64; 4], to_screen: bool) -> Option<Vec<u8>> {
        use super::super::pass::CommandEncoder;
        use super::super::resources::Texture;
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = super::super::device::shared_device_and_queue();
        if device.vk.is_none() {
            eprintln!("no GPU; skipping");
            return None;
        }
        let format = TextureFormat::Bgra8Unorm;
        let (w, h) = (8u32, 4u32);
        let pipeline = pipeline(&device, user).unwrap();
        let source = Texture::new(&device, w, h, format, true);
        let target = Texture::new(&device, w, h, format, true);
        let mut encoder = CommandEncoder::new(&queue);
        drop(encoder.begin_render_pass(source.raw_ptr(), Some(clear)));
        {
            // `postfx::Globals`: resolution, mouse, date, then time, delta,
            // frame and the to-screen flag.
            let mut globals = [0u32; 16];
            globals[0] = (w as f32).to_bits();
            globals[1] = (h as f32).to_bits();
            globals[15] = u32::from(to_screen);
            let mut pass = encoder.begin_render_pass(target.raw_ptr(), Some([0.0, 0.0, 0.0, 1.0]));
            pass.draw_postfx(&pipeline, &globals, &source, device.linear_sampler());
        }
        encoder.submit_and_wait();
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        target.read_pixels(&mut pixels, w * 4);
        drop((source, target));
        device.destroy_postfx_pipeline(&pipeline);
        Some(pixels)
    }

    /// The pass samples the previous one through `iChannel0` and writes
    /// what `mainImage` returns.
    #[test]
    fn a_pass_shades_its_source_through_the_users_shader() {
        let Some(pixels) = shade(INVERT, [0.2, 0.4, 0.6, 1.0], false) else { return };
        for px in pixels.as_chunks::<4>().0 {
            let expected = [102, 153, 204, 255]; // BGRA of 1 - (0.2, 0.4, 0.6)
            assert!(px.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 1), "{px:?}");
        }
    }

    /// `fragCoord` is bottom-left on the last pass (it draws to the window
    /// top row first) and top-left in between, where every texture is
    /// stored bottom row first; same as on Metal.
    #[test]
    fn frag_coord_starts_at_the_bottom_on_the_last_pass() {
        let rows = "void mainImage(out vec4 o, in vec2 f) { o = vec4(f.y / iResolution.y, 0.0, 0.0, 1.0); }";
        let red_of_row = |pixels: &[u8], row: usize| pixels[row * 8 * 4 + 2];
        let Some(between) = shade(rows, [0.0; 4], false) else { return };
        let Some(last) = shade(rows, [0.0; 4], true) else { return };
        assert!(red_of_row(&between, 0) < red_of_row(&between, 3), "row 0 is fragCoord.y = 0.5");
        assert!(red_of_row(&last, 0) > red_of_row(&last, 3), "row 0 is the top: fragCoord.y = 3.5");
    }

    /// A source that got no descriptor set (the shared pool ran out) cannot
    /// be sampled: the pass draws nothing and says so, instead of a silent
    /// black window.
    #[test]
    fn a_pass_without_a_descriptor_set_is_reported() {
        use super::super::ffi::fault;
        use super::super::pass::{CommandEncoder, POSTFX_SKIPPED};
        use super::super::resources::Texture;
        use std::sync::atomic::Ordering;
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = super::super::device::shared_device_and_queue();
        if device.vk.is_none() {
            eprintln!("no GPU; skipping");
            return;
        }
        let format = TextureFormat::Bgra8Unorm;
        let pipeline = pipeline(&device, INVERT).unwrap();
        fault::fail_named("vkAllocateDescriptorSets", 1);
        let source = Texture::new(&device, 8, 4, format, true);
        assert_eq!(fault::finish().injected(), 1);
        assert_eq!(source.image_dset(), 0);
        let target = Texture::new(&device, 8, 4, format, true);
        POSTFX_SKIPPED.store(false, Ordering::Relaxed);
        let mut encoder = CommandEncoder::new(&queue);
        drop(encoder.begin_render_pass(source.raw_ptr(), Some([1.0; 4])));
        {
            let mut pass = encoder.begin_render_pass(target.raw_ptr(), Some([0.0, 0.0, 0.0, 1.0]));
            pass.draw_postfx(&pipeline, &[0u32; 16], &source, device.linear_sampler());
        }
        encoder.submit_and_wait();
        assert!(POSTFX_SKIPPED.load(Ordering::Relaxed));
        let mut pixels = vec![0u8; 8 * 4 * 4];
        target.read_pixels(&mut pixels, 8 * 4);
        assert!(pixels.as_chunks::<4>().0.iter().all(|px| *px == [0, 0, 0, 255]), "nothing drawn");
        drop((source, target));
        device.destroy_postfx_pipeline(&pipeline);
    }

    #[test]
    fn a_translation_that_is_not_spirv_words_is_refused() {
        let device = Device { vk: None };
        for code in [&[][..], &[3, 2, 35][..]] {
            let err = device.create_postfx_pipeline(code, TextureFormat::Bgra8Unorm).err();
            assert_eq!(err.as_deref(), Some("invalid translation"));
        }
    }
}
