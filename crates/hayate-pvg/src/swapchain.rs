//! Direct Vulkan swapchain presenter for Android (`VK_KHR_swapchain` + `VK_KHR_android_surface`).
//! Composites the converted RGBA8 desktop buffer (`to_rgba8`) with the hardware pointer on the GPU
//! via `kernels/cursor_blend.spv` and presents directly to `ANativeWindow`, eliminating CPU
//! `ANativeWindow_lock` readback and memcpy on every frame.

use crate::screen::{Bytes, Cursor};
use ash::vk;
use metal2vulkan_runtime::{CommandQueue, Device};
use std::sync::Arc;

#[repr(C)]
#[derive(Clone, Copy)]
struct PushConstants {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    cur_x: i32,
    cur_y: i32,
    cur_w: u32,
    cur_h: u32,
    cur_scale: u32,
    cur_shown: u32,
    src_offset_words: u32,
}

struct HostBuf {
    buf: vk::Buffer,
    mem: vk::DeviceMemory,
    ptr: *mut u8,
    cap: usize,
}

unsafe impl Send for HostBuf {}

impl HostBuf {
    unsafe fn new(
        handles: &metal2vulkan_runtime::DeviceHandles<'_>,
        usage: vk::BufferUsageFlags,
        size: usize,
    ) -> Result<Self, String> {
        let size = size.max(4096);
        let info = vk::BufferCreateInfo::default()
            .size(size as u64)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buf = unsafe { handles.device.create_buffer(&info, None) }
            .map_err(|e| format!("create_buffer: {e}"))?;
        let req = unsafe { handles.device.get_buffer_memory_requirements(buf) };
        let mem_props = unsafe {
            handles
                .instance
                .get_physical_device_memory_properties(handles.physical_device)
        };
        let Some(mem_idx) = find_memory_type(
            &mem_props,
            req.memory_type_bits,
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
        ) else {
            unsafe { handles.device.destroy_buffer(buf, None) };
            return Err("no host-coherent memory type for swapchain buffer".into());
        };
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_idx);
        let mem = match unsafe { handles.device.allocate_memory(&alloc, None) } {
            Ok(m) => m,
            Err(e) => {
                unsafe { handles.device.destroy_buffer(buf, None) };
                return Err(format!("allocate_memory: {e}"));
            }
        };
        if let Err(e) = unsafe { handles.device.bind_buffer_memory(buf, mem, 0) } {
            unsafe {
                handles.device.free_memory(mem, None);
                handles.device.destroy_buffer(buf, None);
            }
            return Err(format!("bind_buffer_memory: {e}"));
        }
        let ptr = match unsafe {
            handles
                .device
                .map_memory(mem, 0, size as u64, vk::MemoryMapFlags::empty())
        } {
            Ok(p) => p.cast::<u8>(),
            Err(e) => {
                unsafe {
                    handles.device.free_memory(mem, None);
                    handles.device.destroy_buffer(buf, None);
                }
                return Err(format!("map_memory: {e}"));
            }
        };
        Ok(Self { buf, mem, ptr, cap: size })
    }

    unsafe fn destroy(&mut self, vk_dev: &ash::Device) {
        if self.buf != vk::Buffer::null() {
            unsafe { vk_dev.unmap_memory(self.mem) };
            unsafe { vk_dev.destroy_buffer(self.buf, None) };
            unsafe { vk_dev.free_memory(self.mem, None) };
            self.buf = vk::Buffer::null();
            self.mem = vk::DeviceMemory::null();
            self.ptr = std::ptr::null_mut();
            self.cap = 0;
        }
    }
}

struct FrameSlot {
    cmd: vk::CommandBuffer,
    acquire_sem: vk::Semaphore,
    render_done_sem: vk::Semaphore,
    fence: vk::Fence,
    submitted: bool,
    desc_set: vk::DescriptorSet,
    held_frame: Option<Arc<dyn Bytes>>,
    staging: Option<HostBuf>,
}

pub struct SwapchainPresenter {
    device: Device,
    queue: CommandQueue,
    surface_fn: ash::khr::surface::Instance,
    android_surface_fn: ash::khr::android_surface::Instance,
    swapchain_fn: ash::khr::swapchain::Device,
    shader_module: vk::ShaderModule,
    desc_set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    cmd_pool: vk::CommandPool,
    desc_pool: vk::DescriptorPool,
    slots: [FrameSlot; 2],
    slot_idx: usize,
    cursor_buf: HostBuf,
    cursor_print: u64,
    window: usize,
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    extent: vk::Extent2D,
    /// The frame size the images were made for.
    made_for: (u32, u32),
    format: vk::Format,
    direct_storage: bool,
    offscreen_img: vk::Image,
    offscreen_mem: vk::DeviceMemory,
    offscreen_view: vk::ImageView,
    need_recreate: bool,
    /// The size last said in the log.
    logged_active: (u32, u32),
}

