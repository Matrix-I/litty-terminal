//! Wayland / X11 `VkSurfaceKHR` and `VkSwapchainKHR` (`VK_PRESENT_MODE_FIFO_KHR`, `minImageCount = 2`).

use std::ffi::c_void;
use std::sync::Arc;

use crate::render::window::{RawHandle, RenderWindow};

use super::device::{shared_pipelines, Device, Queue, VulkanCore};
use super::ffi::*;
use crate::render::backend::{SurfaceConfig, TextureFormat};

/// What a render pass needs to know about the framebuffer it draws into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FramebufferTarget {
    pub width: u32,
    pub height: u32,
    /// Render pass that clears the attachment first.
    pub clear_pass: VkRenderPass,
    /// Render pass that keeps the attachment's contents.
    pub load_pass: VkRenderPass,
}

/// Every live framebuffer: swapchain images and render-target textures. A
/// render pass only gets the framebuffer handle, and Vulkan needs its extent
/// for the render area, viewport and scissor (all dynamic in our pipelines)
/// and a render pass made for its layouts. A handful of entries at most, so a
/// linear scan without allocation on the render path.
static FRAMEBUFFERS: parking_lot::Mutex<Vec<(VkFramebuffer, FramebufferTarget)>> = parking_lot::Mutex::new(Vec::new());

pub(super) fn register_framebuffer(fb: VkFramebuffer, target: FramebufferTarget) {
    let mut guard = FRAMEBUFFERS.lock();
    guard.retain(|e| e.0 != fb);
    guard.push((fb, target));
}

pub(super) fn forget_framebuffer(fb: VkFramebuffer) {
    FRAMEBUFFERS.lock().retain(|e| e.0 != fb);
}

/// The registered framebuffer `fb`, or `None` for an unknown handle (which
/// is then not a framebuffer at all and must not be rendered to).
pub(super) fn framebuffer_target(fb: VkFramebuffer) -> Option<FramebufferTarget> {
    FRAMEBUFFERS.lock().iter().find(|e| e.0 == fb).map(|e| e.1)
}

/// The extent a new swapchain must use, or `None` when the surface has no
/// area (minimised, or its capabilities could not be read). A surface with a
/// fixed size (X11) dictates it; `0xFFFFFFFF` (Wayland) leaves it to the
/// request, clamped to the surface's limits.
fn swapchain_extent(caps: &VkSurfaceCapabilitiesKHR, width: u32, height: u32) -> Option<VkExtent2D> {
    let current = caps.current_extent;
    if current.width != u32::MAX {
        return (current.width > 0 && current.height > 0).then_some(current);
    }
    let clamp = |v: u32, lo: u32, hi: u32| {
        let lo = lo.max(1);
        if hi >= lo { v.clamp(lo, hi) } else { v.max(lo) }
    };
    Some(VkExtent2D {
        width: clamp(width, caps.min_image_extent.width, caps.max_image_extent.width),
        height: clamp(height, caps.min_image_extent.height, caps.max_image_extent.height),
    })
}

pub struct Surface {
    vk: Option<Arc<VulkanCore>>,
    surface_khr: VkSurfaceKHR,
    swapchain: VkSwapchainKHR,
    views: Vec<VkImageView>,
    framebuffers: Vec<VkFramebuffer>,
    image_avail_sem: VkSemaphore,
    /// One per swapchain image: the presentation engine may still wait on
    /// the semaphore of an image presented earlier, and it is only known to
    /// be free once that image is acquired again
    /// (`VUID-vkQueueSubmit-pSignalSemaphores-00067`).
    render_done_sems: Vec<VkSemaphore>,
    fence: VkFence,
    width: u32,
    height: u32,
    /// The swapchain's compositor reads its pixels as premultiplied.
    premultiplied: bool,
}

/// The composite alpha mode for a swapchain: the first of premultiplied,
/// post-multiplied and inherited the surface supports when `transparent`,
/// else (or with none of them) opaque; and whether that mode reads the
/// presented pixels as premultiplied.
fn pick_composite_alpha(transparent: bool, supported: u32) -> (u32, bool) {
    let modes = [
        VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR,
        VK_COMPOSITE_ALPHA_POST_MULTIPLIED_BIT_KHR,
        VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR,
    ];
    let mode = match modes.into_iter().find(|&mode| transparent && supported & mode != 0) {
        Some(mode) => mode,
        None => VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
    };
    (mode, mode == VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR)
}

