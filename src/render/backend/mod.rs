//! Minimal cross-platform GPU backend interface (`Metal` on macOS, `Vulkan` on Linux).
//!
//! Litty's instanced renderer needs only:
//! 1. Device, queue, and swapchain surface lifecycle (`create_surface`, `configure`, `shrink_drawables`).
//! 2. 2D textures (`R8Unorm`, `Rgba8Unorm`, `Bgra8Unorm`) with direct rectangle upload (`write_rect`).
//! 3. Host-visible unified/coherent buffers (`HostBuffer<T>`) for zero-copy dirty-row writes.
//! 4. Three core pipelines: instanced cells (`vs_main`/`fs_main`), rounded corners (`vs_corner`/`fs_corner`),
//!    and inline images (`vs_image`/`fs_image`) plus custom post-processing passes (`PostFx`).

#[cfg(target_os = "macos")]
mod metal;
#[cfg(target_os = "macos")]
pub use metal::*;

#[cfg(not(target_os = "macos"))]
mod linux_gpu;
#[cfg(not(target_os = "macos"))]
pub use linux_gpu::*;

/// The app drives the GPU from one render thread, and the backend shares
/// per-device state (the frame command buffer, the upload batch) on that
/// assumption. Tests run in parallel, so every test that uses the shared
/// device takes this lock first.
#[cfg(test)]
pub static TEST_GPU: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// A zeroed `side` x `side` texture, for tests that draw cells without a glyph
/// atlas. The cell shader still samples an atlas it is given, and Vulkan leaves
/// the texels of a new image undefined: lavapipe can hand back freed memory.
#[cfg(test)]
pub fn blank_texture(device: &Device, queue: &Queue, side: u32, format: TextureFormat) -> Texture {
    let bytes_per_row = side * if format == TextureFormat::R8Unorm { 1 } else { 4 };
    let texture = Texture::new(device, side, side, format, false);
    texture.write_rect(queue, 0, 0, side, side, &vec![0; (bytes_per_row * side) as usize], bytes_per_row);
    texture
}

/// Supported 2D texture and surface pixel formats.
#[allow(clippy::enum_variant_names)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TextureFormat {
    Bgra8Unorm,
    Rgba8Unorm,
    R8Unorm,
}

/// Surface configuration applied on creation, resize, or transparency toggle.
#[derive(Copy, Clone, Debug)]
pub struct SurfaceConfig {
    pub format: TextureFormat,
    pub width: u32,
    pub height: u32,
    pub transparent: bool,
}