unsafe impl Send for SwapchainPresenter {}

fn find_memory_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..props.memory_type_count).find(|&i| {
        (type_bits & (1u32 << i)) != 0
            && props.memory_types[i as usize]
                .property_flags
                .contains(required)
    })
}

impl SwapchainPresenter {
    pub fn new(device: Device, queue: CommandQueue) -> Result<Self, String> {
        if !device.enables_extension(c"VK_KHR_swapchain") {
            return Err("VK_KHR_swapchain not enabled on device".into());
        }
        let handles = unsafe { device.raw() };
        let surface_fn = ash::khr::surface::Instance::new(handles.entry, handles.instance);
        let android_surface_fn =
            ash::khr::android_surface::Instance::new(handles.entry, handles.instance);
        let swapchain_fn = ash::khr::swapchain::Device::new(handles.instance, handles.device);

        let spv_bytes = include_bytes!("../kernels/cursor_blend.spv");
        let spv_words: Vec<u32> = spv_bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let shader_info = vk::ShaderModuleCreateInfo::default().code(&spv_words);
        let shader_module = unsafe { handles.device.create_shader_module(&shader_info, None) }
            .map_err(|e| format!("create_shader_module: {e}"))?;

        let bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
        ];
        let dsl_info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        let desc_set_layout =
            match unsafe { handles.device.create_descriptor_set_layout(&dsl_info, None) } {
                Ok(l) => l,
                Err(e) => {
                    unsafe { handles.device.destroy_shader_module(shader_module, None) };
                    return Err(format!("create_descriptor_set_layout: {e}"));
                }
            };

