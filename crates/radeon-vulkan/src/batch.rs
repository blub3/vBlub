//! Commands for several draws, which the device runs while the processor goes on

use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;

use crate::buffer::Buffer;
use crate::gpu::{PATIENCE, Shared};
use crate::image::Image;
use crate::kept;
use crate::pipeline::{Framebuffer, Layout};
use crate::renderer::ALIGNMENT;
use crate::surface::Rectangle;
use crate::{Error, Gpu};

/// The device starts with the commands after so many draws, or bytes for them.
const DRAWS: u32 = 32;
const BYTES: usize = 32 << 20;
/// Size of a buffer for the data of several draws
const CHUNK: usize = 4 << 20;

/// Two lists of commands: while the device runs one, the other one gets longer.
pub(crate) struct Batches {
    batches: [Batch; 2],
    current: usize,
    /// The commands end in this pass, which has no end yet.
    open: Option<Open>,
    waited: Duration,
    queue: vk::Queue,
    pool: vk::CommandPool,
    shared: Arc<Shared>,
}

/// What a pass draws to. Draws that follow each other with the same can share it, as
/// the device keeps their order for each pixel.
pub(crate) struct Open {
    pub views: Vec<vk::ImageView>,
    /// Locations and formats of the targets. If there is one view more, it is the
    /// depth.
    pub targets: Vec<(u32, vk::Format)>,
    /// Nothing changes outside.
    pub area: Rectangle,
}

impl Open {
    fn has_room_for(&self, other: &Self) -> bool {
        self.views == other.views
            && self.targets == other.targets
            && kept::around(self.area, other.area) == self.area
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Empty,
    Recording,
    Running,
}

#[derive(Default)]
struct Batch {
    stage: Stage,
    commands: vk::CommandBuffer,
    done: vk::Fence,
    sets: vk::DescriptorPool,
    draws: u32,
    /// Data for the draws. The last one has `used` bytes already.
    buffers: Vec<Buffer>,
    used: usize,
    /// What the commands use and nobody else needs
    images: Vec<Image>,
    framebuffers: Vec<Framebuffer>,
}

impl Batches {
    pub fn new(gpu: &Gpu) -> Result<Self, Error> {
        let shared = gpu.shared.clone();
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(gpu.family);
        // SAFETY: the device was made with a queue of this family.
        let pool = unsafe { shared.device.create_command_pool(&info, None) }?;
        // From here on, `drop` cleans up. It ignores handles that are null.
        let mut result = Self {
            batches: Default::default(),
            current: 0,
            open: None,
            waited: Duration::ZERO,
            queue: gpu.queue,
            pool,
            shared,
        };
        let device = &result.shared.device;
        for batch in &mut result.batches {
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(pool)
                .level(vk::CommandBufferLevel::PRIMARY)
                .command_buffer_count(1);
            // SAFETY: the pool is from this device.
            unsafe {
                batch.commands = device.allocate_command_buffers(&info)?[0];
                batch.done = device.create_fence(&vk::FenceCreateInfo::default(), None)?;
            }
            batch.sets = Layout::pool(device, DRAWS)?;
        }
        Ok(result)
    }

    /// How long all together waited for the device
    pub fn waited(&self) -> Duration {
        self.waited
    }

    /// The commands that are being recorded, outside of any pass. What they use must
    /// stay until [`finish`](Self::finish), or go to [`keep`](Self::keep).
    pub fn commands(&mut self) -> Result<vk::CommandBuffer, Error> {
        self.close();
        self.record()
    }

    /// The same, but within the last pass, if that draws to the same
    pub fn commands_within(&self, pass: &Open) -> Option<vk::CommandBuffer> {
        let is_same = self.open.as_ref()?.has_room_for(pass);
        is_same.then(|| self.batches[self.current].commands)
    }

    /// The commands end in a pass now. It goes on until somebody needs commands
    /// outside of it.
    pub fn leave_open(&mut self, pass: Open) {
        self.open = Some(pass);
    }

    fn close(&mut self) {
        if self.open.take().is_some() {
            let commands = self.batches[self.current].commands;
            // SAFETY: they are being recorded, as every end of that comes here
            // first, and they are in a pass.
            unsafe { self.shared.device.cmd_end_render_pass(commands) };
        }
    }

    fn record(&mut self) -> Result<vk::CommandBuffer, Error> {
        let batch = &mut self.batches[self.current];
        if batch.stage != Stage::Recording {
            let info = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            // SAFETY: the device is done with it, as `submit` waits before it
            // switches to a batch.
            unsafe {
                let device = &self.shared.device;
                device.begin_command_buffer(batch.commands, &info)?;
            }
            batch.stage = Stage::Recording;
        }
        Ok(batch.commands)
    }

