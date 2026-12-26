//! Vulkan instance, physical/logical device, SPIR-V shader modules, and cached graphics pipelines.

use std::ffi::{c_char, c_void, CStr};
use std::sync::Arc;

use super::ffi::*;
use crate::render::backend::TextureFormat;

const SHADER_SPV: &[u8] = include_bytes!("../../shaders/shader.spv");
const IMAGE_SPV: &[u8] = include_bytes!("../../shaders/image.spv");
const PREMULTIPLY_SPV: &[u8] = include_bytes!("../../shaders/premultiply.spv");

pub struct VulkanCore {
    pub(super) lib: VkLib,
    pub(super) instance: VkInstance,
    pub(super) phys: VkPhysicalDevice,
    pub(super) device: VkDevice,
    pub(super) queue: VkQueue,
    /// Family of `queue`; a window's surface must support presenting from it.
    pub(super) queue_family: u32,
    pub(super) mem_props: VkPhysicalDeviceMemoryProperties,
    #[allow(dead_code)]
    pub(super) cmd_pool: VkCommandPool,
    pub(super) upload_cmd: VkCommandBuffer,
    #[allow(dead_code)]
    pub(super) desc_pool: VkDescriptorPool,
    /// One set per sampled texture, for the image pipeline; sets are freed
    /// with their texture, so the pool allows it.
    pub(super) image_desc_pool: VkDescriptorPool,
    /// Descriptor pools are not thread safe; guards `image_desc_pool`.
    pub(super) image_pool_lock: parking_lot::Mutex<()>,
    /// Pending texture uploads, submitted with the next frame. Lock order:
    /// `uploads` before `in_flight`.
    pub(super) uploads: parking_lot::Mutex<super::upload::Uploads>,
    pub(super) shader_mod: VkShaderModule,
    pub(super) image_mod: VkShaderModule,
    pub(super) premultiply_mod: VkShaderModule,
    #[allow(dead_code)]
    pub(super) cells_dset_layout: VkDescriptorSetLayout,
    pub(super) cells_pipe_layout: VkPipelineLayout,
    #[allow(dead_code)]
    pub(super) image_dset_layout: VkDescriptorSetLayout,
    pub(super) image_pipe_layout: VkPipelineLayout,
    /// The image descriptor set plus `POSTFX_PUSH_SIZE` bytes of push
    /// constants, for `custom-shader` passes.
    pub(super) postfx_pipe_layout: VkPipelineLayout,
    pub(super) nearest_sampler: VkSampler,
    pub(super) linear_sampler: VkSampler,
    pub(super) cells_dsets: [VkDescriptorSet; 2],
    pub(super) cells_ubufs: [(VkBuffer, *mut u8); 2],
    pub(super) image_ubuf: (VkBuffer, *mut u8),
    /// Every window records into `upload_cmd`, `cells_dsets` and the uniform
    /// buffers, so they may be reused only once the last frame submitted from
    /// them, by any window, has finished. See `wait_for_last_frame`.
    pub(super) in_flight: parking_lot::Mutex<InFlight>,
}

/// The fence of the last frame submitted from the shared frame state, until
/// someone waited for it. A surface's own fence only covers its own frames.
#[derive(Default)]
pub(super) struct InFlight(VkFence);

impl InFlight {
    /// A frame was submitted; `fence` signals when it has finished.
    pub(super) fn submitted(&mut self, fence: VkFence) {
        self.0 = fence;
    }

    /// The fence to wait for before the shared frame state is reused, if any.
    /// The caller waits for it, so it is not returned again.
    pub(super) fn take(&mut self) -> Option<VkFence> {
        let fence = std::mem::take(&mut self.0);
        (fence != 0).then_some(fence)
    }

    /// The surface owning `fence` has waited for it and is about to reset or
    /// destroy it; a reset fence would never signal again.
    pub(super) fn release(&mut self, fence: VkFence) {
        if self.0 == fence {
            self.0 = 0;
        }
    }
}

impl VulkanCore {
    /// Block until the last submitted frame, from any window, has finished,
    /// so `upload_cmd`, `cells_dsets` and the uniform buffers are free to
    /// reset and rewrite. For a frame this only blocks when another window
    /// submitted after this one acquired its image, since a surface waits for
    /// its own fence then; an upload outside a frame may wait for its own.
    pub(super) fn wait_for_last_frame(&self) {
        // The lock is held while waiting so the fence's surface cannot
        // destroy it meanwhile (`Surface::drop` releases it under this lock).
        let mut in_flight = self.in_flight.lock();
        if let Some(fence) = in_flight.take() {
            // SAFETY: `fence` belongs to `self.device` and stays alive while
            // it is recorded here (see `InFlight::release`).
            unsafe { (self.lib.vkWaitForFences)(self.device, 1, &fence, 1, u64::MAX) };
        }
    }
}

unsafe impl Send for VulkanCore {}
unsafe impl Sync for VulkanCore {}

#[derive(Clone)]
pub struct Device {
    pub(super) vk: Option<Arc<VulkanCore>>,
}

#[derive(Clone)]
pub struct Queue {
    pub(super) vk: Option<Arc<VulkanCore>>,
}

#[derive(Clone)]
pub struct RenderPipelines {
    pub cells: ObjPtr,
    pub corner: ObjPtr,
    /// Multiplies a translucent frame's colors by their alpha.
    pub premultiply: ObjPtr,
    pub image: ObjPtr,
    pub render_pass_clear: u64,
    pub render_pass_load: u64,
}

static SHARED_VK: parking_lot::Mutex<Option<(Arc<Device>, Arc<Queue>)>> = parking_lot::Mutex::new(None);
pub(super) static SHARED_PIPES: parking_lot::Mutex<Option<(TextureFormat, RenderPipelines)>> =
    parking_lot::Mutex::new(None);

/// Bytes of push constants a `custom-shader` pass gets (`postfx::Globals`);
/// Vulkan guarantees at least 128.
pub(super) const POSTFX_PUSH_SIZE: u32 = 64;

/// Sampled textures that can own an image descriptor set at once (glyph
/// atlases plus inline images; a terminal keeps at most 1024 images).
const IMAGE_DESCRIPTOR_SETS: u32 = 2048;

/// Window systems a surface can be created for, in no particular order.
const WINDOW_SYSTEM_EXTENSIONS: [&CStr; 3] =
    [c"VK_KHR_wayland_surface", c"VK_KHR_xlib_surface", c"VK_KHR_xcb_surface"];

/// `VK_KHR_surface` plus each window-system extension the loader offers.
/// Asking for one it lacks fails the whole instance, so only those are
/// requested. `None` when no window could be presented to at all.
fn instance_extensions(available: &[&CStr]) -> Option<Vec<&'static CStr>> {
    let surface = c"VK_KHR_surface";
    if !available.contains(&surface) {
        return None;
    }
    let mut extensions = vec![surface];
    extensions.extend(WINDOW_SYSTEM_EXTENSIONS.into_iter().filter(|e| available.contains(e)));
    (extensions.len() > 1).then_some(extensions)
}

const SWAPCHAIN_EXTENSION: &CStr = c"VK_KHR_swapchain";
/// `shader.spv` declares `SPV_KHR_storage_buffer_storage_class`, which needs
/// Vulkan 1.1 or this extension (`VUID-VkShaderModuleCreateInfo-pCode-08742`).
const STORAGE_BUFFER_CLASS_EXTENSION: &CStr = c"VK_KHR_storage_buffer_storage_class";

/// The API version to ask the instance for: 1.1 when the loader has it.
/// A 1.0 loader (no `vkEnumerateInstanceVersion`) rejects anything higher.
fn instance_api_version(loader: Option<u32>) -> u32 {
    match loader {
        Some(v) if v >= VK_API_VERSION_1_1 => VK_API_VERSION_1_1,
        _ => VK_API_VERSION_1_0,
    }
}

/// What device selection needs to know about one physical device.
#[derive(Clone, Copy, Debug)]
struct DeviceInfo {
    device_type: u32,
    api_version: u32,
    graphics_family: Option<u32>,
    swapchain: bool,
    storage_buffer_class: bool,
}

/// Device extensions to enable on `info`, or `None` when it cannot present
/// or cannot run `shader.spv`. The usable version is the lower of the
/// instance's and the device's.
fn device_extensions(info: &DeviceInfo, instance_api: u32) -> Option<Vec<&'static CStr>> {
    if info.graphics_family.is_none() || !info.swapchain {
        return None;
    }
    if instance_api.min(info.api_version) >= VK_API_VERSION_1_1 {
        Some(vec![SWAPCHAIN_EXTENSION])
    } else if info.storage_buffer_class {
        Some(vec![SWAPCHAIN_EXTENSION, STORAGE_BUFFER_CLASS_EXTENSION])
    } else {
        None
    }
}

/// The device to use: the first usable GPU in enumeration order, else the
/// first usable software renderer (lavapipe). The loader and Mesa's
/// device-select layer already put the system's preferred GPU first (and
/// honour `MESA_VK_DEVICE_SELECT`), so only CPU devices are moved back.
fn pick_device(infos: &[DeviceInfo], instance_api: u32) -> Option<usize> {
    let usable = |i: &usize| device_extensions(&infos[*i], instance_api).is_some();
    let is_cpu = |i: &usize| infos[*i].device_type == VK_PHYSICAL_DEVICE_TYPE_CPU;
    let all = || (0..infos.len()).filter(usable);
    all().find(|i| !is_cpu(i)).or_else(|| all().next())
}

/// Index of the first queue family that can run graphics commands.
fn graphics_family(families: &[VkQueueFamilyProperties]) -> Option<u32> {
    families
        .iter()
        .position(|f| f.queue_count > 0 && f.queue_flags & VK_QUEUE_GRAPHICS_BIT != 0)
        .map(|i| i as u32)
}