unsafe impl Send for Surface {}
unsafe impl Sync for Surface {}

pub struct SurfaceFrame {
    pub image_index: u32,
    pub framebuffer: VkFramebuffer,
    pub swapchain: VkSwapchainKHR,
    pub render_done_sem: VkSemaphore,
    pub image_avail_sem: VkSemaphore,
    pub fence: VkFence,
}

impl SurfaceFrame {
    #[inline]
    pub fn texture_ptr(&self) -> RawTexHandle {
        self.framebuffer
    }
}

impl Surface {
    pub fn new(window: &dyn RenderWindow, device: &Device) -> Self {
        let mut surface_khr = 0u64;
        let mut image_avail_sem = 0u64;
        let mut fence = 0u64;

        if let Some(vk) = &device.vk {
            unsafe {
                if let Some(handle) = window.raw_handle() {
                    match handle {
                        RawHandle::Wayland { display, surface } => {
                            if let Some(create_wl) = vk.lib.vkCreateWaylandSurfaceKHR {
                                #[repr(C)]
                                struct WlInfo {
                                    s_type: u32,
                                    p_next: *const c_void,
                                    flags: u32,
                                    display: *mut c_void,
                                    surface: *mut c_void,
                                }
                                let info = WlInfo {
                                    s_type: VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
                                    p_next: std::ptr::null(),
                                    flags: 0,
                                    display,
                                    surface,
                                };
                                create_wl(vk.instance, &info as *const _ as *const c_void, std::ptr::null(), &mut surface_khr);
                            }
                        }
                        RawHandle::Xlib { display, window } => {
                            if let Some(create_xlib) = vk.lib.vkCreateXlibSurfaceKHR {
                                #[repr(C)]
                                struct XlibInfo {
                                    s_type: u32,
                                    p_next: *const c_void,
                                    flags: u32,
                                    dpy: *mut c_void,
                                    window: libc::c_ulong,
                                }
                                let info = XlibInfo {
                                    s_type: VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR,
                                    p_next: std::ptr::null(),
                                    flags: 0,
                                    dpy: display,
                                    window,
                                };
                                create_xlib(vk.instance, &info as *const _ as *const c_void, std::ptr::null(), &mut surface_khr);
                            }
                        }
                        RawHandle::Xcb { connection, window } => {
                            if let Some(create_xcb) = vk.lib.vkCreateXcbSurfaceKHR {
                                #[repr(C)]
                                struct XcbInfo {
                                    s_type: u32,
                                    p_next: *const c_void,
                                    flags: u32,
                                    connection: *mut c_void,
                                    window: u32,
                                }
                                let info = XcbInfo {
                                    s_type: VK_STRUCTURE_TYPE_XCB_SURFACE_CREATE_INFO_KHR,
                                    p_next: std::ptr::null(),
                                    flags: 0,
                                    connection,
                                    window,
                                };
                                create_xcb(vk.instance, &info as *const _ as *const c_void, std::ptr::null(), &mut surface_khr);
                            }
                        }
                        _ => {}
                    }
                }
                if surface_khr != 0 {
                    let mut supported: VkBool32 = 0;
                    let res = (vk.lib.vkGetPhysicalDeviceSurfaceSupportKHR)(vk.phys, vk.queue_family, surface_khr, &mut supported);
                    if res != VK_SUCCESS || supported == 0 {
                        // The device was chosen before any window existed; a
                        // swapchain on a surface it cannot present to is invalid.
                        eprintln!("litty: the Vulkan device cannot present to this window");
                        (vk.lib.vkDestroySurfaceKHR)(vk.instance, surface_khr, std::ptr::null());
                        surface_khr = 0;
                    }
                }

                image_avail_sem = create_semaphore(vk);

                #[repr(C)]
                struct FenceInfo {
                    s_type: u32,
                    p_next: *const c_void,
                    flags: u32,
                }
                let f_info = FenceInfo { s_type: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, p_next: std::ptr::null(), flags: 1 };
                if !vk_try("vkCreateFence", || (vk.lib.vkCreateFence)(vk.device, &f_info as *const _ as *const c_void, std::ptr::null(), &mut fence)) {
                    fence = 0;
                }
            }
        }

        Self {
            vk: device.vk.clone(),
            surface_khr,
            swapchain: 0,
            views: Vec::new(),
            framebuffers: Vec::new(),
            image_avail_sem,
            render_done_sems: Vec::new(),
            fence,
            width: 1,
            height: 1,
            premultiplied: false,
        }
    }