        let push_range = vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .offset(0)
            .size(std::mem::size_of::<PushConstants>() as u32);
        let set_layouts = [desc_set_layout];
        let push_ranges = [push_range];
        let pl_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&set_layouts)
            .push_constant_ranges(&push_ranges);
        let pipeline_layout =
            match unsafe { handles.device.create_pipeline_layout(&pl_info, None) } {
                Ok(l) => l,
                Err(e) => {
                    unsafe {
                        handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                        handles.device.destroy_shader_module(shader_module, None);
                    }
                    return Err(format!("create_pipeline_layout: {e}"));
                }
            };

        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(shader_module)
            .name(c"main");
        let cp_info = vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(pipeline_layout);
        let pipeline = match unsafe {
            handles
                .device
                .create_compute_pipelines(vk::PipelineCache::null(), &[cp_info], None)
        } {
            Ok(mut p) => p.remove(0),
            Err((_, e)) => {
                unsafe {
                    handles.device.destroy_pipeline_layout(pipeline_layout, None);
                    handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                    handles.device.destroy_shader_module(shader_module, None);
                }
                return Err(format!("create_compute_pipelines: {e}"));
            }
        };

        let cp_pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(handles.queue_family);
        let cmd_pool = match unsafe { handles.device.create_command_pool(&cp_pool_info, None) } {
            Ok(p) => p,
            Err(e) => {
                unsafe {
                    handles.device.destroy_pipeline(pipeline, None);
                    handles.device.destroy_pipeline_layout(pipeline_layout, None);
                    handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                    handles.device.destroy_shader_module(shader_module, None);
                }
                return Err(format!("create_command_pool: {e}"));
            }
        };

        let alloc_cmd = vk::CommandBufferAllocateInfo::default()
            .command_pool(cmd_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(2);
        let cmds = match device.with_loader_word(|| unsafe {
            handles.device.allocate_command_buffers(&alloc_cmd)
        }) {
            Ok(c) => c,
            Err(e) => {
                unsafe {
                    handles.device.destroy_command_pool(cmd_pool, None);
                    handles.device.destroy_pipeline(pipeline, None);
                    handles.device.destroy_pipeline_layout(pipeline_layout, None);
                    handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                    handles.device.destroy_shader_module(shader_module, None);
                }
                return Err(format!("allocate_command_buffers: {e}"));
            }
        };

        let pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(4),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(2),
        ];
        let dp_info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(2)
            .pool_sizes(&pool_sizes);
        let desc_pool = match unsafe { handles.device.create_descriptor_pool(&dp_info, None) } {
            Ok(p) => p,
            Err(e) => {
                unsafe {
                    handles.device.destroy_command_pool(cmd_pool, None);
                    handles.device.destroy_pipeline(pipeline, None);
                    handles.device.destroy_pipeline_layout(pipeline_layout, None);
                    handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                    handles.device.destroy_shader_module(shader_module, None);
                }
                return Err(format!("create_descriptor_pool: {e}"));
            }
        };

        let ds_layouts = [desc_set_layout, desc_set_layout];
        let ds_alloc = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(desc_pool)
            .set_layouts(&ds_layouts);
        let desc_sets = match unsafe { handles.device.allocate_descriptor_sets(&ds_alloc) } {
            Ok(s) => s,
            Err(e) => {
                unsafe {
                    handles.device.destroy_descriptor_pool(desc_pool, None);
                    handles.device.destroy_command_pool(cmd_pool, None);
                    handles.device.destroy_pipeline(pipeline, None);
                    handles.device.destroy_pipeline_layout(pipeline_layout, None);
                    handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                    handles.device.destroy_shader_module(shader_module, None);
                }
                return Err(format!("allocate_descriptor_sets: {e}"));
            }
        };

        let cursor_buf = match unsafe { HostBuf::new(&handles, vk::BufferUsageFlags::STORAGE_BUFFER, 4096) } {
            Ok(b) => b,
            Err(e) => {
                unsafe {
                    handles.device.destroy_descriptor_pool(desc_pool, None);
                    handles.device.destroy_command_pool(cmd_pool, None);
                    handles.device.destroy_pipeline(pipeline, None);
                    handles.device.destroy_pipeline_layout(pipeline_layout, None);
                    handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                    handles.device.destroy_shader_module(shader_module, None);
                }
                return Err(e);
            }
        };

        let make_slot = |cmd: vk::CommandBuffer, desc_set: vk::DescriptorSet| -> Result<FrameSlot, String> {
            let sem_info = vk::SemaphoreCreateInfo::default();
            let fence_info = vk::FenceCreateInfo::default();
            let acquire_sem = unsafe { handles.device.create_semaphore(&sem_info, None) }
                .map_err(|e| format!("create_semaphore: {e}"))?;
            let render_done_sem = match unsafe { handles.device.create_semaphore(&sem_info, None) } {
                Ok(s) => s,
                Err(e) => {
                    unsafe { handles.device.destroy_semaphore(acquire_sem, None) };
                    return Err(format!("create_semaphore: {e}"));
                }
            };
            let fence = match unsafe { handles.device.create_fence(&fence_info, None) } {
                Ok(f) => f,
                Err(e) => {
                    unsafe {
                        handles.device.destroy_semaphore(render_done_sem, None);
                        handles.device.destroy_semaphore(acquire_sem, None);
                    }
                    return Err(format!("create_fence: {e}"));
                }
            };
            Ok(FrameSlot {
                cmd,
                acquire_sem,
                render_done_sem,
                fence,
                submitted: false,
                desc_set,
                held_frame: None,
                staging: None,
            })
        };

        let slot0 = match make_slot(cmds[0], desc_sets[0]) {
            Ok(s) => s,
            Err(e) => {
                let mut cb = cursor_buf;
                unsafe {
                    cb.destroy(handles.device);
                    handles.device.destroy_descriptor_pool(desc_pool, None);
                    handles.device.destroy_command_pool(cmd_pool, None);
                    handles.device.destroy_pipeline(pipeline, None);
                    handles.device.destroy_pipeline_layout(pipeline_layout, None);
                    handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                    handles.device.destroy_shader_module(shader_module, None);
                }
                return Err(e);
            }
        };
        let slot1 = match make_slot(cmds[1], desc_sets[1]) {
            Ok(s) => s,
            Err(e) => {
                let mut cb = cursor_buf;
                unsafe {
                    handles.device.destroy_fence(slot0.fence, None);
                    handles.device.destroy_semaphore(slot0.render_done_sem, None);
                    handles.device.destroy_semaphore(slot0.acquire_sem, None);
                    cb.destroy(handles.device);
                    handles.device.destroy_descriptor_pool(desc_pool, None);
                    handles.device.destroy_command_pool(cmd_pool, None);
                    handles.device.destroy_pipeline(pipeline, None);
                    handles.device.destroy_pipeline_layout(pipeline_layout, None);
                    handles.device.destroy_descriptor_set_layout(desc_set_layout, None);
                    handles.device.destroy_shader_module(shader_module, None);
                }
                return Err(e);
            }
        };

        let _ = handles;
        Ok(Self {
            device,
            queue,
            surface_fn,
            android_surface_fn,
            swapchain_fn,
            shader_module,
            desc_set_layout,
            pipeline_layout,
            pipeline,
            cmd_pool,
            desc_pool,
            slots: [slot0, slot1],
            slot_idx: 0,
            cursor_buf,
            cursor_print: 0,
            window: 0,
            surface: vk::SurfaceKHR::null(),
            swapchain: vk::SwapchainKHR::null(),
            images: Vec::new(),
            views: Vec::new(),
            extent: vk::Extent2D::default(),
            made_for: (0, 0),
            format: vk::Format::UNDEFINED,
            direct_storage: false,
            offscreen_img: vk::Image::null(),
            offscreen_mem: vk::DeviceMemory::null(),
            offscreen_view: vk::ImageView::null(),
            need_recreate: false,
            logged_active: (0, 0),
        })
    }

    fn wait_all_slots(&mut self) {
        let handles = unsafe { self.device.raw() };
        for s in &mut self.slots {
            if s.submitted {
                let _ = unsafe { handles.device.wait_for_fences(&[s.fence], true, 2_000_000_000) };
                s.submitted = false;
            }
            s.held_frame = None;
        }
    }

    fn destroy_swapchain_only(&mut self) {
        self.wait_all_slots();
        let handles = unsafe { self.device.raw() };
        if self.offscreen_view != vk::ImageView::null() {
            unsafe { handles.device.destroy_image_view(self.offscreen_view, None) };
            self.offscreen_view = vk::ImageView::null();
        }
        if self.offscreen_img != vk::Image::null() {
            unsafe { handles.device.destroy_image(self.offscreen_img, None) };
            self.offscreen_img = vk::Image::null();
        }
        if self.offscreen_mem != vk::DeviceMemory::null() {
            unsafe { handles.device.free_memory(self.offscreen_mem, None) };
            self.offscreen_mem = vk::DeviceMemory::null();
        }
        for v in self.views.drain(..) {
            unsafe { handles.device.destroy_image_view(v, None) };
        }
        self.images.clear();
        if self.swapchain != vk::SwapchainKHR::null() {
            unsafe { self.swapchain_fn.destroy_swapchain(self.swapchain, None) };
            self.swapchain = vk::SwapchainKHR::null();
        }
    }

    /// Waits for all in-flight swapchain frames and releases swapchain/surface handles before Android
    /// destroys the underlying `ANativeWindow`.
    pub fn detach_window(&mut self) {
        self.destroy_swapchain_only();
        if self.surface != vk::SurfaceKHR::null() {
            unsafe { self.surface_fn.destroy_surface(self.surface, None) };
            self.surface = vk::SurfaceKHR::null();
        }
        self.window = 0;
        self.need_recreate = false;
    }

    fn ensure_swapchain(&mut self, window: usize, src_w: u32, src_h: u32) -> Result<(), String> {
        if self.window != window || self.surface == vk::SurfaceKHR::null() {
            self.detach_window();
            let create_info = vk::AndroidSurfaceCreateInfoKHR::default()
                .window(window as *mut std::ffi::c_void);
            let surface = unsafe {
                self.android_surface_fn
                    .create_android_surface(&create_info, None)
            }
            .map_err(|e| format!("vkCreateAndroidSurfaceKHR: {e}"))?;

            let handles = unsafe { self.device.raw() };
            let supported = unsafe {
                self.surface_fn.get_physical_device_surface_support(
                    handles.physical_device,
                    handles.queue_family,
                    surface,
                )
            }
            .map_err(|e| {
                unsafe { self.surface_fn.destroy_surface(surface, None) };
                format!("surface support: {e}")
            })?;
            if !supported {
                unsafe { self.surface_fn.destroy_surface(surface, None) };
                return Err("queue family does not support Android surface".into());
            }
            self.surface = surface;
            self.window = window;
            self.need_recreate = true;
        }

        // The Mac's screen can change its size while the window stays (a fold, "Fit screen"): images of the old
        // size would show every later frame scaled, by whole pixels, through them.
        if self.swapchain != vk::SwapchainKHR::null() && !self.need_recreate && self.made_for == (src_w, src_h) {
            return Ok(());
        }

        self.destroy_swapchain_only();
        let handles = unsafe { self.device.raw() };
        let caps = unsafe {
            self.surface_fn
                .get_physical_device_surface_capabilities(handles.physical_device, self.surface)
        }
        .map_err(|e| format!("surface capabilities: {e}"))?;
        let formats = unsafe {
            self.surface_fn
                .get_physical_device_surface_formats(handles.physical_device, self.surface)
        }
        .map_err(|e| format!("surface formats: {e}"))?;
        let modes = unsafe {
            self.surface_fn
                .get_physical_device_surface_present_modes(handles.physical_device, self.surface)
        }
        .map_err(|e| format!("surface present modes: {e}"))?;

        let chosen_fmt = formats
            .iter()
            .copied()
            .find(|f| f.format == vk::Format::R8G8B8A8_UNORM)
            .or_else(|| {
                formats
                    .iter()
                    .copied()
                    .find(|f| f.format == vk::Format::B8G8R8A8_UNORM)
            })
            .or_else(|| formats.first().copied())
            .ok_or_else(|| "no surface formats reported".to_string())?;

        // The frame's own size, which Android's swapchains take whatever the window's is now; the display's
        // hardware then scales it, smoothly.
        let extent = vk::Extent2D {
            width: src_w.clamp(
                caps.min_image_extent.width.max(1),
                caps.max_image_extent.width.max(1),
            ),
            height: src_h.clamp(
                caps.min_image_extent.height.max(1),
                caps.max_image_extent.height.max(1),
            ),
        };
        if extent.width == 0 || extent.height == 0 {
            return Err("zero-sized surface extent".into());
        }

        let fmt_props = unsafe {
            handles
                .instance
                .get_physical_device_format_properties(handles.physical_device, chosen_fmt.format)
        };
        let supports_storage = chosen_fmt.format == vk::Format::R8G8B8A8_UNORM
            && caps
                .supported_usage_flags
                .contains(vk::ImageUsageFlags::STORAGE)
            && fmt_props
                .optimal_tiling_features
                .contains(vk::FormatFeatureFlags::STORAGE_IMAGE);

        let image_usage = if supports_storage {
            if caps
                .supported_usage_flags
                .contains(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            {
                vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::COLOR_ATTACHMENT
            } else {
                vk::ImageUsageFlags::STORAGE
            }
        } else if caps
            .supported_usage_flags
            .contains(vk::ImageUsageFlags::TRANSFER_DST)
        {
            if caps
                .supported_usage_flags
                .contains(vk::ImageUsageFlags::COLOR_ATTACHMENT)
            {
                vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::COLOR_ATTACHMENT
            } else {
                vk::ImageUsageFlags::TRANSFER_DST
            }
        } else {
            return Err(format!(
                "surface supports neither STORAGE nor TRANSFER_DST (flags {:#x})",
                caps.supported_usage_flags.as_raw()
            ));
        };

        let composite_alpha = if caps
            .supported_composite_alpha
            .contains(vk::CompositeAlphaFlagsKHR::OPAQUE)
        {
            vk::CompositeAlphaFlagsKHR::OPAQUE
        } else if caps
            .supported_composite_alpha
            .contains(vk::CompositeAlphaFlagsKHR::INHERIT)
        {
            vk::CompositeAlphaFlagsKHR::INHERIT
        } else {
            let bits = caps.supported_composite_alpha.as_raw();
            vk::CompositeAlphaFlagsKHR::from_raw(bits & bits.wrapping_neg())
        };

        let pre_transform = if caps
            .supported_transforms
            .contains(vk::SurfaceTransformFlagsKHR::IDENTITY)
        {
            vk::SurfaceTransformFlagsKHR::IDENTITY
        } else {
            caps.current_transform
        };

        let present_mode = if modes.contains(&vk::PresentModeKHR::MAILBOX) {
            vk::PresentModeKHR::MAILBOX
        } else {
            vk::PresentModeKHR::FIFO
        };

        let min_images = caps.min_image_count.max(3);
        let image_count = if caps.max_image_count > 0 {
            min_images.min(caps.max_image_count)
        } else {
            min_images
        };

        let sc_info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface)
            .min_image_count(image_count)
            .image_format(chosen_fmt.format)
            .image_color_space(chosen_fmt.color_space)
            .image_extent(extent)
            .image_array_layers(1)
            .image_usage(image_usage)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(pre_transform)
            .composite_alpha(composite_alpha)
            .present_mode(present_mode)
            .clipped(true);

        let swapchain = self.device.with_loader_word(|| unsafe {
            self.swapchain_fn.create_swapchain(&sc_info, None)
        })
        .map_err(|e| format!("vkCreateSwapchainKHR: {e}"))?;

        let images = match unsafe { self.swapchain_fn.get_swapchain_images(swapchain) } {
            Ok(v) => v,
            Err(e) => {
                unsafe { self.swapchain_fn.destroy_swapchain(swapchain, None) };
                return Err(format!("get_swapchain_images: {e}"));
            }
        };

        let mut views = Vec::new();
        if supports_storage {
            for &img in &images {
                let iv_info = vk::ImageViewCreateInfo::default()
                    .image(img)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(chosen_fmt.format)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    });
                match unsafe { handles.device.create_image_view(&iv_info, None) } {
                    Ok(v) => views.push(v),
                    Err(e) => {
                        for v in views.drain(..) {
                            unsafe { handles.device.destroy_image_view(v, None) };
                        }
                        unsafe { self.swapchain_fn.destroy_swapchain(swapchain, None) };
                        return Err(format!("create_image_view: {e}"));
                    }
                }
            }
        } else {
            let img_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(vk::Format::R8G8B8A8_UNORM)
                .extent(vk::Extent3D {
                    width: extent.width,
                    height: extent.height,
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED);
            let off_img = match unsafe { handles.device.create_image(&img_info, None) } {
                Ok(img) => img,
                Err(e) => {
                    unsafe { self.swapchain_fn.destroy_swapchain(swapchain, None) };
                    return Err(format!("offscreen create_image: {e}"));
                }
            };
            let req = unsafe { handles.device.get_image_memory_requirements(off_img) };
            let mem_props = unsafe {
                handles
                    .instance
                    .get_physical_device_memory_properties(handles.physical_device)
            };
            let Some(mem_idx) = find_memory_type(
                &mem_props,
                req.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            ) else {
                unsafe {
                    handles.device.destroy_image(off_img, None);
                    self.swapchain_fn.destroy_swapchain(swapchain, None);
                }
                return Err("no DEVICE_LOCAL memory for swapchain offscreen image".into());
            };
            let alloc = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(mem_idx);
            let off_mem = match unsafe { handles.device.allocate_memory(&alloc, None) } {
                Ok(m) => m,
                Err(e) => {
                    unsafe {
                        handles.device.destroy_image(off_img, None);
                        self.swapchain_fn.destroy_swapchain(swapchain, None);
                    }
                    return Err(format!("offscreen allocate_memory: {e}"));
                }
            };
            if let Err(e) = unsafe { handles.device.bind_image_memory(off_img, off_mem, 0) } {
                unsafe {
                    handles.device.free_memory(off_mem, None);
                    handles.device.destroy_image(off_img, None);
                    self.swapchain_fn.destroy_swapchain(swapchain, None);
                }
                return Err(format!("offscreen bind_image_memory: {e}"));
            }
            let iv_info = vk::ImageViewCreateInfo::default()
                .image(off_img)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(vk::Format::R8G8B8A8_UNORM)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                });
            let off_view = match unsafe { handles.device.create_image_view(&iv_info, None) } {
                Ok(v) => v,
                Err(e) => {
                    unsafe {
                        handles.device.free_memory(off_mem, None);
                        handles.device.destroy_image(off_img, None);
                        self.swapchain_fn.destroy_swapchain(swapchain, None);
                    }
                    return Err(format!("offscreen create_image_view: {e}"));
                }
            };
            self.offscreen_img = off_img;
            self.offscreen_mem = off_mem;
            self.offscreen_view = off_view;
        }

        self.swapchain = swapchain;
        self.images = images;
        self.views = views;
        self.extent = extent;
        self.made_for = (src_w, src_h);
        self.format = chosen_fmt.format;
        self.direct_storage = supports_storage;
        self.need_recreate = false;
        if self.logged_active != (extent.width, extent.height) {
            self.logged_active = (extent.width, extent.height);
            eprintln!(
                "hengevm: pvg-vk: swapchain active ({}x{}, fmt {}, direct_storage={}, mode={})",
                extent.width, extent.height, chosen_fmt.format.as_raw(), supports_storage, present_mode.as_raw()
            );
        }
        Ok(())
    }

    fn upload_cursor(&mut self, cursor: Option<(&Cursor, i32, i32, i32)>) -> Result<(), String> {
        let Some((c, _, _, _)) = cursor else {
            return Ok(());
        };
        if self.cursor_print == c.print {
            return Ok(());
        }
        let need_bytes = (c.width as usize) * (c.height as usize) * 4;
        if need_bytes == 0 {
            self.cursor_print = c.print;
            return Ok(());
        }
        // The frame before may still be read from this buffer by the GPU: a pointer that changes its shape tore.
        self.wait_all_slots();
        if need_bytes > self.cursor_buf.cap {
            let handles = unsafe { self.device.raw() };
            let next = unsafe { HostBuf::new(&handles, vk::BufferUsageFlags::STORAGE_BUFFER, need_bytes) }?;
            unsafe { self.cursor_buf.destroy(handles.device) };
            self.cursor_buf = next;
        }
        // Convert premultiplied BGRA (stride bytes/row) -> tightly packed premultiplied RGBA8.
        let dst = unsafe { std::slice::from_raw_parts_mut(self.cursor_buf.ptr, need_bytes) };
        for y in 0..c.height as usize {
            let srow = &c.bits[y * c.stride as usize..];
            let drow = &mut dst[y * c.width as usize * 4..];
            for x in 0..c.width as usize {
                let s = &srow[x * 4..x * 4 + 4];
                let o = &mut drow[x * 4..x * 4 + 4];
                o[0] = s[2];
                o[1] = s[1];
                o[2] = s[0];
                o[3] = s[3];
            }
        }
        self.cursor_print = c.print;
        Ok(())
    }

    pub(crate) fn present(
        &mut self,
        window: usize,
        frame: &Arc<dyn Bytes>,
        src_w: u32,
        src_h: u32,
        cursor: Option<(&Cursor, i32, i32, i32)>,
    ) -> Result<(), String> {
        if window == 0 || src_w == 0 || src_h == 0 {
            return Ok(());
        }
        self.ensure_swapchain(window, src_w, src_h)?;
        self.upload_cursor(cursor)?;

        let slot_i = self.slot_idx;
        if self.slots[slot_i].submitted {
            let handles = unsafe { self.device.raw() };
            unsafe {
                handles
                    .device
                    .wait_for_fences(&[self.slots[slot_i].fence], true, 1_000_000_000)
            }
            .map_err(|e| format!("wait_for_fences: {e}"))?;
            self.slots[slot_i].submitted = false;
        }
        self.slots[slot_i].held_frame = None;

        let mut img_idx = 0u32;
        for attempt in 0..2 {
            let acquire_sem = self.slots[slot_i].acquire_sem;
            match unsafe {
                self.swapchain_fn.acquire_next_image(
                    self.swapchain,
                    100_000_000,
                    acquire_sem,
                    vk::Fence::null(),
                )
            } {
                Ok((idx, suboptimal)) => {
                    img_idx = idx;
                    if suboptimal {
                        self.need_recreate = true;
                    }
                    break;
                }
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) if attempt == 0 => {
                    self.need_recreate = true;
                    self.ensure_swapchain(window, src_w, src_h)?;
                    continue;
                }
                Err(vk::Result::TIMEOUT) => return Ok(()),
                Err(e) => return Err(format!("acquire_next_image: {e}")),
            }
        }

        let handles = unsafe { self.device.raw() };
        let (src_vk_buf, src_offset_words) = if let Some((vk_buf, byte_off)) = frame.vk_buffer() {
            (vk_buf, (byte_off / 4) as u32)
        } else {
            let need = (src_w as usize) * (src_h as usize) * 4;
            let bytes = frame.bytes();
            if bytes.len() < need {
                return Err("CPU frame shorter than expected dimensions".into());
            }
            if self.slots[slot_i]
                .staging
                .as_ref()
                .is_none_or(|b| b.cap < need)
            {
                let next = unsafe {
                    HostBuf::new(&handles, vk::BufferUsageFlags::STORAGE_BUFFER, need)
                }?;
                if let Some(mut old) = self.slots[slot_i].staging.take() {
                    unsafe { old.destroy(handles.device) };
                }
                self.slots[slot_i].staging = Some(next);
            }
            let st = self.slots[slot_i].staging.as_ref().unwrap();
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), st.ptr, need) };
            (st.buf, 0)
        };

        let target_view = if self.direct_storage {
            self.views[img_idx as usize]
        } else {
            self.offscreen_view
        };
        let desc_set = self.slots[slot_i].desc_set;
        let src_info = [vk::DescriptorBufferInfo::default()
            .buffer(src_vk_buf)
            .offset(0)
            .range(vk::WHOLE_SIZE)];
        let cur_info = [vk::DescriptorBufferInfo::default()
            .buffer(self.cursor_buf.buf)
            .offset(0)
            .range(vk::WHOLE_SIZE)];
        let img_info = [vk::DescriptorImageInfo::default()
            .image_view(target_view)
            .image_layout(vk::ImageLayout::GENERAL)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(desc_set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&src_info),
            vk::WriteDescriptorSet::default()
                .dst_set(desc_set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&cur_info),
            vk::WriteDescriptorSet::default()
                .dst_set(desc_set)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&img_info),
        ];
        unsafe { handles.device.update_descriptor_sets(&writes, &[]) };

        let cmd = self.slots[slot_i].cmd;
        unsafe {
            handles
                .device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
        }
        .map_err(|e| format!("reset_command_buffer: {e}"))?;
        let begin_info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        unsafe { handles.device.begin_command_buffer(cmd, &begin_info) }
            .map_err(|e| format!("begin_command_buffer: {e}"))?;

        let subresource = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        let target_img = if self.direct_storage {
            self.images[img_idx as usize]
        } else {
            self.offscreen_img
        };

        let to_general = [vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(vk::AccessFlags::SHADER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(target_img)
            .subresource_range(subresource)];
        unsafe {
            handles.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &to_general,
            );
        }

        let push = match cursor {
            Some((c, px, py, scale)) => PushConstants {
                src_w,
                src_h,
                dst_w: self.extent.width,
                dst_h: self.extent.height,
                cur_x: px - c.hot.0 * scale,
                cur_y: py - c.hot.1 * scale,
                cur_w: c.width,
                cur_h: c.height,
                cur_scale: scale.max(1) as u32,
                cur_shown: 1,
                src_offset_words,
            },
            None => PushConstants {
                src_w,
                src_h,
                dst_w: self.extent.width,
                dst_h: self.extent.height,
                cur_x: 0,
                cur_y: 0,
                cur_w: 0,
                cur_h: 0,
                cur_scale: 1,
                cur_shown: 0,
                src_offset_words,
            },
        };
        let push_bytes = unsafe {
            std::slice::from_raw_parts(
                (&push as *const PushConstants).cast::<u8>(),
                std::mem::size_of::<PushConstants>(),
            )
        };
        unsafe {
            handles
                .device
                .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            handles.device.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipeline_layout,
                0,
                &[desc_set],
                &[],
            );
            handles.device.cmd_push_constants(
                cmd,
                self.pipeline_layout,
                vk::ShaderStageFlags::COMPUTE,
                0,
                push_bytes,
            );
            handles.device.cmd_dispatch(
                cmd,
                self.extent.width.div_ceil(16),
                self.extent.height.div_ceil(16),
                1,
            );
        }

        if self.direct_storage {
            let to_present = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::empty())
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(target_img)
                .subresource_range(subresource)];
            unsafe {
                handles.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &to_present,
                );
            }
        } else {
            let sc_img = self.images[img_idx as usize];
            let barriers = [
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(self.offscreen_img)
                    .subresource_range(subresource),
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(sc_img)
                    .subresource_range(subresource),
            ];
            unsafe {
                handles.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &barriers,
                );
            }
            if self.format == vk::Format::R8G8B8A8_UNORM {
                let copy = [vk::ImageCopy::default()
                    .src_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .dst_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .extent(vk::Extent3D {
                        width: self.extent.width,
                        height: self.extent.height,
                        depth: 1,
                    })];
                unsafe {
                    handles.device.cmd_copy_image(
                        cmd,
                        self.offscreen_img,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        sc_img,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &copy,
                    );
                }
            } else {
                let blit = [vk::ImageBlit::default()
                    .src_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .src_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D {
                            x: self.extent.width as i32,
                            y: self.extent.height as i32,
                            z: 1,
                        },
                    ])
                    .dst_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .dst_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D {
                            x: self.extent.width as i32,
                            y: self.extent.height as i32,
                            z: 1,
                        },
                    ])];
                unsafe {
                    handles.device.cmd_blit_image(
                        cmd,
                        self.offscreen_img,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        sc_img,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &blit,
                        vk::Filter::NEAREST,
                    );
                }
            }
            let to_present = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::empty())
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(sc_img)
                .subresource_range(subresource)];
            unsafe {
                handles.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &to_present,
                );
            }
        }

        unsafe { handles.device.end_command_buffer(cmd) }
            .map_err(|e| format!("end_command_buffer: {e}"))?;

        unsafe { handles.device.reset_fences(&[self.slots[slot_i].fence]) }
            .map_err(|e| format!("reset_fences: {e}"))?;

        let wait_sems = [self.slots[slot_i].acquire_sem];
        let wait_stages = [vk::PipelineStageFlags::COMPUTE_SHADER];
        let sig_sems = [self.slots[slot_i].render_done_sem];
        let cmds = [cmd];
        let submit_info = [vk::SubmitInfo::default()
            .wait_semaphores(&wait_sems)
            .wait_dst_stage_mask(&wait_stages)
            .command_buffers(&cmds)
            .signal_semaphores(&sig_sems)];
        let swapchains = [self.swapchain];
        let indices = [img_idx];
        let fence = self.slots[slot_i].fence;
        let present_info = vk::PresentInfoKHR::default()
            .wait_semaphores(&sig_sems)
            .swapchains(&swapchains)
            .image_indices(&indices);

        let (sub_res, pres_res) = unsafe {
            self.queue.with_vk_queue(|vk_q, _| {
                let s = handles.device.queue_submit(vk_q, &submit_info, fence);
                let p = if s.is_ok() {
                    Some(self.swapchain_fn.queue_present(vk_q, &present_info))
                } else {
                    None
                };
                (s, p)
            })
        };
        let _ = handles;

        sub_res.map_err(|e| format!("queue_submit: {e}"))?;
        self.slots[slot_i].submitted = true;
        self.slots[slot_i].held_frame = Some(frame.clone());
        self.slot_idx = (slot_i + 1) % 2;

        if let Some(pres_res) = pres_res {
            match pres_res {
                Ok(false) => {}
                Ok(true) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    self.need_recreate = true;
                }
                Err(e) => return Err(format!("queue_present: {e}")),
            }
        }
        Ok(())
    }
}

impl Drop for SwapchainPresenter {
    fn drop(&mut self) {
        self.detach_window();
        let handles = unsafe { self.device.raw() };
        unsafe {
            for s in &mut self.slots {
                if let Some(mut st) = s.staging.take() {
                    st.destroy(handles.device);
                }
                handles.device.destroy_fence(s.fence, None);
                handles.device.destroy_semaphore(s.render_done_sem, None);
                handles.device.destroy_semaphore(s.acquire_sem, None);
            }
            self.cursor_buf.destroy(handles.device);
            handles.device.destroy_descriptor_pool(self.desc_pool, None);
            handles.device.destroy_command_pool(self.cmd_pool, None);
            handles.device.destroy_pipeline(self.pipeline, None);
            handles.device.destroy_pipeline_layout(self.pipeline_layout, None);
            handles.device.destroy_descriptor_set_layout(self.desc_set_layout, None);
            handles.device.destroy_shader_module(self.shader_module, None);
        }
    }
}
