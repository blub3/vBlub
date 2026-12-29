//! Pictures on the device

use std::cell::Cell;
use std::sync::Arc;

use ash::{Device, vk};

use crate::Error;
use crate::gpu::Shared;
use crate::limits::format_bytes;

/// Images for depth consist of whole blocks of so many pixels in both directions.
/// If one ends within a block, some pixels there turn to zero now and then, on an
/// Intel Iris Plus 650 with MoltenVK 1.4.2: its driver keeps depth compressed in
/// blocks of 8 by 4.
pub(crate) const DEPTH_BLOCK: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Shape {
    pub format: vk::Format,
    pub width: u32,
    pub height: u32,
    /// More than one only for volumes
    pub depth: u32,
    pub levels: u32,
    pub view: vk::ImageViewType,
    pub samples: vk::SampleCountFlags,
    /// What it is used for besides copies
    pub usage: vk::ImageUsageFlags,
}

impl Shape {
    pub fn target(format: vk::Format, width: u32, height: u32) -> Self {
        let usage = if aspects(format) == vk::ImageAspectFlags::COLOR {
            vk::ImageUsageFlags::COLOR_ATTACHMENT
        } else {
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT
        };
        Self {
            format,
            width,
            height,
            depth: 1,
            levels: 1,
            view: vk::ImageViewType::TYPE_2D,
            samples: vk::SampleCountFlags::TYPE_1,
            usage,
        }
    }

    /// Of a target, roughly
    pub fn bytes(self) -> u64 {
        let pixels = u64::from(self.width) * u64::from(self.height);
        pixels * format_bytes(self.format) * u64::from(self.samples.as_raw())
    }

    /// What a view shows. Textures cannot have depth and stencil at once.
    fn seen(self) -> vk::ImageAspectFlags {
        match aspects(self.format) {
            all if self.usage != vk::ImageUsageFlags::SAMPLED => all,
            all if all.contains(vk::ImageAspectFlags::DEPTH) => vk::ImageAspectFlags::DEPTH,
            all => all,
        }
    }

    fn layers(self) -> u32 {
        if self.view == vk::ImageViewType::CUBE {
            6
        } else {
            1
        }
    }
}

pub(crate) fn aspects(format: vk::Format) -> vk::ImageAspectFlags {
    use vk::ImageAspectFlags as A;
    match format {
        vk::Format::D16_UNORM => A::DEPTH,
        vk::Format::D24_UNORM_S8_UINT | vk::Format::D32_SFLOAT_S8_UINT => A::DEPTH | A::STENCIL,
        _ => A::COLOR,
    }
}

/// Between commands it is always in the layout `GENERAL`.
pub(crate) struct Image {
    pub image: vk::Image,
    pub view: vk::ImageView,
    memory: vk::DeviceMemory,
    shape: Shape,
    /// Nothing is in it yet, and it has no layout.
    new: Cell<bool>,
    shared: Arc<Shared>,
}