    /// Whether the compositor reads presented pixels as premultiplied, so a
    /// translucent frame must be premultiplied before it is presented. False
    /// for opaque, post-multiplied and inherited modes, which take straight
    /// color (or ignore alpha).
    pub fn presents_premultiplied(&self) -> bool {
        self.premultiplied
    }

    /// The current swapchain handle, so tests can tell whether it was rebuilt.
    #[cfg(test)]
    pub(crate) fn swapchain_for_test(&self) -> u64 {
        self.swapchain
    }

    #[inline]
    pub fn default_format(&self) -> TextureFormat {
        TextureFormat::Bgra8Unorm
    }

    /// Configure for `config` and return the size the drawables really have:
    /// an X11 surface dictates its own (the window's current size), which a
    /// drag resize may already have moved past `config`'s.
    pub fn configure(&mut self, device: &Device, config: &SurfaceConfig) -> (u32, u32) {
        self.configure_swapchain(device, config);
        (self.width, self.height)
    }

    fn configure_swapchain(&mut self, device: &Device, config: &SurfaceConfig) {
        self.width = config.width.max(1);
        self.height = config.height.max(1);
        let Some(vk) = &self.vk else { return };
        if self.surface_khr == 0 {
            return;
        }
        unsafe {
            (vk.lib.vkDeviceWaitIdle)(vk.device);
            for &fb in &self.framebuffers {
                forget_framebuffer(fb);
                (vk.lib.vkDestroyFramebuffer)(vk.device, fb, std::ptr::null());
            }
            self.framebuffers.clear();
            for &v in &self.views {
                (vk.lib.vkDestroyImageView)(vk.device, v, std::ptr::null());
            }
            self.views.clear();
            destroy_semaphores(vk, &mut self.render_done_sems);

            let mut caps = VkSurfaceCapabilitiesKHR::default();
            (vk.lib.vkGetPhysicalDeviceSurfaceCapabilitiesKHR)(vk.phys, self.surface_khr, &mut caps);
            let Some(extent) = swapchain_extent(&caps, self.width, self.height) else {
                // Nothing to present to: drop the old swapchain so no frame is acquired.
                if self.swapchain != 0 {
                    (vk.lib.vkDestroySwapchainKHR)(vk.device, self.swapchain, std::ptr::null());
                    self.swapchain = 0;
                }
                return;
            };
            // Framebuffers, render area and viewport all follow the real extent.
            self.width = extent.width;
            self.height = extent.height;

            let min_images = caps.min_image_count.max(2);
            let max_images = if caps.max_image_count > 0 { caps.max_image_count } else { min_images };
            let image_count = min_images.min(max_images);

            let (alpha, premultiplied) = pick_composite_alpha(config.transparent, caps.supported_composite_alpha);
            self.premultiplied = premultiplied;

            #[repr(C)]
            struct SwapInfo {
                s_type: u32,
                p_next: *const c_void,
                flags: u32,
                surface: VkSurfaceKHR,
                min_image_count: u32,
                image_format: u32,
                image_color_space: u32,
                image_extent: VkExtent2D,
                image_array_layers: u32,
                image_usage: VkFlags,
                image_sharing_mode: u32,
                queue_family_index_count: u32,
                p_queue_family_indices: *const u32,
                pre_transform: VkFlags,
                composite_alpha: VkFlags,
                present_mode: u32,
                clipped: VkBool32,
                old_swapchain: VkSwapchainKHR,
            }
            let old_sc = self.swapchain;
            let sc_info = SwapInfo {
                s_type: VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                p_next: std::ptr::null(),
                flags: 0,
                surface: self.surface_khr,
                min_image_count: image_count,
                image_format: vk_format(config.format),
                image_color_space: 0,
                image_extent: extent,
                image_array_layers: 1,
                image_usage: VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                image_sharing_mode: 0,
                queue_family_index_count: 0,
                p_queue_family_indices: std::ptr::null(),
                pre_transform: if caps.current_transform != 0 { caps.current_transform } else { 1 },
                composite_alpha: alpha,
                present_mode: VK_PRESENT_MODE_FIFO_KHR,
                clipped: 1,
                old_swapchain: old_sc,
            };
            let mut new_sc = 0u64;
            // Not `vk_try`: the failure is reported below with the size.
            let created = guarded("vkCreateSwapchainKHR", || {
                (vk.lib.vkCreateSwapchainKHR)(vk.device, &sc_info as *const _ as *const c_void, std::ptr::null(), &mut new_sc)
            }) == VK_SUCCESS;
            // Destroy the old swapchain either way: it was replaced, or the create
            // failed and it must not be presented to again. Never keep its handle.
            if old_sc != 0 {
                (vk.lib.vkDestroySwapchainKHR)(vk.device, old_sc, std::ptr::null());
            }
            self.swapchain = if created { new_sc } else { 0 };
            if self.swapchain == 0 {
                eprintln!("litty: could not create a {}x{} swapchain", extent.width, extent.height);
                return;
            }

            let mut img_count = 0u32;
            (vk.lib.vkGetSwapchainImagesKHR)(vk.device, self.swapchain, &mut img_count, std::ptr::null_mut());
            let mut imgs = vec![0u64; img_count as usize];
            if !vk_try("vkGetSwapchainImagesKHR", || (vk.lib.vkGetSwapchainImagesKHR)(vk.device, self.swapchain, &mut img_count, imgs.as_mut_ptr())) {
                self.release_swapchain();
                return;
            }
            imgs.truncate(img_count as usize);

            let pipes = shared_pipelines(device, config.format);
            self.render_done_sems = imgs.iter().map(|_| create_semaphore(vk)).collect();
            if self.render_done_sems.contains(&0) {
                self.release_swapchain();
                return;
            }
            for img in imgs {
                #[repr(C)]
                struct ViewInfo {
                    s_type: u32,
                    p_next: *const c_void,
                    flags: u32,
                    image: VkImage,
                    view_type: u32,
                    format: u32,
                    components: [u32; 4],
                    subresource_range: [u32; 5],
                }
                let v_info = ViewInfo {
                    s_type: VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                    p_next: std::ptr::null(),
                    flags: 0,
                    image: img,
                    view_type: 1,
                    format: vk_format(config.format),
                    components: [0; 4],
                    subresource_range: [1, 0, 1, 0, 1],
                };
                let mut view = 0u64;
                if !vk_try("vkCreateImageView", || (vk.lib.vkCreateImageView)(vk.device, &v_info as *const _ as *const c_void, std::ptr::null(), &mut view)) {
                    // Every image needs its framebuffer: an acquired image without one could not be drawn or presented.
                    self.release_swapchain();
                    return;
                }
                self.views.push(view);

                #[repr(C)]
                struct FbInfo {
                    s_type: u32,
                    p_next: *const c_void,
                    flags: u32,
                    render_pass: VkRenderPass,
                    attachment_count: u32,
                    p_attachments: *const VkImageView,
                    width: u32,
                    height: u32,
                    layers: u32,
                }
                let fb_info = FbInfo {
                    s_type: VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                    p_next: std::ptr::null(),
                    flags: 0,
                    render_pass: pipes.render_pass_clear,
                    attachment_count: 1,
                    p_attachments: &view,
                    width: self.width,
                    height: self.height,
                    layers: 1,
                };
                let mut fb = 0u64;
                if !vk_try("vkCreateFramebuffer", || (vk.lib.vkCreateFramebuffer)(vk.device, &fb_info as *const _ as *const c_void, std::ptr::null(), &mut fb)) {
                    self.release_swapchain();
                    return;
                }
                register_framebuffer(
                    fb,
                    FramebufferTarget {
                        width: self.width,
                        height: self.height,
                        clear_pass: pipes.render_pass_clear,
                        load_pass: pipes.render_pass_load,
                    },
                );
                self.framebuffers.push(fb);
            }
        }
    }