    /// Puts data into a buffer for the commands. Returns where it is.
    pub fn add(&mut self, data: &[u8]) -> Result<(vk::Buffer, usize), Error> {
        self.record()?;
        let batch = &mut self.batches[self.current];
        let mut at = batch.used.next_multiple_of(ALIGNMENT);
        let has_room = |buffer: &Buffer| at + data.len() <= buffer.bytes().len();
        if !batch.buffers.last().is_some_and(has_room) {
            let usage = vk::BufferUsageFlags::TRANSFER_SRC
                | vk::BufferUsageFlags::VERTEX_BUFFER
                | vk::BufferUsageFlags::INDEX_BUFFER
                | vk::BufferUsageFlags::UNIFORM_BUFFER;
            let bytes = data.len().max(CHUNK);
            batch.buffers.push(Buffer::new(&self.shared, bytes, usage)?);
            at = 0;
        }
        let buffer = batch.buffers.last_mut().ok_or(Error::NoMemory)?;
        buffer.bytes_mut()[at..at + data.len()].copy_from_slice(data);
        batch.used = at + data.len();
        Ok((buffer.buffer, at))
    }

    /// Descriptors for a draw
    pub fn set(&mut self, layout: &Layout) -> Result<vk::DescriptorSet, Error> {
        layout.set_from(self.batches[self.current].sets)
    }

    /// Keeps images until all commands so far are done, and those that are being
    /// recorded. To call as soon as an image is replaced: a draw can still fail
    /// after that, and its local variables end then.
    pub fn keep(&mut self, images: impl IntoIterator<Item = Image>) {
        self.batches[self.current].images.extend(images);
    }

    pub fn keep_framebuffer(&mut self, framebuffer: Framebuffer) {
        self.batches[self.current].framebuffers.push(framebuffer);
    }

    /// To call after the commands of each draw
    pub fn count_draw(&mut self) -> Result<(), Error> {
        let batch = &mut self.batches[self.current];
        batch.draws += 1;
        let bytes: usize = batch.buffers.iter().map(|b| b.bytes().len()).sum();
        if batch.draws >= DRAWS || bytes >= BYTES {
            self.submit()?;
        }
        Ok(())
    }

    /// Lets the device begin, and waits until the other batch is done.
    fn submit(&mut self) -> Result<(), Error> {
        self.close();
        let batch = &mut self.batches[self.current];
        if batch.stage == Stage::Recording {
            let device = &self.shared.device;
            // SAFETY: the commands are valid, and all that they use stays.
            unsafe {
                device.end_command_buffer(batch.commands)?;
                let commands = [batch.commands];
                let submit = vk::SubmitInfo::default().command_buffers(&commands);
                device.queue_submit(self.queue, &[submit], batch.done)?;
            }
            batch.stage = Stage::Running;
        }
        self.current ^= 1;
        self.wait(self.current)
    }

    /// Waits until everything is done.
    pub fn finish(&mut self) -> Result<(), Error> {
        self.submit()?;
        self.wait(self.current ^ 1)
    }

    fn wait(&mut self, n: usize) -> Result<(), Error> {
        let batch = &mut self.batches[n];
        if batch.stage != Stage::Running {
            // It may have got images without any commands. Those before are done, as
            // everybody waits for the other batch first.
            batch.images.clear();
            return Ok(());
        }
        let start = Instant::now();
        let device = &self.shared.device;
        // SAFETY: the fence belongs to commands that run. After a failure, only
        // `drop` follows, which waits for the device.
        unsafe {
            device.wait_for_fences(&[batch.done], true, PATIENCE)?;
            device.reset_fences(&[batch.done])?;
            let flags = vk::DescriptorPoolResetFlags::empty();
            device.reset_descriptor_pool(batch.sets, flags)?;
        }
        self.waited += start.elapsed();
        batch.stage = Stage::Empty;
        (batch.draws, batch.used) = (0, 0);
        batch.buffers.truncate(1);
        batch.images.clear();
        batch.framebuffers.clear();
        Ok(())
    }
}

impl Drop for Batches {
    fn drop(&mut self) {
        let device = &self.shared.device;
        // SAFETY: nothing runs any more after waiting. The pool takes its
        // commands with it.
        unsafe {
            let _ = device.device_wait_idle();
            for batch in &self.batches {
                device.destroy_fence(batch.done, None);
                device.destroy_descriptor_pool(batch.sets, None);
            }
            device.destroy_command_pool(self.pool, None);
        }
    }
}
