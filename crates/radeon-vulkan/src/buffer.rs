//! Memory that both the processor and the device use

use std::sync::Arc;

use ash::vk;

use crate::Error;
use crate::gpu::Shared;

pub(crate) struct Buffer {
    pub buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    start: *mut u8,
    bytes: usize,
    shared: Arc<Shared>,
}

// SAFETY: the mapping belongs to this alone, and any thread may use it.
unsafe impl Send for Buffer {}

impl Buffer {
    pub fn new(
        shared: &Arc<Shared>,
        bytes: usize,
        usage: vk::BufferUsageFlags,
    ) -> Result<Self, Error> {
        // Vulkan has no empty buffers.
        let bytes = bytes.max(1);
        let info = vk::BufferCreateInfo::default()
            .size(bytes as u64)
            .usage(usage);
        let device = &shared.device;
        // SAFETY: valid for any size
        let buffer = unsafe { device.create_buffer(&info, None) }?;
        // From here on, `drop` cleans up.
        let mut result = Self {
            buffer,
            memory: vk::DeviceMemory::null(),
            start: std::ptr::null_mut(),
            bytes,
            shared: shared.clone(),
        };
        let wanted = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        // SAFETY: the memory is for this buffer, and the processor can see it.
        unsafe {
            let needs = device.get_buffer_memory_requirements(buffer);
            result.memory = shared.allocate(needs, wanted, false)?;
            device.bind_buffer_memory(buffer, result.memory, 0)?;
            let all = vk::WHOLE_SIZE;
            let start = device.map_memory(result.memory, 0, all, vk::MemoryMapFlags::empty())?;
            result.start = start.cast();
        }
        Ok(result)
    }

    /// The contents. `Gpu::run` waits for the device, so it never changes them
    /// meanwhile.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: so much is mapped until `drop`.
        unsafe { std::slice::from_raw_parts(self.start, self.bytes) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above
        unsafe { std::slice::from_raw_parts_mut(self.start, self.bytes) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let device = &self.shared.device;
        // SAFETY: the device is done with it. Freeing also ends the mapping.
        unsafe {
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}