    pub fn acquire_frame(&mut self) -> Option<SurfaceFrame> {
        let vk = self.vk.as_ref()?;
        // Without its fence or semaphores (creation failed) a frame cannot be synchronised.
        if self.swapchain == 0 || self.framebuffers.is_empty() || self.fence == 0 || self.image_avail_sem == 0 {
            return None;
        }
        unsafe {
            (vk.lib.vkWaitForFences)(vk.device, 1, &self.fence, 1, u64::MAX);
            let mut idx = 0u32;
            let res = (vk.lib.vkAcquireNextImageKHR)(
                vk.device,
                self.swapchain,
                u64::MAX,
                self.image_avail_sem,
                0,
                &mut idx,
            );
            if res != VK_SUCCESS && res != VK_SUBOPTIMAL_KHR {
                return None;
            }
            vk.in_flight.lock().release(self.fence);
            (vk.lib.vkResetFences)(vk.device, 1, &self.fence);
            Some(SurfaceFrame {
                image_index: idx,
                framebuffer: *self.framebuffers.get(idx as usize)?,
                swapchain: self.swapchain,
                render_done_sem: *self.render_done_sems.get(idx as usize)?,
                image_avail_sem: self.image_avail_sem,
                fence: self.fence,
            })
        }
    }

    /// Wait up to `timeout` for the GPU to finish the last submitted frame (its
    /// fence is signaled by the submit); `false` on timeout, device loss or no
    /// device. Benchmarks only: the render loop never waits here.
    pub fn wait_gpu_idle(&self, timeout: std::time::Duration) -> bool {
        let Some(vk) = self.vk.as_ref() else { return false };
        if self.fence == 0 {
            return false;
        }
        let timeout_ns = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
        // SAFETY: `fence` belongs to `vk.device` and lives as long as the surface.
        unsafe { (vk.lib.vkWaitForFences)(vk.device, 1, &self.fence, 1, timeout_ns) == VK_SUCCESS }
    }