impl Image {
    pub fn new(shared: &Arc<Shared>, shape: Shape) -> Result<Self, Error> {
        let (width, height) = (shape.width, shape.height);
        let limits = &shared.limits;
        let most = match shape.view {
            vk::ImageViewType::TYPE_3D => limits.max_image_dimension3_d,
            vk::ImageViewType::CUBE => limits.max_image_dimension_cube,
            _ => limits.max_image_dimension2_d,
        };
        if [width, height, shape.depth]
            .iter()
            .any(|size| !(1..=most).contains(size))
        {
            return Err(Error::TooLarge { width, height });
        }
        // Every limit is a multiple of this.
        let block = match aspects(shape.format) {
            vk::ImageAspectFlags::COLOR => 1,
            _ => DEPTH_BLOCK,
        };
        let is_volume = shape.view == vk::ImageViewType::TYPE_3D;
        let is_cube = shape.view == vk::ImageViewType::CUBE;
        let info = vk::ImageCreateInfo::default()
            .flags(match is_cube {
                true => vk::ImageCreateFlags::CUBE_COMPATIBLE,
                false => vk::ImageCreateFlags::empty(),
            })
            .image_type(match is_volume {
                true => vk::ImageType::TYPE_3D,
                false => vk::ImageType::TYPE_2D,
            })
            .format(shape.format)
            .extent(vk::Extent3D {
                width: width.next_multiple_of(block),
                height: height.next_multiple_of(block),
                depth: shape.depth,
            })
            .mip_levels(shape.levels)
            .array_layers(shape.layers())
            .samples(shape.samples)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                shape.usage | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST,
            );
        let device = &shared.device;
        // SAFETY: every device supports the formats used here for their purposes,
        // and the sizes are within its limits.
        let image = unsafe { device.create_image(&info, None) }?;
        // From here on, `drop` cleans up.
        let mut result = Self {
            image,
            view: vk::ImageView::null(),
            memory: vk::DeviceMemory::null(),
            shape,
            new: Cell::new(true),
            shared: shared.clone(),
        };
        // SAFETY: the memory is for this image.
        unsafe {
            let needs = device.get_image_memory_requirements(image);
            let local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
            // Metal has images with several samples nowhere else.
            let has_samples = shape.samples != vk::SampleCountFlags::TYPE_1;
            result.memory = shared.allocate(needs, local, has_samples)?;
            device.bind_image_memory(image, result.memory, 0)?;
            let info = vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(shape.view)
                .format(shape.format)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: shape.seen(),
                    ..result.whole()
                });
            result.view = device.create_image_view(&info, None)?;
        }
        Ok(result)
    }

    fn whole(&self) -> vk::ImageSubresourceRange {
        vk::ImageSubresourceRange {
            aspect_mask: aspects(self.shape.format),
            base_mip_level: 0,
            level_count: self.shape.levels,
            base_array_layer: 0,
            layer_count: self.shape.layers(),
        }
    }

    /// What to copy for a level, or for a layer of it. The buffer has its pixels
    /// line by line, from `offset` on.
    pub fn part(
        &self,
        aspect: vk::ImageAspectFlags,
        level: u32,
        layer: u32,
        offset: usize,
    ) -> vk::BufferImageCopy {
        let smaller = |size: u32| (size >> level).max(1);
        let is_volume = self.shape.view == vk::ImageViewType::TYPE_3D;
        vk::BufferImageCopy::default()
            .buffer_offset(offset as u64)
            .image_subresource(vk::ImageSubresourceLayers {
                aspect_mask: aspect,
                mip_level: level,
                base_array_layer: if is_volume { 0 } else { layer },
                layer_count: 1,
            })
            .image_offset(vk::Offset3D {
                z: if is_volume { layer as i32 } else { 0 },
                ..Default::default()
            })
            .image_extent(vk::Extent3D {
                width: smaller(self.shape.width),
                height: smaller(self.shape.height),
                depth: 1,
            })
    }

    /// Lets later commands see what earlier ones wrote.
    ///
    /// # Safety
    ///
    /// Commands are being recorded, and they run before any others that use the
    /// image.
    pub unsafe fn wait(&self, device: &Device, commands: vk::CommandBuffer) {
        let old = if self.new.replace(false) {
            vk::ImageLayout::UNDEFINED
        } else {
            vk::ImageLayout::GENERAL
        };
        let all = vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE;
        let barrier = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(all)
            .old_layout(old)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(self.image)
            .subresource_range(self.whole());
        let stage = vk::PipelineStageFlags::ALL_COMMANDS;
        let none = vk::DependencyFlags::empty();
        // SAFETY: as demanded above
        unsafe {
            device.cmd_pipeline_barrier(commands, stage, stage, none, &[], &[], &[barrier]);
        }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let device = &self.shared.device;
        // SAFETY: the device is done with it.
        unsafe {
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
            device.free_memory(self.memory, None);
        }
    }
}