type GetInstanceProcAddr = unsafe extern "C" fn(VkInstance, *const c_char) -> *const c_void;
/// `vkDestroy*` / `vkFree*` for a non-dispatchable child of a device.
type DestroyChild = unsafe extern "C" fn(VkDevice, u64, *const c_void);

/// What `VulkanCore::try_init` has created so far. Dropping it destroys all
/// of it, newest first, so a setup that fails part way leaves nothing
/// behind; `keep` hands everything over once setup has succeeded.
struct Partial {
    get_proc: GetInstanceProcAddr,
    instance: VkInstance,
    /// Null until the device exists.
    device: VkDevice,
    /// Children of `device` in creation order, with the call that destroys each.
    children: Vec<(&'static CStr, u64)>,
}

impl Partial {
    fn new(get_proc: GetInstanceProcAddr, instance: VkInstance) -> Self {
        Self { get_proc, instance, device: std::ptr::null_mut(), children: Vec::new() }
    }

    /// Record a child of the device; a null handle (creation failed) is skipped.
    fn child(&mut self, destroy: &'static CStr, handle: u64) {
        if handle != 0 {
            self.children.push((destroy, handle));
        }
    }

    /// Setup succeeded: everything recorded now belongs to the caller.
    fn keep(mut self) {
        self.children.clear();
        self.device = std::ptr::null_mut();
        self.instance = std::ptr::null_mut();
    }

    /// The entry point `name` resolves to for this instance. Every one asked
    /// for is core Vulkan 1.0, so a missing one is a broken loader: reported,
    /// and that object is left behind.
    unsafe fn load(&self, name: &CStr) -> Option<*const c_void> {
        let p = unsafe { (self.get_proc)(self.instance, name.as_ptr()) };
        if p.is_null() {
            eprintln!("litty: the Vulkan loader has no {name:?}; a failed setup leaves objects behind");
            return None;
        }
        Some(p)
    }
}

impl Drop for Partial {
    #[allow(clippy::missing_transmute_annotations)]
    fn drop(&mut self) {
        // SAFETY: every handle was created from `instance` / `device` by
        // `try_init`, nothing was submitted to the device, and children go
        // before their device, the device before its instance.
        unsafe {
            // A parent must outlive its children: if a child cannot be
            // destroyed, its device and instance are left behind too.
            let mut device_gone = true;
            if !self.device.is_null() {
                let mut children_gone = true;
                for &(destroy, handle) in self.children.iter().rev() {
                    if let Some(p) = self.load(destroy) {
                        let destroy_child: DestroyChild = std::mem::transmute(p);
                        destroy_child(self.device, handle, std::ptr::null());
                        released(destroy.to_str().unwrap_or_default());
                    } else {
                        children_gone = false;
                    }
                }
                if !children_gone {
                    device_gone = false;
                } else if let Some(p) = self.load(c"vkDestroyDevice") {
                    let destroy_device: unsafe extern "C" fn(VkDevice, *const c_void) = std::mem::transmute(p);
                    destroy_device(self.device, std::ptr::null());
                    released("vkDestroyDevice");
                } else {
                    device_gone = false;
                }
            }
            if device_gone
                && !self.instance.is_null()
                && let Some(p) = self.load(c"vkDestroyInstance")
            {
                let destroy_instance: unsafe extern "C" fn(VkInstance, *const c_void) = std::mem::transmute(p);
                destroy_instance(self.instance, std::ptr::null());
                released("vkDestroyInstance");
            }
        }
    }
}

impl VulkanCore {
    #[allow(non_snake_case)]
    // `load_fn!` transmutes to the fn-pointer type of the struct field it initialises; spelling out
    // each of those signatures a second time at the call site would only duplicate `VulkanFns`.
    #[allow(clippy::missing_transmute_annotations)]
    unsafe fn try_init() -> Option<Arc<Self>> {
        unsafe {
            let handle = libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if handle.is_null() {
                return None;
            }
            let gipa_ptr = libc::dlsym(handle, c"vkGetInstanceProcAddr".as_ptr());
            if gipa_ptr.is_null() {
                return None;
            }
            let vkGetInstanceProcAddr: unsafe extern "C" fn(VkInstance, *const c_char) -> *const c_void =
                std::mem::transmute(gipa_ptr);

            let vkCreateInstance: unsafe extern "C" fn(*const c_void, *const c_void, *mut VkInstance) -> i32 =
                std::mem::transmute(vkGetInstanceProcAddr(std::ptr::null_mut(), c"vkCreateInstance".as_ptr()));

            #[repr(C)]
            struct AppInfo {
                s_type: u32,
                p_next: *const c_void,
                p_app_name: *const c_char,
                app_ver: u32,
                p_eng_name: *const c_char,
                eng_ver: u32,
                api_ver: u32,
            }
            #[repr(C)]
            struct InstInfo {
                s_type: u32,
                p_next: *const c_void,
                flags: u32,
                p_app_info: *const AppInfo,
                layer_count: u32,
                pp_layers: *const *const c_char,
                ext_count: u32,
                pp_exts: *const *const c_char,
            }
            let loader_version = {
                let p = vkGetInstanceProcAddr(std::ptr::null_mut(), c"vkEnumerateInstanceVersion".as_ptr());
                if p.is_null() {
                    None
                } else {
                    let enumerate: unsafe extern "C" fn(*mut u32) -> i32 = std::mem::transmute(p);
                    let mut version = 0u32;
                    (enumerate(&mut version) == VK_SUCCESS).then_some(version)
                }
            };
            let instance_api = instance_api_version(loader_version);
            let app_info = AppInfo {
                s_type: VK_STRUCTURE_TYPE_APPLICATION_INFO,
                p_next: std::ptr::null(),
                p_app_name: c"litty".as_ptr(),
                app_ver: 1,
                p_eng_name: c"litty".as_ptr(),
                eng_ver: 1,
                api_ver: instance_api,
            };
            let vkEnumerateInstanceExtensionProperties: unsafe extern "C" fn(
                *const c_char,
                *mut u32,
                *mut VkExtensionProperties,
            ) -> i32 = {
                let p = vkGetInstanceProcAddr(std::ptr::null_mut(), c"vkEnumerateInstanceExtensionProperties".as_ptr());
                if p.is_null() {
                    return None;
                }
                std::mem::transmute(p)
            };
            let mut ext_count = 0u32;
            vkEnumerateInstanceExtensionProperties(std::ptr::null(), &mut ext_count, std::ptr::null_mut());
            let mut ext_props =
                vec![VkExtensionProperties { extension_name: [0; 256], spec_version: 0 }; ext_count as usize];
            vkEnumerateInstanceExtensionProperties(std::ptr::null(), &mut ext_count, ext_props.as_mut_ptr());
            ext_props.truncate(ext_count as usize);
            // SAFETY: the loader NUL-terminates every name within its 256 bytes.
            let available: Vec<&CStr> =
                ext_props.iter().map(|p| CStr::from_ptr(p.extension_name.as_ptr())).collect();
            let Some(extensions) = instance_extensions(&available) else {
                eprintln!("litty: the Vulkan loader offers no window-system surface extension");
                return None;
            };
            let exts_ws: Vec<*const c_char> = extensions.iter().map(|e| e.as_ptr()).collect();
            let mut instance: VkInstance = std::ptr::null_mut();
            let inst_info = InstInfo {
                s_type: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                p_app_info: &app_info,
                layer_count: 0,
                pp_layers: std::ptr::null(),
                ext_count: exts_ws.len() as u32,
                pp_exts: exts_ws.as_ptr(),
            };
            if guarded("vkCreateInstance", || vkCreateInstance(&inst_info as *const _ as *const c_void, std::ptr::null(), &mut instance)) != VK_SUCCESS {
                eprintln!("litty: could not create a Vulkan instance");
                return None;
            }
            // From here on, every early return destroys what was created.
            let mut partial = Partial::new(vkGetInstanceProcAddr, instance);

            macro_rules! load_fn {
                ($name:ident) => {{
                    let p = vkGetInstanceProcAddr(
                        instance,
                        CStr::from_bytes_with_nul_unchecked(concat!(stringify!($name), "\0").as_bytes()).as_ptr(),
                    );
                    if p.is_null() {
                        return None;
                    }
                    std::mem::transmute(p)
                }};
            }
            macro_rules! load_opt_fn {
                ($name:ident) => {{
                    let p = vkGetInstanceProcAddr(
                        instance,
                        CStr::from_bytes_with_nul_unchecked(concat!(stringify!($name), "\0").as_bytes()).as_ptr(),
                    );
                    if p.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute(p))
                    }
                }};
            }