    pub fn shrink_drawables(&mut self, _device: &Device, _queue: &Queue) {
        self.release_swapchain();
    }

    /// Destroy the framebuffers, image views and swapchain. The surface, the
    /// semaphores and the fence stay, so `configure` can build a new swapchain.
    fn release_swapchain(&mut self) {
        let Some(vk) = &self.vk else { return };
        unsafe {
            (vk.lib.vkDeviceWaitIdle)(vk.device);
            for &fb in &self.framebuffers {
                forget_framebuffer(fb);
                (vk.lib.vkDestroyFramebuffer)(vk.device, fb, std::ptr::null());
            }
            self.framebuffers.clear();
            for &v in &self.views {
                (vk.lib.vkDestroyImageView)(vk.device, v, std::ptr::null());
            }
            self.views.clear();
            destroy_semaphores(vk, &mut self.render_done_sems);
            if self.swapchain != 0 {
                (vk.lib.vkDestroySwapchainKHR)(vk.device, self.swapchain, std::ptr::null());
                self.swapchain = 0;
            }
        }
    }
}

/// A binary semaphore, or 0 when it could not be created.
pub(super) fn create_semaphore(vk: &VulkanCore) -> VkSemaphore {
    #[repr(C)]
    struct SemInfo {
        s_type: u32,
        p_next: *const c_void,
        flags: u32,
    }
    let info = SemInfo { s_type: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, p_next: std::ptr::null(), flags: 0 };
    let mut sem = 0u64;
    // SAFETY: `info` is a valid create info and outlives the call.
    let created = vk_try("vkCreateSemaphore", || unsafe {
        (vk.lib.vkCreateSemaphore)(vk.device, &info as *const _ as *const c_void, std::ptr::null(), &mut sem)
    });
    if created { sem } else { 0 }
}

/// Destroy and forget `sems`. Callers make sure the device is idle first.
fn destroy_semaphores(vk: &VulkanCore, sems: &mut Vec<VkSemaphore>) {
    for sem in sems.drain(..).filter(|&s| s != 0) {
        // SAFETY: created from `vk.device`; the device is idle.
        unsafe { (vk.lib.vkDestroySemaphore)(vk.device, sem, std::ptr::null()) };
    }
}