            let vkEnumeratePhysicalDevices: unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> i32 =
                load_fn!(vkEnumeratePhysicalDevices);
            let mut pd_count = 0u32;
            if vkEnumeratePhysicalDevices(instance, &mut pd_count, std::ptr::null_mut()) != VK_SUCCESS || pd_count == 0 {
                return None;
            }
            let mut pds = vec![std::ptr::null_mut(); pd_count as usize];
            if vkEnumeratePhysicalDevices(instance, &mut pd_count, pds.as_mut_ptr()) < VK_SUCCESS {
                return None;
            }
            pds.truncate(pd_count as usize);
            let vkGetPhysicalDeviceQueueFamilyProperties: unsafe extern "C" fn(
                VkPhysicalDevice,
                *mut u32,
                *mut VkQueueFamilyProperties,
            ) = load_fn!(vkGetPhysicalDeviceQueueFamilyProperties);
            let vkGetPhysicalDeviceProperties: unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceProperties) =
                load_fn!(vkGetPhysicalDeviceProperties);
            let vkEnumerateDeviceExtensionProperties: unsafe extern "C" fn(
                VkPhysicalDevice,
                *const c_char,
                *mut u32,
                *mut VkExtensionProperties,
            ) -> i32 = load_fn!(vkEnumerateDeviceExtensionProperties);
            let infos: Vec<DeviceInfo> = pds
                .iter()
                .map(|&candidate| {
                    let mut props = VkPhysicalDeviceProperties::default();
                    vkGetPhysicalDeviceProperties(candidate, &mut props);
                    let mut family_count = 0u32;
                    vkGetPhysicalDeviceQueueFamilyProperties(candidate, &mut family_count, std::ptr::null_mut());
                    let mut families = vec![VkQueueFamilyProperties::default(); family_count as usize];
                    vkGetPhysicalDeviceQueueFamilyProperties(candidate, &mut family_count, families.as_mut_ptr());
                    families.truncate(family_count as usize);
                    let mut ext_count = 0u32;
                    vkEnumerateDeviceExtensionProperties(candidate, std::ptr::null(), &mut ext_count, std::ptr::null_mut());
                    let mut exts =
                        vec![VkExtensionProperties { extension_name: [0; 256], spec_version: 0 }; ext_count as usize];
                    if vkEnumerateDeviceExtensionProperties(candidate, std::ptr::null(), &mut ext_count, exts.as_mut_ptr())
                        < VK_SUCCESS
                    {
                        ext_count = 0;
                    }
                    exts.truncate(ext_count as usize);
                    // SAFETY: the driver NUL-terminates every name within its 256 bytes.
                    let has = |name: &CStr| exts.iter().any(|e| CStr::from_ptr(e.extension_name.as_ptr()) == name);
                    DeviceInfo {
                        device_type: props.device_type,
                        api_version: props.api_version,
                        graphics_family: graphics_family(&families),
                        swapchain: has(SWAPCHAIN_EXTENSION),
                        storage_buffer_class: has(STORAGE_BUFFER_CLASS_EXTENSION),
                    }
                })
                .collect();
            let Some(chosen) = pick_device(&infos, instance_api) else {
                eprintln!("litty: no Vulkan device can present and run the shaders (graphics queue, VK_KHR_swapchain, Vulkan 1.1)");
                return None;
            };
            let phys = pds[chosen];
            let info = &infos[chosen];
            // `pick_device` only returns devices with both.
            let queue_family = info.graphics_family?;
            let dev_ext_names = device_extensions(info, instance_api)?;

            let vkGetPhysicalDeviceMemoryProperties: unsafe extern "C" fn(
                VkPhysicalDevice,
                *mut VkPhysicalDeviceMemoryProperties,
            ) = load_fn!(vkGetPhysicalDeviceMemoryProperties);
            let mut mem_props = VkPhysicalDeviceMemoryProperties::default();
            vkGetPhysicalDeviceMemoryProperties(phys, &mut mem_props);

            let vkCreateDevice: unsafe extern "C" fn(
                VkPhysicalDevice,
                *const c_void,
                *const c_void,
                *mut VkDevice,
            ) -> i32 = load_fn!(vkCreateDevice);
            let prio = 1.0f32;
            #[repr(C)]
            struct QueueInfo {
                s_type: u32,
                p_next: *const c_void,
                flags: u32,
                queue_family_index: u32,
                queue_count: u32,
                p_priorities: *const f32,
            }
            #[repr(C)]
            struct DevInfo {
                s_type: u32,
                p_next: *const c_void,
                flags: u32,
                queue_info_count: u32,
                p_queue_infos: *const QueueInfo,
                layer_count: u32,
                pp_layers: *const *const c_char,
                ext_count: u32,
                pp_exts: *const *const c_char,
                p_features: *const c_void,
            }
            let q_info = QueueInfo {
                s_type: VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                queue_family_index: queue_family,
                queue_count: 1,
                p_priorities: &prio,
            };
            let dev_exts: Vec<*const c_char> = dev_ext_names.iter().map(|e| e.as_ptr()).collect();
            let dev_info = DevInfo {
                s_type: VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                queue_info_count: 1,
                p_queue_infos: &q_info,
                layer_count: 0,
                pp_layers: std::ptr::null(),
                ext_count: dev_exts.len() as u32,
                pp_exts: dev_exts.as_ptr(),
                p_features: std::ptr::null(),
            };
            let mut device: VkDevice = std::ptr::null_mut();
            // Without VK_KHR_swapchain nothing could ever be presented, so a
            // device created without it would only fail later.
            if guarded("vkCreateDevice", || vkCreateDevice(phys, &dev_info as *const _ as *const c_void, std::ptr::null(), &mut device)) != VK_SUCCESS {
                eprintln!("litty: could not create the Vulkan device");
                return None;
            }
            partial.device = device;

            let lib = VkLib {
                _handle: handle,
                vkGetInstanceProcAddr,
                vkCreateInstance,
                vkEnumeratePhysicalDevices,
                vkGetPhysicalDeviceMemoryProperties,
                vkCreateDevice,
                vkGetDeviceQueue: load_fn!(vkGetDeviceQueue),
                vkCreateBuffer: load_fn!(vkCreateBuffer),
                vkDestroyBuffer: load_fn!(vkDestroyBuffer),
                vkGetBufferMemoryRequirements: load_fn!(vkGetBufferMemoryRequirements),
                vkAllocateMemory: load_fn!(vkAllocateMemory),
                vkFreeMemory: load_fn!(vkFreeMemory),
                vkBindBufferMemory: load_fn!(vkBindBufferMemory),
                vkMapMemory: load_fn!(vkMapMemory),
                vkCreateImage: load_fn!(vkCreateImage),
                vkDestroyImage: load_fn!(vkDestroyImage),
                vkGetImageMemoryRequirements: load_fn!(vkGetImageMemoryRequirements),
                vkBindImageMemory: load_fn!(vkBindImageMemory),
                vkCreateImageView: load_fn!(vkCreateImageView),
                vkDestroyImageView: load_fn!(vkDestroyImageView),
                vkCreateSampler: load_fn!(vkCreateSampler),
                vkCreateShaderModule: load_fn!(vkCreateShaderModule),
                vkCreateDescriptorSetLayout: load_fn!(vkCreateDescriptorSetLayout),
                vkCreatePipelineLayout: load_fn!(vkCreatePipelineLayout),
                vkCreateRenderPass: load_fn!(vkCreateRenderPass),
                vkDestroyRenderPass: load_fn!(vkDestroyRenderPass),
                vkDestroyShaderModule: load_fn!(vkDestroyShaderModule),
                vkDestroyPipeline: load_fn!(vkDestroyPipeline),
                vkCmdPushConstants: load_fn!(vkCmdPushConstants),
                vkCreateGraphicsPipelines: load_fn!(vkCreateGraphicsPipelines),
                vkCreateDescriptorPool: load_fn!(vkCreateDescriptorPool),
                vkAllocateDescriptorSets: load_fn!(vkAllocateDescriptorSets),
                vkUpdateDescriptorSets: load_fn!(vkUpdateDescriptorSets),
                vkFreeDescriptorSets: load_fn!(vkFreeDescriptorSets),
                vkCreateFramebuffer: load_fn!(vkCreateFramebuffer),
                vkDestroyFramebuffer: load_fn!(vkDestroyFramebuffer),
                vkCreateCommandPool: load_fn!(vkCreateCommandPool),
                vkAllocateCommandBuffers: load_fn!(vkAllocateCommandBuffers),
                vkResetCommandBuffer: load_fn!(vkResetCommandBuffer),
                vkBeginCommandBuffer: load_fn!(vkBeginCommandBuffer),
                vkEndCommandBuffer: load_fn!(vkEndCommandBuffer),
                vkCmdBeginRenderPass: load_fn!(vkCmdBeginRenderPass),
                vkCmdEndRenderPass: load_fn!(vkCmdEndRenderPass),
                vkCmdBindPipeline: load_fn!(vkCmdBindPipeline),
                vkCmdBindDescriptorSets: load_fn!(vkCmdBindDescriptorSets),
                vkCmdBindVertexBuffers: load_fn!(vkCmdBindVertexBuffers),
                vkCmdSetViewport: load_fn!(vkCmdSetViewport),
                vkCmdSetScissor: load_fn!(vkCmdSetScissor),
                vkCmdDraw: load_fn!(vkCmdDraw),
                vkCmdPipelineBarrier: load_fn!(vkCmdPipelineBarrier),
                vkCmdCopyBufferToImage: load_fn!(vkCmdCopyBufferToImage),
                vkCmdCopyImageToBuffer: load_fn!(vkCmdCopyImageToBuffer),
                vkQueueSubmit: load_fn!(vkQueueSubmit),
                vkQueueWaitIdle: load_fn!(vkQueueWaitIdle),
                vkDeviceWaitIdle: load_fn!(vkDeviceWaitIdle),
                vkCreateSemaphore: load_fn!(vkCreateSemaphore),
                vkCreateFence: load_fn!(vkCreateFence),
                vkWaitForFences: load_fn!(vkWaitForFences),
                vkResetFences: load_fn!(vkResetFences),
                vkDestroySemaphore: load_fn!(vkDestroySemaphore),
                vkDestroyFence: load_fn!(vkDestroyFence),
                vkCreateWaylandSurfaceKHR: load_opt_fn!(vkCreateWaylandSurfaceKHR),
                vkCreateXlibSurfaceKHR: load_opt_fn!(vkCreateXlibSurfaceKHR),
                vkCreateXcbSurfaceKHR: load_opt_fn!(vkCreateXcbSurfaceKHR),
                vkGetPhysicalDeviceSurfaceSupportKHR: load_fn!(vkGetPhysicalDeviceSurfaceSupportKHR),
                vkGetPhysicalDeviceSurfaceCapabilitiesKHR: load_fn!(vkGetPhysicalDeviceSurfaceCapabilitiesKHR),
                vkCreateSwapchainKHR: load_fn!(vkCreateSwapchainKHR),
                vkDestroySwapchainKHR: load_fn!(vkDestroySwapchainKHR),
                vkGetSwapchainImagesKHR: load_fn!(vkGetSwapchainImagesKHR),
                vkAcquireNextImageKHR: load_fn!(vkAcquireNextImageKHR),
                vkQueuePresentKHR: load_fn!(vkQueuePresentKHR),
                vkDestroySurfaceKHR: load_fn!(vkDestroySurfaceKHR),
            };

            let mut queue: VkQueue = std::ptr::null_mut();
            (lib.vkGetDeviceQueue)(device, queue_family, 0, &mut queue);

            #[repr(C)]
            struct PoolInfo {
                s_type: u32,
                p_next: *const c_void,
                flags: u32,
                queue_family_index: u32,
            }
            let pool_info = PoolInfo {
                s_type: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 2,
                queue_family_index: queue_family,
            };
            let mut cmd_pool = 0u64;
            // A failure from here on leaves the app without a GPU (`vk: None`),
            // which draws nothing, instead of using null handles; `partial`
            // destroys what was created.
            if !vk_try("vkCreateCommandPool", || (lib.vkCreateCommandPool)(device, &pool_info as *const _ as *const c_void, std::ptr::null(), &mut cmd_pool)) {
                return None;
            }
            // Its command buffers go with it.
            partial.child(c"vkDestroyCommandPool", cmd_pool);

            #[repr(C)]
            struct CmdAlloc {
                s_type: u32,
                p_next: *const c_void,
                command_pool: VkCommandPool,
                level: u32,
                count: u32,
            }
            let cmd_alloc = CmdAlloc {
                s_type: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                p_next: std::ptr::null(),
                command_pool: cmd_pool,
                level: 0,
                count: 2,
            };
            // The frame's command buffer and the upload batch's.
            let mut cmds: [VkCommandBuffer; 2] = [std::ptr::null_mut(); 2];
            if !vk_try("vkAllocateCommandBuffers", || (lib.vkAllocateCommandBuffers)(device, &cmd_alloc as *const _ as *const c_void, cmds.as_mut_ptr())) {
                return None;
            }
            let [upload_cmd, batch_cmd] = cmds;

            let shader_mod = create_shader_module(&lib, device, SHADER_SPV);
            let image_mod = create_shader_module(&lib, device, IMAGE_SPV);
            let premultiply_mod = create_shader_module(&lib, device, PREMULTIPLY_SPV);
            let nearest_sampler = create_vk_sampler(&lib, device, VK_FILTER_NEAREST);
            let linear_sampler = create_vk_sampler(&lib, device, VK_FILTER_LINEAR);
            partial.child(c"vkDestroyShaderModule", shader_mod);
            partial.child(c"vkDestroyShaderModule", image_mod);
            partial.child(c"vkDestroyShaderModule", premultiply_mod);
            partial.child(c"vkDestroySampler", nearest_sampler);
            partial.child(c"vkDestroySampler", linear_sampler);
            if [shader_mod, image_mod, premultiply_mod, nearest_sampler, linear_sampler].contains(&0) {
                return None;
            }

            #[repr(C)]
            #[derive(Copy, Clone)]
            struct Binding {
                binding: u32,
                descriptor_type: u32,
                descriptor_count: u32,
                stage_flags: u32,
                p_immutable_samplers: *const VkSampler,
            }
            #[repr(C)]
            struct DsetLayoutInfo {
                s_type: u32,
                p_next: *const c_void,
                flags: u32,
                binding_count: u32,
                p_bindings: *const Binding,
            }
            let cells_bindings = [
                Binding { binding: 0, descriptor_type: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_ALL_GRAPHICS, p_immutable_samplers: std::ptr::null() },
                Binding { binding: 1, descriptor_type: VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_FRAGMENT_BIT, p_immutable_samplers: std::ptr::null() },
                Binding { binding: 2, descriptor_type: VK_DESCRIPTOR_TYPE_SAMPLER, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_FRAGMENT_BIT, p_immutable_samplers: std::ptr::null() },
                Binding { binding: 3, descriptor_type: VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_FRAGMENT_BIT, p_immutable_samplers: std::ptr::null() },
                Binding { binding: 4, descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_VERTEX_BIT, p_immutable_samplers: std::ptr::null() },
                Binding { binding: 5, descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_VERTEX_BIT, p_immutable_samplers: std::ptr::null() },
            ];
            let cells_dl_info = DsetLayoutInfo {
                s_type: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                binding_count: cells_bindings.len() as u32,
                p_bindings: cells_bindings.as_ptr(),
            };
            let mut cells_dset_layout = 0u64;
            if !vk_try("vkCreateDescriptorSetLayout", || (lib.vkCreateDescriptorSetLayout)(device, &cells_dl_info as *const _ as *const c_void, std::ptr::null(), &mut cells_dset_layout)) {
                return None;
            }
            partial.child(c"vkDestroyDescriptorSetLayout", cells_dset_layout);

            let image_bindings = [
                Binding { binding: 0, descriptor_type: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_ALL_GRAPHICS, p_immutable_samplers: std::ptr::null() },
                Binding { binding: 1, descriptor_type: VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_FRAGMENT_BIT, p_immutable_samplers: std::ptr::null() },
                Binding { binding: 2, descriptor_type: VK_DESCRIPTOR_TYPE_SAMPLER, descriptor_count: 1, stage_flags: VK_SHADER_STAGE_FRAGMENT_BIT, p_immutable_samplers: std::ptr::null() },
            ];
            let image_dl_info = DsetLayoutInfo {
                s_type: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                binding_count: image_bindings.len() as u32,
                p_bindings: image_bindings.as_ptr(),
            };
            let mut image_dset_layout = 0u64;
            if !vk_try("vkCreateDescriptorSetLayout", || (lib.vkCreateDescriptorSetLayout)(device, &image_dl_info as *const _ as *const c_void, std::ptr::null(), &mut image_dset_layout)) {
                return None;
            }
            partial.child(c"vkDestroyDescriptorSetLayout", image_dset_layout);

            #[repr(C)]
            struct PipeLayoutInfo {
                s_type: u32,
                p_next: *const c_void,
                flags: u32,
                set_layout_count: u32,
                p_set_layouts: *const VkDescriptorSetLayout,
                push_constant_range_count: u32,
                p_push_constant_ranges: *const c_void,
            }
            let mut cells_pipe_layout = 0u64;
            let c_pl_info = PipeLayoutInfo {
                s_type: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                set_layout_count: 1,
                p_set_layouts: &cells_dset_layout,
                push_constant_range_count: 0,
                p_push_constant_ranges: std::ptr::null(),
            };
            if !vk_try("vkCreatePipelineLayout", || (lib.vkCreatePipelineLayout)(device, &c_pl_info as *const _ as *const c_void, std::ptr::null(), &mut cells_pipe_layout)) {
                return None;
            }
            partial.child(c"vkDestroyPipelineLayout", cells_pipe_layout);

            let mut image_pipe_layout = 0u64;
            let i_pl_info = PipeLayoutInfo {
                s_type: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                set_layout_count: 1,
                p_set_layouts: &image_dset_layout,
                push_constant_range_count: 0,
                p_push_constant_ranges: std::ptr::null(),
            };
            if !vk_try("vkCreatePipelineLayout", || (lib.vkCreatePipelineLayout)(device, &i_pl_info as *const _ as *const c_void, std::ptr::null(), &mut image_pipe_layout)) {
                return None;
            }
            partial.child(c"vkDestroyPipelineLayout", image_pipe_layout);

            // `custom-shader` passes sample a render target through its
            // image descriptor set; their uniforms are push constants, since
            // each pass of a frame needs its own.
            #[repr(C)]
            struct PushRange {
                stage_flags: u32,
                offset: u32,
                size: u32,
            }
            let postfx_push = PushRange { stage_flags: VK_SHADER_STAGE_FRAGMENT_BIT, offset: 0, size: POSTFX_PUSH_SIZE };
            let mut postfx_pipe_layout = 0u64;
            let p_pl_info = PipeLayoutInfo {
                s_type: VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                set_layout_count: 1,
                p_set_layouts: &image_dset_layout,
                push_constant_range_count: 1,
                p_push_constant_ranges: &postfx_push as *const PushRange as *const c_void,
            };
            if !vk_try("vkCreatePipelineLayout", || (lib.vkCreatePipelineLayout)(device, &p_pl_info as *const _ as *const c_void, std::ptr::null(), &mut postfx_pipe_layout)) {
                return None;
            }
            partial.child(c"vkDestroyPipelineLayout", postfx_pipe_layout);

            #[repr(C)]
            struct PoolSize {
                ty: u32,
                count: u32,
            }
            #[repr(C)]
            struct DescPoolInfo {
                s_type: u32,
                p_next: *const c_void,
                flags: u32,
                max_sets: u32,
                pool_size_count: u32,
                p_pool_sizes: *const PoolSize,
            }
            let pool_sizes = [
                PoolSize { ty: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, count: 64 },
                PoolSize { ty: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, count: 128 },
                PoolSize { ty: VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, count: 128 },
                PoolSize { ty: VK_DESCRIPTOR_TYPE_SAMPLER, count: 64 },
            ];
            let dp_info = DescPoolInfo {
                s_type: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                max_sets: 64,
                pool_size_count: pool_sizes.len() as u32,
                p_pool_sizes: pool_sizes.as_ptr(),
            };
            let mut desc_pool = 0u64;
            if !vk_try("vkCreateDescriptorPool", || (lib.vkCreateDescriptorPool)(device, &dp_info as *const _ as *const c_void, std::ptr::null(), &mut desc_pool)) {
                return None;
            }
            // Its descriptor sets go with it, as with `image_desc_pool`.
            partial.child(c"vkDestroyDescriptorPool", desc_pool);
            let image_pool_sizes = [
                PoolSize { ty: VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, count: IMAGE_DESCRIPTOR_SETS },
                PoolSize { ty: VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, count: IMAGE_DESCRIPTOR_SETS },
                PoolSize { ty: VK_DESCRIPTOR_TYPE_SAMPLER, count: IMAGE_DESCRIPTOR_SETS },
            ];
            let image_dp_info = DescPoolInfo {
                s_type: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: VK_DESCRIPTOR_POOL_CREATE_FREE_DESCRIPTOR_SET_BIT,
                max_sets: IMAGE_DESCRIPTOR_SETS,
                pool_size_count: image_pool_sizes.len() as u32,
                p_pool_sizes: image_pool_sizes.as_ptr(),
            };
            let mut image_desc_pool = 0u64;
            if !vk_try("vkCreateDescriptorPool", || (lib.vkCreateDescriptorPool)(device, &image_dp_info as *const _ as *const c_void, std::ptr::null(), &mut image_desc_pool)) {
                return None;
            }
            partial.child(c"vkDestroyDescriptorPool", image_desc_pool);