/// A closed window must give back its swapchain images: they are the largest
/// allocation a window owns. The renderer is dropped before its window
/// (`app::State` field order), so the display connection is still open here.
impl Drop for Surface {
    fn drop(&mut self) {
        self.release_swapchain();
        let Some(vk) = &self.vk else { return };
        // SAFETY: the handles were created from `vk` by `Surface::new`, the
        // device is idle (`release_swapchain`) and nothing else refers to them.
        unsafe {
            if self.image_avail_sem != 0 {
                (vk.lib.vkDestroySemaphore)(vk.device, self.image_avail_sem, std::ptr::null());
            }
            if self.fence != 0 {
                vk.in_flight.lock().release(self.fence);
                (vk.lib.vkDestroyFence)(vk.device, self.fence, std::ptr::null());
            }
            if self.surface_khr != 0 {
                (vk.lib.vkDestroySurfaceKHR)(vk.instance, self.surface_khr, std::ptr::null());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A transparent window takes the first alpha mode the compositor offers,
    /// premultiplied first; an opaque one (or none offered) is opaque. Only
    /// the premultiplied mode reads the frame as premultiplied.
    #[test]
    fn composite_alpha_prefers_premultiplied_when_transparent() {
        let all = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR
            | VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR
            | VK_COMPOSITE_ALPHA_POST_MULTIPLIED_BIT_KHR
            | VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR;
        assert_eq!(pick_composite_alpha(true, all), (VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR, true));
        let no_pre = all & !VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR;
        assert_eq!(pick_composite_alpha(true, no_pre), (VK_COMPOSITE_ALPHA_POST_MULTIPLIED_BIT_KHR, false));
        let inherit = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR | VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR;
        assert_eq!(pick_composite_alpha(true, inherit), (VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR, false));
        assert_eq!(
            pick_composite_alpha(true, VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR),
            (VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR, false)
        );
        assert_eq!(pick_composite_alpha(false, all), (VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR, false));
    }

    #[test]
    fn framebuffer_target_tracks_register_and_forget() {
        // Handles unlikely to collide with a real framebuffer in other tests.
        let fb = 0xDEAD_0001;
        let target = |width, height| FramebufferTarget { width, height, clear_pass: 7, load_pass: 8 };
        assert_eq!(framebuffer_target(fb), None);
        register_framebuffer(fb, target(968, 620));
        assert_eq!(framebuffer_target(fb), Some(target(968, 620)));
        register_framebuffer(fb, target(1200, 800));
        assert_eq!(framebuffer_target(fb), Some(target(1200, 800)));
        forget_framebuffer(fb);
        assert_eq!(framebuffer_target(fb), None);
    }

    /// Failure paths of one frame, on a real window and device. Each test
    /// makes a Vulkan call fail without running it (see `ffi::fault`), so
    /// the driver is left as a real failure would leave it.
    mod faults {
        use std::time::Duration;

        use super::super::super::device::shared_device_and_queue;
        use super::super::super::pass::CommandEncoder;
        use super::*;

        const FRAME_TIMEOUT: Duration = Duration::from_secs(10);

        struct Rig {
            device: Arc<Device>,
            queue: Arc<Queue>,
            surface: Surface,
            _window: Box<dyn RenderWindow>,
            // Last: released after the surface is gone.
            _frames: parking_lot::MutexGuard<'static, ()>,
        }

        /// A surface on a real X11 window; `None` (the test is skipped)
        /// without a display, a GPU or a window the GPU can present to.
        fn rig() -> Option<Rig> {
            if std::env::var_os("DISPLAY").is_none() {
                eprintln!("no X display; skipping");
                return None;
            }
            let frames = fault::GPU.lock();
            let (device, queue) = shared_device_and_queue();
            let vk = device.vk.as_ref()?;
            // Uploads other tests left pending would ride along with the
            // first frame and add their own checked calls.
            // SAFETY: the shared device is live; `GPU` is held.
            unsafe { vk.uploads.lock().flush(vk) };
            let window = crate::test_window::native_window("litty-vulkan-fault-test", 200.0, 100.0)?;
            let mut surface = Surface::new(&*window, &device);
            let config = SurfaceConfig { format: surface.default_format(), width: 200, height: 100, transparent: false };
            surface.configure(&device, &config);
            // Probing with `acquire_frame` would reset the fence without a
            // submit to signal it, and the first real frame would wait forever.
            if surface.swapchain == 0 || surface.framebuffers.is_empty() {
                eprintln!("no presentable swapchain here; skipping");
                return None;
            }
            Some(Rig { device, queue, surface, _window: window, _frames: frames })
        }

        impl Rig {
            /// Acquire a frame, draw nothing but a clear, and submit it.
            /// Returns whether a frame could be acquired.
            fn draw_frame(&mut self) -> bool {
                let Some(frame) = self.surface.acquire_frame() else { return false };
                let mut encoder = CommandEncoder::new(&self.queue);
                drop(encoder.begin_render_pass(frame.texture_ptr(), Some([0.0, 0.0, 0.0, 1.0])));
                encoder.present_and_submit(frame);
                true
            }

            fn idle(&self) -> bool {
                self.surface.wait_gpu_idle(FRAME_TIMEOUT)
            }
        }

        /// A healthy frame is what the failing ones are compared with.
        #[test]
        fn a_healthy_frame_is_submitted_and_presented() {
            let Some(mut rig) = rig() else { return };
            fault::observe();
            assert!(rig.draw_frame());
            assert!(rig.idle());
            let report = fault::finish();
            assert_eq!(report.injected(), 0);
            assert_eq!(report.count("vkQueueSubmit"), 1);
            assert_eq!(report.count("vkQueuePresentKHR"), 1);
        }

        /// A failed `vkQueueSubmit` must not be presented, and the fence the
        /// next frame waits for must still signal.
        #[test]
        fn a_failed_submit_is_not_presented_and_the_next_frame_runs() {
            let Some(mut rig) = rig() else { return };
            fault::fail_named("vkQueueSubmit", 1);
            assert!(rig.draw_frame());
            let report = fault::finish();
            assert_eq!(report.injected(), 1);
            assert_eq!(report.count("vkQueuePresentKHR"), 0, "a frame that never ran is not presented");
            assert!(rig.idle(), "the give-up submit signals the fence");

            assert!(rig.draw_frame(), "the next frame can be acquired");
            assert!(rig.idle());
        }

        /// If even the give-up submit fails, an empty submit still signals
        /// the fence, or the next acquire would wait for it forever.
        #[test]
        fn when_the_give_up_submit_fails_too_the_fence_still_signals() {
            let Some(mut rig) = rig() else { return };
            fault::fail_named("vkQueueSubmit", 2);
            assert!(rig.draw_frame());
            let report = fault::finish();
            assert_eq!(report.injected(), 2);
            assert!(rig.idle(), "an empty submit signals the fence");
            assert!(rig.draw_frame());
            assert!(rig.idle());
        }

        #[test]
        fn a_frame_that_cannot_begin_recording_is_given_up() {
            let Some(mut rig) = rig() else { return };
            fault::fail_named("vkBeginCommandBuffer", 1);
            assert!(rig.draw_frame());
            let report = fault::finish();
            assert_eq!(report.injected(), 1);
            assert_eq!(report.count("vkQueueSubmit"), 1, "only the give-up submit");
            assert_eq!(report.count("vkQueuePresentKHR"), 0);
            assert!(rig.idle());
            assert!(rig.draw_frame());
            assert!(rig.idle());
        }

        #[test]
        fn a_frame_that_cannot_end_recording_is_given_up() {
            let Some(mut rig) = rig() else { return };
            // Twice: an upload batch another test opened meanwhile is ended
            // first, in the same submission, and must not take the frame's
            // place as the failing call.
            fault::fail_named("vkEndCommandBuffer", 2);
            assert!(rig.draw_frame());
            let report = fault::finish();
            assert!(report.injected() >= 1);
            assert_eq!(report.count("vkQueuePresentKHR"), 0);
            assert!(rig.idle());
            assert!(rig.draw_frame());
            assert!(rig.idle());
        }

        /// A present error other than a stale swapchain is reported, and the
        /// next frame still renders. The present is made and only its result
        /// replaced: a failed present still consumes its wait semaphore and
        /// releases the image, and skipping it would hold an image the next
        /// acquire may need (`VUID-vkAcquireNextImageKHR-surface-07783`).
        #[test]
        fn a_failed_present_leaves_the_next_frame_working() {
            let Some(mut rig) = rig() else { return };
            fault::fail_named("vkQueuePresentKHR", 1);
            assert!(rig.draw_frame());
            let report = fault::finish();
            assert_eq!(report.injected(), 1);
            assert!(rig.idle());
            assert!(rig.draw_frame());
            assert!(rig.idle());
        }

        /// No swapchain means no frame, not a crash; the next configure
        /// builds one.
        #[test]
        fn a_failed_swapchain_means_no_frame_until_it_is_rebuilt() {
            let Some(mut rig) = rig() else { return };
            let config = SurfaceConfig { format: rig.surface.default_format(), width: 300, height: 200, transparent: false };
            fault::fail_named("vkCreateSwapchainKHR", 1);
            rig.surface.configure(&rig.device, &config);
            assert_eq!(fault::finish().injected(), 1);
            assert!(rig.surface.acquire_frame().is_none());

            rig.surface.configure(&rig.device, &config);
            assert!(rig.draw_frame());
            assert!(rig.idle());
        }

        /// Image views, framebuffers and semaphores are created one per
        /// swapchain image; a failure at any of them leaves the surface
        /// without frames (or fully built) and never with a null handle.
        #[test]
        fn a_failure_while_building_the_swapchain_never_leaves_a_half_built_one() {
            let Some(mut rig) = rig() else { return };
            let config = SurfaceConfig { format: rig.surface.default_format(), width: 320, height: 240, transparent: false };
            fault::observe();
            rig.surface.configure(&rig.device, &config);
            let checks = fault::finish().checked();
            assert!(checks > 0, "configure checks its Vulkan results");
            for n in 0..checks {
                fault::fail_nth(n);
                rig.surface.configure(&rig.device, &config);
                let report = fault::finish();
                // The window system may hand out fewer images this time
                // (each adds its own checks): then nothing was failed.
                assert_eq!(report.injected(), usize::from(n < report.checked()), "check {n} of {checks}");
                if rig.draw_frame() {
                    assert!(rig.idle(), "a surface that gives frames gives working ones (failure at check {n})");
                }
                // The next configure (a resize, a reload) recovers.
                rig.surface.configure(&rig.device, &config);
                assert!(rig.draw_frame(), "no frame after recovering from a failure at check {n} of {checks}");
                assert!(rig.idle());
            }
        }
    }

    fn caps(current: (u32, u32), min: (u32, u32), max: (u32, u32)) -> VkSurfaceCapabilitiesKHR {
        VkSurfaceCapabilitiesKHR {
            current_extent: VkExtent2D { width: current.0, height: current.1 },
            min_image_extent: VkExtent2D { width: min.0, height: min.1 },
            max_image_extent: VkExtent2D { width: max.0, height: max.1 },
            ..VkSurfaceCapabilitiesKHR::default()
        }
    }

    fn extent(c: &VkSurfaceCapabilitiesKHR, w: u32, h: u32) -> Option<(u32, u32)> {
        swapchain_extent(c, w, h).map(|e| (e.width, e.height))
    }

    #[test]
    fn swapchain_extent_follows_a_fixed_surface_size() {
        // X11: the surface dictates the extent; a stale request must not be used.
        let c = caps((1200, 800), (1200, 800), (1200, 800));
        assert_eq!(extent(&c, 968, 620), Some((1200, 800)));
    }

    #[test]
    fn swapchain_extent_clamps_a_free_surface_size() {
        // Wayland: 0xFFFFFFFF means "the swapchain decides", within the limits.
        let c = caps((u32::MAX, u32::MAX), (1, 1), (4096, 4096));
        assert_eq!(extent(&c, 968, 620), Some((968, 620)));
        assert_eq!(extent(&c, 9000, 0), Some((4096, 1)));
    }

    #[test]
    fn swapchain_extent_is_none_for_a_zero_area_surface() {
        // Minimised window, or a failed capabilities query (all zero).
        assert_eq!(extent(&caps((0, 0), (0, 0), (0, 0)), 968, 620), None);
        assert_eq!(extent(&VkSurfaceCapabilitiesKHR::default(), 968, 620), None);
    }
}