            #[repr(C)]
            struct DsetAlloc {
                s_type: u32,
                p_next: *const c_void,
                descriptor_pool: VkDescriptorPool,
                descriptor_set_count: u32,
                p_set_layouts: *const VkDescriptorSetLayout,
            }
            let layouts = [cells_dset_layout, cells_dset_layout];
            let mut cells_dsets = [0u64; 2];
            let ds_alloc = DsetAlloc {
                s_type: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                p_next: std::ptr::null(),
                descriptor_pool: desc_pool,
                descriptor_set_count: 2,
                p_set_layouts: layouts.as_ptr(),
            };
            if !vk_try("vkAllocateDescriptorSets", || (lib.vkAllocateDescriptorSets)(device, &ds_alloc as *const _ as *const c_void, cells_dsets.as_mut_ptr())) {
                return None;
            }

            let mut uniform_buffer = |byte_len| {
                let (buf, mem, ptr) = super::resources::alloc_host_buffer(&lib, device, &mem_props, byte_len, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT)?;
                // Recorded memory first, so the buffer is destroyed before it.
                partial.child(c"vkFreeMemory", mem);
                partial.child(c"vkDestroyBuffer", buf);
                Some((buf, ptr))
            };
            let (ubuf0, uptr0) = uniform_buffer(256)?;
            let (ubuf1, uptr1) = uniform_buffer(256)?;
            let (iubuf, iuptr) = uniform_buffer(64)?;
            partial.keep();

            Some(Arc::new(Self {
                lib,
                instance,
                phys,
                device,
                queue,
                queue_family,
                mem_props,
                cmd_pool,
                upload_cmd,
                desc_pool,
                image_desc_pool,
                image_pool_lock: parking_lot::Mutex::new(()),
                uploads: parking_lot::Mutex::new(super::upload::Uploads::new(batch_cmd)),
                shader_mod,
                image_mod,
                premultiply_mod,
                cells_dset_layout,
                cells_pipe_layout,
                image_dset_layout,
                image_pipe_layout,
                postfx_pipe_layout,
                nearest_sampler,
                linear_sampler,
                cells_dsets,
                cells_ubufs: [(ubuf0, uptr0), (ubuf1, uptr1)],
                image_ubuf: (iubuf, iuptr),
                in_flight: parking_lot::Mutex::new(InFlight::default()),
            }))
        }
    }
}

pub(super) unsafe fn create_shader_module(lib: &VkLib, device: VkDevice, spv: &[u8]) -> VkShaderModule {
    unsafe {
        #[repr(C)]
        struct ModInfo {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            code_size: usize,
            p_code: *const u32,
        }
        let aligned: Vec<u32> = spv.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
        let info = ModInfo {
            s_type: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            code_size: aligned.len() * 4,
            p_code: aligned.as_ptr(),
        };
        let mut module = 0u64;
        if !vk_try("vkCreateShaderModule", || (lib.vkCreateShaderModule)(device, &info as *const _ as *const c_void, std::ptr::null(), &mut module)) {
            return 0;
        }
        module
    }
}

unsafe fn create_vk_sampler(lib: &VkLib, device: VkDevice, filter: u32) -> VkSampler {
    unsafe {
        #[repr(C)]
        struct SamplerInfo {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            mag_filter: u32,
            min_filter: u32,
            mipmap_mode: u32,
            address_mode_u: u32,
            address_mode_v: u32,
            address_mode_w: u32,
            mip_lod_bias: f32,
            anisotropy_enable: VkBool32,
            max_anisotropy: f32,
            compare_enable: VkBool32,
            compare_op: u32,
            min_lod: f32,
            max_lod: f32,
            border_color: u32,
            unnormalized_coordinates: VkBool32,
        }
        let info = SamplerInfo {
            s_type: VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            mag_filter: filter,
            min_filter: filter,
            mipmap_mode: 0,
            address_mode_u: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            address_mode_v: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            address_mode_w: VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            mip_lod_bias: 0.0,
            anisotropy_enable: 0,
            max_anisotropy: 1.0,
            compare_enable: 0,
            compare_op: 0,
            min_lod: 0.0,
            max_lod: 0.0,
            border_color: 0,
            unnormalized_coordinates: 0,
        };
        let mut sampler = 0u64;
        if !vk_try("vkCreateSampler", || (lib.vkCreateSampler)(device, &info as *const _ as *const c_void, std::ptr::null(), &mut sampler)) {
            return 0;
        }
        sampler
    }
}

/// What a render pass draws into; it sets the layouts around the pass.
/// Passes differing only in layouts and load op are compatible, so the
/// pipelines built for the swapchain passes work in offscreen ones.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PassTarget {
    /// A swapchain image, presented afterwards.
    Swapchain,
    /// A render-target texture, sampled afterwards by the next
    /// `custom-shader` pass (tests also copy from it, `read_pixels`).
    Offscreen,
}

/// `(initial, final)` layouts of the color attachment. A clearing pass
/// discards the old contents, so it starts from `UNDEFINED`.
fn pass_layouts(target: PassTarget, clear: bool) -> (u32, u32) {
    let after = match target {
        PassTarget::Swapchain => VK_IMAGE_LAYOUT_PRESENT_SRC_KHR,
        PassTarget::Offscreen => VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
    };
    (if clear { VK_IMAGE_LAYOUT_UNDEFINED } else { after }, after)
}

/// `VkSubpassDependency`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubpassDependency {
    src_subpass: u32,
    dst_subpass: u32,
    src_stage_mask: u32,
    dst_stage_mask: u32,
    src_access_mask: u32,
    dst_access_mask: u32,
    dependency_flags: u32,
}

/// Ordering of a pass against the passes around it in the same frame. In:
/// earlier attachment writes (the previous pass on the same image) and
/// earlier samples of the image (a `custom-shader` pass reading the target
/// this one now clears) finish before it draws. Out: its writes are visible
/// to a later pass sampling the image. Every pass has the same ones, since
/// pipelines are shared between passes and must stay compatible.
fn pass_dependencies() -> [SubpassDependency; 2] {
    let draw = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
    let sample = VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT;
    [
        SubpassDependency {
            src_subpass: VK_SUBPASS_EXTERNAL,
            dst_subpass: 0,
            src_stage_mask: draw | sample,
            dst_stage_mask: draw,
            src_access_mask: VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
            dst_access_mask: VK_ACCESS_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
            dependency_flags: 0,
        },
        SubpassDependency {
            src_subpass: 0,
            dst_subpass: VK_SUBPASS_EXTERNAL,
            src_stage_mask: draw,
            dst_stage_mask: sample,
            src_access_mask: VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
            dst_access_mask: VK_ACCESS_SHADER_READ_BIT,
            dependency_flags: 0,
        },
    ]
}

unsafe fn create_render_pass(
    lib: &VkLib,
    device: VkDevice,
    format: TextureFormat,
    target: PassTarget,
    clear: bool,
) -> VkRenderPass {
    unsafe {
        #[repr(C)]
        struct AttDesc {
            flags: u32,
            format: u32,
            samples: u32,
            load_op: u32,
            store_op: u32,
            stencil_load_op: u32,
            stencil_store_op: u32,
            initial_layout: u32,
            final_layout: u32,
        }
        #[repr(C)]
        struct AttRef {
            attachment: u32,
            layout: u32,
        }
        #[repr(C)]
        struct SubpassDesc {
            flags: u32,
            pipeline_bind_point: u32,
            input_attachment_count: u32,
            p_input_attachments: *const AttRef,
            color_attachment_count: u32,
            p_color_attachments: *const AttRef,
            p_resolve_attachments: *const AttRef,
            p_depth_stencil_attachment: *const AttRef,
            preserve_attachment_count: u32,
            p_preserve_attachments: *const u32,
        }
        #[repr(C)]
        struct RpInfo {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            attachment_count: u32,
            p_attachments: *const AttDesc,
            subpass_count: u32,
            p_subpasses: *const SubpassDesc,
            dependency_count: u32,
            p_dependencies: *const c_void,
        }
        let (initial_layout, final_layout) = pass_layouts(target, clear);
        let att = AttDesc {
            flags: 0,
            format: vk_format(format),
            samples: 1,
            load_op: if clear { VK_ATTACHMENT_LOAD_OP_CLEAR } else { VK_ATTACHMENT_LOAD_OP_LOAD },
            store_op: VK_ATTACHMENT_STORE_OP_STORE,
            stencil_load_op: VK_ATTACHMENT_LOAD_OP_DONT_CARE,
            stencil_store_op: 1,
            initial_layout,
            final_layout,
        };
        let color_ref = AttRef { attachment: 0, layout: VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
        let subpass = SubpassDesc {
            flags: 0,
            pipeline_bind_point: 0,
            input_attachment_count: 0,
            p_input_attachments: std::ptr::null(),
            color_attachment_count: 1,
            p_color_attachments: &color_ref,
            p_resolve_attachments: std::ptr::null(),
            p_depth_stencil_attachment: std::ptr::null(),
            preserve_attachment_count: 0,
            p_preserve_attachments: std::ptr::null(),
        };
        let dependencies = pass_dependencies();
        let rp_info = RpInfo {
            s_type: VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            attachment_count: 1,
            p_attachments: &att,
            subpass_count: 1,
            p_subpasses: &subpass,
            dependency_count: dependencies.len() as u32,
            p_dependencies: dependencies.as_ptr() as *const c_void,
        };
        let mut rp = 0u64;
        if !vk_try("vkCreateRenderPass", || (lib.vkCreateRenderPass)(device, &rp_info as *const _ as *const c_void, std::ptr::null(), &mut rp)) {
            return 0;
        }
        rp
    }
}

/// How a pipeline's output combines with the target's pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Blend {
    /// Source over, by the source's alpha (images).
    Alpha,
    /// Color as `Alpha`; alpha keeps the larger of source and target, so
    /// default-background cells drawn over the `background-opacity` clear
    /// keep that opacity instead of stacking theirs on it.
    Cells,
    /// Fade the target by the source's alpha (rounded corners).
    CornerFade,
    /// Multiply the target's color by its own alpha, keeping the alpha:
    /// straight to premultiplied, as compositors read the frame.
    Premultiply,
    /// Write the output as is (`custom-shader` passes, as on Metal).
    Replace,
}

/// A pipeline drawing with `vertex` and `fragment` (module, entry point).
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn create_graphics_pipeline(
    lib: &VkLib,
    device: VkDevice,
    render_pass: VkRenderPass,
    pipe_layout: VkPipelineLayout,
    vertex: (VkShaderModule, &CStr),
    fragment: (VkShaderModule, &CStr),
    vertex_stride: u32,
    attrs: &[(u32, u32, u32)],
    blend: Blend,
) -> VkPipeline {
    unsafe {
        #[repr(C)]
        struct StageInfo {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            stage: u32,
            module: VkShaderModule,
            p_name: *const c_char,
            p_spec_info: *const c_void,
        }
        let stages = [
            StageInfo {
                s_type: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                stage: VK_SHADER_STAGE_VERTEX_BIT,
                module: vertex.0,
                p_name: vertex.1.as_ptr(),
                p_spec_info: std::ptr::null(),
            },
            StageInfo {
                s_type: VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                p_next: std::ptr::null(),
                flags: 0,
                stage: VK_SHADER_STAGE_FRAGMENT_BIT,
                module: fragment.0,
                p_name: fragment.1.as_ptr(),
                p_spec_info: std::ptr::null(),
            },
        ];
        #[repr(C)]
        struct VertBinding {
            binding: u32,
            stride: u32,
            input_rate: u32,
        }
        #[repr(C)]
        struct VertAttr {
            location: u32,
            binding: u32,
            format: u32,
            offset: u32,
        }
        #[repr(C)]
        struct VertInput {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            binding_count: u32,
            p_bindings: *const VertBinding,
            attr_count: u32,
            p_attrs: *const VertAttr,
        }
        let v_binding = VertBinding {
            binding: 0,
            stride: vertex_stride,
            input_rate: VK_VERTEX_INPUT_RATE_INSTANCE,
        };
        let v_attrs: Vec<VertAttr> = attrs
            .iter()
            .map(|&(loc, fmt, off)| VertAttr { location: loc, binding: 0, format: fmt, offset: off })
            .collect();
        let vert_input = VertInput {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            binding_count: if vertex_stride > 0 { 1 } else { 0 },
            p_bindings: if vertex_stride > 0 { &v_binding } else { std::ptr::null() },
            attr_count: v_attrs.len() as u32,
            p_attrs: if v_attrs.is_empty() { std::ptr::null() } else { v_attrs.as_ptr() },
        };
        #[repr(C)]
        struct InputAsm {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            topology: u32,
            primitive_restart_enable: VkBool32,
        }
        let input_asm = InputAsm {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            topology: VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP,
            primitive_restart_enable: 0,
        };
        #[repr(C)]
        struct VpState {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            viewport_count: u32,
            p_viewports: *const VkViewport,
            scissor_count: u32,
            p_scissors: *const VkRect2D,
        }
        let vp_state = VpState {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            viewport_count: 1,
            p_viewports: std::ptr::null(),
            scissor_count: 1,
            p_scissors: std::ptr::null(),
        };
        #[repr(C)]
        struct RasterState {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            depth_clamp_enable: VkBool32,
            rasterizer_discard_enable: VkBool32,
            polygon_mode: u32,
            cull_mode: u32,
            front_face: u32,
            depth_bias_enable: VkBool32,
            depth_bias_constant_factor: f32,
            depth_bias_clamp: f32,
            depth_bias_slope_factor: f32,
            line_width: f32,
        }
        let raster = RasterState {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            depth_clamp_enable: 0,
            rasterizer_discard_enable: 0,
            polygon_mode: 0,
            cull_mode: 0,
            front_face: 0,
            depth_bias_enable: 0,
            depth_bias_constant_factor: 0.0,
            depth_bias_clamp: 0.0,
            depth_bias_slope_factor: 0.0,
            line_width: 1.0,
        };
        #[repr(C)]
        struct MsState {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            rasterization_samples: u32,
            sample_shading_enable: VkBool32,
            min_sample_shading: f32,
            p_sample_mask: *const u32,
            alpha_to_coverage_enable: VkBool32,
            alpha_to_one_enable: VkBool32,
        }
        let ms = MsState {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            rasterization_samples: 1,
            sample_shading_enable: 0,
            min_sample_shading: 1.0,
            p_sample_mask: std::ptr::null(),
            alpha_to_coverage_enable: 0,
            alpha_to_one_enable: 0,
        };
        #[repr(C)]
        struct BlendAtt {
            blend_enable: VkBool32,
            src_color_blend_factor: u32,
            dst_color_blend_factor: u32,
            color_blend_op: u32,
            src_alpha_blend_factor: u32,
            dst_alpha_blend_factor: u32,
            alpha_blend_op: u32,
            color_write_mask: u32,
        }
        let blend_att = match blend {
            Blend::CornerFade => BlendAtt {
                blend_enable: 1,
                src_color_blend_factor: VK_BLEND_FACTOR_ZERO,
                dst_color_blend_factor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
                color_blend_op: VK_BLEND_OP_ADD,
                src_alpha_blend_factor: VK_BLEND_FACTOR_ZERO,
                dst_alpha_blend_factor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
                alpha_blend_op: VK_BLEND_OP_ADD,
                color_write_mask: 0xF,
            },
            Blend::Alpha => BlendAtt {
                blend_enable: 1,
                src_color_blend_factor: VK_BLEND_FACTOR_SRC_ALPHA,
                dst_color_blend_factor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
                color_blend_op: VK_BLEND_OP_ADD,
                src_alpha_blend_factor: VK_BLEND_FACTOR_ONE,
                dst_alpha_blend_factor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
                alpha_blend_op: VK_BLEND_OP_ADD,
                color_write_mask: 0xF,
            },
            Blend::Cells => BlendAtt {
                blend_enable: 1,
                src_color_blend_factor: VK_BLEND_FACTOR_SRC_ALPHA,
                dst_color_blend_factor: VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
                color_blend_op: VK_BLEND_OP_ADD,
                // `MAX` ignores the factors.
                src_alpha_blend_factor: VK_BLEND_FACTOR_ONE,
                dst_alpha_blend_factor: VK_BLEND_FACTOR_ONE,
                alpha_blend_op: VK_BLEND_OP_MAX,
                color_write_mask: 0xF,
            },
            Blend::Premultiply => BlendAtt {
                blend_enable: 1,
                src_color_blend_factor: VK_BLEND_FACTOR_ZERO,
                dst_color_blend_factor: VK_BLEND_FACTOR_DST_ALPHA,
                color_blend_op: VK_BLEND_OP_ADD,
                src_alpha_blend_factor: VK_BLEND_FACTOR_ZERO,
                dst_alpha_blend_factor: VK_BLEND_FACTOR_ONE,
                alpha_blend_op: VK_BLEND_OP_ADD,
                color_write_mask: 0xF,
            },
            Blend::Replace => BlendAtt {
                blend_enable: 0,
                src_color_blend_factor: VK_BLEND_FACTOR_ONE,
                dst_color_blend_factor: VK_BLEND_FACTOR_ZERO,
                color_blend_op: VK_BLEND_OP_ADD,
                src_alpha_blend_factor: VK_BLEND_FACTOR_ONE,
                dst_alpha_blend_factor: VK_BLEND_FACTOR_ZERO,
                alpha_blend_op: VK_BLEND_OP_ADD,
                color_write_mask: 0xF,
            },
        };
        #[repr(C)]
        struct BlendState {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            logic_op_enable: VkBool32,
            logic_op: u32,
            attachment_count: u32,
            p_attachments: *const BlendAtt,
            blend_constants: [f32; 4],
        }
        let blend = BlendState {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            logic_op_enable: 0,
            logic_op: 0,
            attachment_count: 1,
            p_attachments: &blend_att,
            blend_constants: [0.0; 4],
        };
        #[repr(C)]
        struct DynState {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            dynamic_state_count: u32,
            p_dynamic_states: *const u32,
        }
        let dyn_states = [VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR];
        let dyn_info = DynState {
            s_type: VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            dynamic_state_count: 2,
            p_dynamic_states: dyn_states.as_ptr(),
        };
        #[repr(C)]
        struct GfxPipeInfo {
            s_type: u32,
            p_next: *const c_void,
            flags: u32,
            stage_count: u32,
            p_stages: *const StageInfo,
            p_vertex_input_state: *const VertInput,
            p_input_assembly_state: *const InputAsm,
            p_tessellation_state: *const c_void,
            p_viewport_state: *const VpState,
            p_rasterization_state: *const RasterState,
            p_multisample_state: *const MsState,
            p_depth_stencil_state: *const c_void,
            p_color_blend_state: *const BlendState,
            p_dynamic_state: *const DynState,
            layout: VkPipelineLayout,
            render_pass: VkRenderPass,
            subpass: u32,
            base_pipeline_handle: VkPipeline,
            base_pipeline_index: i32,
        }
        let pipe_info = GfxPipeInfo {
            s_type: VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            p_next: std::ptr::null(),
            flags: 0,
            stage_count: 2,
            p_stages: stages.as_ptr(),
            p_vertex_input_state: &vert_input,
            p_input_assembly_state: &input_asm,
            p_tessellation_state: std::ptr::null(),
            p_viewport_state: &vp_state,
            p_rasterization_state: &raster,
            p_multisample_state: &ms,
            p_depth_stencil_state: std::ptr::null(),
            p_color_blend_state: &blend,
            p_dynamic_state: &dyn_info,
            layout: pipe_layout,
            render_pass,
            subpass: 0,
            base_pipeline_handle: 0,
            base_pipeline_index: -1,
        };
        let mut pipe = 0u64;
        // A pipeline handle of 0 makes every draw with it a no-op.
        if !vk_try("vkCreateGraphicsPipelines", || {
            (lib.vkCreateGraphicsPipelines)(device, 0, 1, &pipe_info as *const _ as *const c_void, std::ptr::null(), &mut pipe)
        }) {
            return 0;
        }
        pipe
    }
}

pub fn shared_device_and_queue() -> (Arc<Device>, Arc<Queue>) {
    let mut guard = SHARED_VK.lock();
    if let Some((d, q)) = guard.as_ref() {
        return (d.clone(), q.clone());
    }
    let vk = unsafe { VulkanCore::try_init() };
    let dev = Arc::new(Device { vk: vk.clone() });
    let queue = Arc::new(Queue { vk });
    *guard = Some((dev.clone(), queue.clone()));
    (dev, queue)
}

pub fn shared_pipelines(device: &Device, format: TextureFormat) -> RenderPipelines {
    let mut guard = SHARED_PIPES.lock();
    if let Some((fmt, ref pipes)) = *guard
        && fmt == format
    {
        return pipes.clone();
    }
    let pipes = if let Some(vk) = &device.vk {
        unsafe {
            let rp_clear = create_render_pass(&vk.lib, vk.device, format, PassTarget::Swapchain, true);
            let rp_load = create_render_pass(&vk.lib, vk.device, format, PassTarget::Swapchain, false);
            let cells = create_graphics_pipeline(
                &vk.lib,
                vk.device,
                rp_clear,
                vk.cells_pipe_layout,
                (vk.shader_mod, c"vs_main"),
                (vk.shader_mod, c"fs_main"),
                12,
                &[(0, VK_FORMAT_R32_UINT, 0), (1, VK_FORMAT_R32_UINT, 4), (2, VK_FORMAT_R32_UINT, 8)],
                Blend::Cells,
            );
            let corner = create_graphics_pipeline(
                &vk.lib,
                vk.device,
                rp_load,
                vk.cells_pipe_layout,
                (vk.shader_mod, c"vs_corner"),
                (vk.shader_mod, c"fs_corner"),
                0,
                &[],
                Blend::CornerFade,
            );
            let premultiply = create_graphics_pipeline(
                &vk.lib,
                vk.device,
                rp_load,
                vk.cells_pipe_layout,
                (vk.shader_mod, c"vs_corner"),
                (vk.premultiply_mod, c"fs_main"),
                0,
                &[],
                Blend::Premultiply,
            );
            let image = create_graphics_pipeline(
                &vk.lib,
                vk.device,
                rp_clear,
                vk.image_pipe_layout,
                (vk.image_mod, c"vs_main"),
                (vk.image_mod, c"fs_main"),
                48,
                &[(0, VK_FORMAT_R32G32B32A32_SFLOAT, 0), (1, VK_FORMAT_R32G32B32A32_SFLOAT, 16), (2, VK_FORMAT_R32G32B32A32_SFLOAT, 32)],
                Blend::Alpha,
            );
            RenderPipelines {
                cells: ObjPtr(cells),
                corner: ObjPtr(corner),
                premultiply: ObjPtr(premultiply),
                image: ObjPtr(image),
                render_pass_clear: rp_clear,
                render_pass_load: rp_load,
            }
        }
    } else {
        RenderPipelines {
            cells: ObjPtr(1),
            corner: ObjPtr(2),
            image: ObjPtr(3),
            premultiply: ObjPtr(4),
            render_pass_clear: 0,
            render_pass_load: 0,
        }
    };
    *guard = Some((format, pipes.clone()));
    pipes
}

/// Offscreen render passes per format, `(format, clear, load)`; at most one
/// entry per `TextureFormat`, created on first use and kept, like the pipelines.
static OFFSCREEN_PASSES: parking_lot::Mutex<Vec<(TextureFormat, VkRenderPass, VkRenderPass)>> =
    parking_lot::Mutex::new(Vec::new());

/// `(clear, load)` render passes for drawing into a `format` render target,
/// or `None` (reported) when they could not be created.
pub(super) fn offscreen_render_passes(vk: &VulkanCore, format: TextureFormat) -> Option<(VkRenderPass, VkRenderPass)> {
    // SAFETY: `vk.device` is a live device and `vk.lib` its function table;
    // a pass being destroyed was just created and never used.
    cached_passes(
        &mut OFFSCREEN_PASSES.lock(),
        format,
        || unsafe {
            (
                create_render_pass(&vk.lib, vk.device, format, PassTarget::Offscreen, true),
                create_render_pass(&vk.lib, vk.device, format, PassTarget::Offscreen, false),
            )
        },
        |rp| unsafe { (vk.lib.vkDestroyRenderPass)(vk.device, rp, std::ptr::null()) },
    )
}

/// The cached `(clear, load)` passes of `format`, else `create` them. Only a
/// complete pair is cached; a half-made pair is destroyed, so a failure is
/// retried on the next render target instead of handing out a null pass.
fn cached_passes(
    cache: &mut Vec<(TextureFormat, VkRenderPass, VkRenderPass)>,
    format: TextureFormat,
    create: impl FnOnce() -> (VkRenderPass, VkRenderPass),
    mut destroy: impl FnMut(VkRenderPass),
) -> Option<(VkRenderPass, VkRenderPass)> {
    if let Some(&(_, clear, load)) = cache.iter().find(|p| p.0 == format) {
        return Some((clear, load));
    }
    let (clear, load) = create();
    if clear == 0 || load == 0 {
        [clear, load].into_iter().filter(|&rp| rp != 0).for_each(&mut destroy);
        return None;
    }
    cache.push((format, clear, load));
    Some((clear, load))
}

impl Device {
    /// Whether a Vulkan device exists; without one every draw is a no-op
    /// (GPU tests skip).
    #[cfg(test)]
    pub fn has_gpu(&self) -> bool {
        self.vk.is_some()
    }

    #[inline]
    pub fn nearest_sampler(&self) -> SamplerHandle {
        self.vk.as_ref().map_or(0, |v| v.nearest_sampler)
    }

    #[inline]
    pub fn linear_sampler(&self) -> SamplerHandle {
        self.vk.as_ref().map_or(0, |v| v.linear_sampler)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every checked call while the device is set up is needed by every
    /// frame (command buffers, descriptor sets, shaders, uniform buffers),
    /// so a failure at any of them must give no device (the app then runs
    /// without a GPU) instead of one holding a null handle.
    ///
    /// Each failed setup must also destroy everything it created: a device
    /// left behind keeps its driver threads (lavapipe starts one per CPU),
    /// so this loop once used up a container's PID limit.
    #[test]
    fn device_setup_gives_no_device_at_any_failure() {
        // Instances made here share the loader with other tests' swapchains.
        let _gpu = fault::GPU.lock();
        fault::observe();
        // SAFETY: a fresh instance and device, independent of the shared one.
        let healthy = unsafe { VulkanCore::try_init() };
        let observed = fault::finish();
        let checks = observed.checked();
        if healthy.is_none() {
            eprintln!("no usable Vulkan device; skipping");
            return;
        }
        drop(healthy);
        // A new kind of object in `try_init` must be listed below, so the
        // loop checks that a failed setup destroys it too.
        for name in observed.names() {
            let creates = name.starts_with("vkCreate") || name.starts_with("vkAllocate");
            assert!(
                !creates || POOLED.contains(&name) || CREATED_AND_DESTROYED.iter().any(|(create, _)| *create == name),
                "{name} is not in CREATED_AND_DESTROYED"
            );
        }
        assert!(checks > 10, "setup checks its results ({checks} checks)");
        for n in 0..checks {
            fault::fail_nth(n);
            // SAFETY: as above.
            let core = unsafe { VulkanCore::try_init() };
            let report = fault::finish();
            assert_eq!(report.injected(), 1, "check {n} of {checks} was reached");
            assert!(core.is_none(), "a device was handed out after check {n} of {checks} failed");
            for (create, destroy) in CREATED_AND_DESTROYED {
                assert_eq!(
                    report.passed(create),
                    report.released(destroy),
                    "after check {n} ({}) failed: every {create} must be undone by {destroy}",
                    report.names()[n],
                );
            }
        }
    }

    /// Allocations freed with their pool rather than on their own.
    const POOLED: [&str; 2] = ["vkAllocateCommandBuffers", "vkAllocateDescriptorSets"];

    /// Every object `try_init` creates, with the call that destroys it.
    /// Command buffers and descriptor sets go with their pools (`POOLED`).
    const CREATED_AND_DESTROYED: [(&str, &str); 10] = [
        ("vkCreateInstance", "vkDestroyInstance"),
        ("vkCreateDevice", "vkDestroyDevice"),
        ("vkCreateCommandPool", "vkDestroyCommandPool"),
        ("vkCreateShaderModule", "vkDestroyShaderModule"),
        ("vkCreateSampler", "vkDestroySampler"),
        ("vkCreateDescriptorSetLayout", "vkDestroyDescriptorSetLayout"),
        ("vkCreatePipelineLayout", "vkDestroyPipelineLayout"),
        ("vkCreateDescriptorPool", "vkDestroyDescriptorPool"),
        ("vkCreateBuffer", "vkDestroyBuffer"),
        ("vkAllocateMemory", "vkFreeMemory"),
    ];

    #[test]
    fn instance_extensions_take_only_what_the_loader_offers() {
        // A driver build without Wayland support still gets X11 surfaces.
        let x11_only = [c"VK_KHR_surface", c"VK_KHR_xlib_surface", c"VK_KHR_xcb_surface", c"VK_EXT_debug_utils"];
        assert_eq!(
            instance_extensions(&x11_only),
            Some(vec![c"VK_KHR_surface", c"VK_KHR_xlib_surface", c"VK_KHR_xcb_surface"])
        );
        let wayland_only = [c"VK_KHR_wayland_surface", c"VK_KHR_surface"];
        assert_eq!(instance_extensions(&wayland_only), Some(vec![c"VK_KHR_surface", c"VK_KHR_wayland_surface"]));
    }

    #[test]
    fn instance_extensions_need_a_surface_and_a_window_system() {
        assert_eq!(instance_extensions(&[c"VK_KHR_xlib_surface"]), None, "no VK_KHR_surface");
        assert_eq!(instance_extensions(&[c"VK_KHR_surface"]), None, "headless driver");
        assert_eq!(instance_extensions(&[]), None);
    }

    #[test]
    fn graphics_family_skips_families_that_cannot_draw() {
        let family = |queue_flags, queue_count| VkQueueFamilyProperties { queue_flags, queue_count, ..Default::default() };
        // Compute-only first, then an empty graphics family, then a usable one.
        let families = [family(2, 1), family(VK_QUEUE_GRAPHICS_BIT, 0), family(VK_QUEUE_GRAPHICS_BIT | 2, 4)];
        assert_eq!(graphics_family(&families), Some(2));
        assert_eq!(graphics_family(&families[..2]), None);
        assert_eq!(graphics_family(&[]), None);
    }

    #[test]
    fn only_complete_offscreen_pass_pairs_are_cached() {
        let mut cache = Vec::new();
        let format = TextureFormat::Rgba8Unorm;
        let mut destroyed = Vec::new();
        // The load pass failed: the clear pass is destroyed, nothing is kept.
        assert_eq!(cached_passes(&mut cache, format, || (7, 0), |rp| destroyed.push(rp)), None);
        assert_eq!(destroyed, [7]);
        assert!(cache.is_empty(), "a null pass must never be handed out later");
        // The next render target retries, and that pair is reused.
        assert_eq!(cached_passes(&mut cache, format, || (8, 9), |_| unreachable!()), Some((8, 9)));
        assert_eq!(cached_passes(&mut cache, format, || unreachable!(), |_| unreachable!()), Some((8, 9)));
    }

    #[test]
    fn render_targets_end_ready_to_be_sampled() {
        // A render target's pass must not leave it in PRESENT_SRC_KHR, which
        // is only valid for swapchain images; the next `custom-shader` pass
        // samples it through its image descriptor set.
        assert_eq!(pass_layouts(PassTarget::Offscreen, true), (VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL));
        assert_eq!(
            pass_layouts(PassTarget::Offscreen, false),
            (VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL)
        );
        assert_eq!(pass_layouts(PassTarget::Swapchain, true), (VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR));
        assert_eq!(
            pass_layouts(PassTarget::Swapchain, false),
            (VK_IMAGE_LAYOUT_PRESENT_SRC_KHR, VK_IMAGE_LAYOUT_PRESENT_SRC_KHR)
        );
    }

    /// Without an outgoing dependency the next pass could sample a render
    /// target before its pixels were written; without the incoming one a
    /// pass could clear a target the previous shader pass still samples.
    #[test]
    fn passes_order_sampling_against_drawing() {
        let [into, out] = pass_dependencies();
        assert_eq!((into.src_subpass, into.dst_subpass), (VK_SUBPASS_EXTERNAL, 0));
        assert_ne!(into.src_stage_mask & VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0, "waits for earlier samples");
        // The swapchain image's acquire semaphore is waited on at this stage.
        assert_ne!(into.src_stage_mask & VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, 0);
        assert_eq!((out.src_subpass, out.dst_subpass), (0, VK_SUBPASS_EXTERNAL));
        assert_eq!(out.dst_stage_mask, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT);
        assert_eq!((out.src_access_mask, out.dst_access_mask), (VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT));
        assert_eq!(std::mem::size_of::<SubpassDependency>(), 28, "VkSubpassDependency");
    }

    #[test]
    fn device_properties_match_the_c_layout() {
        // `vkGetPhysicalDeviceProperties` writes 824 bytes on LP64 targets.
        assert_eq!(std::mem::size_of::<VkPhysicalDeviceProperties>(), 824);
        assert_eq!(std::mem::offset_of!(VkPhysicalDeviceProperties, limits_and_sparse), 296);
    }

    #[test]
    fn the_instance_asks_for_vulkan_1_1_only_when_the_loader_has_it() {
        assert_eq!(instance_api_version(None), VK_API_VERSION_1_0, "1.0 loader");
        assert_eq!(instance_api_version(Some(VK_API_VERSION_1_0 | 250)), VK_API_VERSION_1_0);
        assert_eq!(instance_api_version(Some(VK_API_VERSION_1_1)), VK_API_VERSION_1_1);
        assert_eq!(instance_api_version(Some(vk_api_version(1, 4) | 341)), VK_API_VERSION_1_1);
    }

    fn info(device_type: u32, api_version: u32) -> DeviceInfo {
        DeviceInfo { device_type, api_version, graphics_family: Some(0), swapchain: true, storage_buffer_class: false }
    }

    /// `shader.spv` uses `SPV_KHR_storage_buffer_storage_class`
    /// (`VUID-VkShaderModuleCreateInfo-pCode-08742`).
    #[test]
    fn shaders_get_vulkan_1_1_or_the_storage_buffer_extension() {
        let gpu = info(1, vk_api_version(1, 3));
        assert_eq!(device_extensions(&gpu, VK_API_VERSION_1_1), Some(vec![SWAPCHAIN_EXTENSION]));
        // A 1.0 instance caps the device at 1.0, so the extension is needed.
        let gpu_with_ext = DeviceInfo { storage_buffer_class: true, ..gpu };
        assert_eq!(
            device_extensions(&gpu_with_ext, VK_API_VERSION_1_0),
            Some(vec![SWAPCHAIN_EXTENSION, STORAGE_BUFFER_CLASS_EXTENSION])
        );
        assert_eq!(device_extensions(&gpu, VK_API_VERSION_1_0), None, "no way to run the shaders");
        assert_eq!(device_extensions(&info(1, VK_API_VERSION_1_0), VK_API_VERSION_1_1), None, "1.0 device");
    }

    #[test]
    fn devices_that_cannot_draw_or_present_are_unusable() {
        let gpu = info(1, VK_API_VERSION_1_1);
        assert_eq!(device_extensions(&DeviceInfo { swapchain: false, ..gpu }, VK_API_VERSION_1_1), None);
        assert_eq!(device_extensions(&DeviceInfo { graphics_family: None, ..gpu }, VK_API_VERSION_1_1), None);
    }

    #[test]
    fn a_gpu_is_picked_over_a_software_renderer() {
        const INTEGRATED: u32 = 1;
        const DISCRETE: u32 = 2;
        let api = VK_API_VERSION_1_1;
        let lavapipe = info(VK_PHYSICAL_DEVICE_TYPE_CPU, api);
        // lavapipe enumerated first must not win over the real GPU.
        assert_eq!(pick_device(&[lavapipe, info(INTEGRATED, api)], api), Some(1));
        // Among GPUs the enumeration order (the system's preference) is kept.
        assert_eq!(pick_device(&[info(DISCRETE, api), info(INTEGRATED, api)], api), Some(0));
        assert_eq!(pick_device(&[info(INTEGRATED, api), info(DISCRETE, api)], api), Some(0));
        // An unusable GPU is skipped; software rendering is the last resort.
        let broken = DeviceInfo { swapchain: false, ..info(DISCRETE, api) };
        assert_eq!(pick_device(&[broken, lavapipe], api), Some(1));
        assert_eq!(pick_device(&[broken], api), None);
        assert_eq!(pick_device(&[], api), None);
    }

    /// Window B must not reuse the shared command buffer while window A's
    /// frame is still running (`VUID-vkResetCommandBuffer-commandBuffer-00045`).
    #[test]
    fn a_frame_waits_for_the_last_frame_of_any_window() {
        let (fence_a, fence_b) = (0xA, 0xB);
        let mut in_flight = InFlight::default();
        assert_eq!(in_flight.take(), None, "nothing submitted yet");

        in_flight.submitted(fence_a);
        assert_eq!(in_flight.take(), Some(fence_a), "window B waits for window A's frame");
        assert_eq!(in_flight.take(), None, "a fence is waited for once");

        in_flight.submitted(fence_a);
        in_flight.submitted(fence_b);
        assert_eq!(in_flight.take(), Some(fence_b), "only the latest submission is pending");
    }

    /// A surface resets its fence when it acquires its next image, and
    /// destroys it when it closes; a reset fence that stayed recorded would
    /// never signal and the next frame would wait forever.
    #[test]
    fn a_released_fence_is_not_waited_for() {
        let (fence_a, fence_b) = (0xA, 0xB);
        let mut in_flight = InFlight::default();

        in_flight.submitted(fence_a);
        in_flight.release(fence_a);
        assert_eq!(in_flight.take(), None);

        in_flight.submitted(fence_a);
        in_flight.release(fence_b);
        assert_eq!(in_flight.take(), Some(fence_a), "another window's fence stays recorded");
    }
}
