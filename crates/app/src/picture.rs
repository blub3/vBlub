//! Brings the shared picture of a machine to the graphics card, straight into
//! memory that the card reads.

use std::sync::mpsc::{self, Receiver, Sender};
use vblub_control::picture::{PictureReader, PictureTarget};
use wgpu::{
    Buffer, BufferDescriptor, BufferUsages, BufferViewMut, CommandEncoderDescriptor, Device,
    Extent3d, MapMode, Queue, TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDescriptor,
    TextureDimension, TextureFormat, TextureUsages, TextureView,
};

/// The next picture, while its rows come in
struct Next {
    size: [u32; 2],
    row_bytes: usize,
    /// Where the next row goes
    place: usize,
    buffer: Buffer,
    view: BufferViewMut,
}

/// What became of the picture
pub enum Change {
    /// It is as it was.
    None,
    Off,
    /// The texture shows something else.
    Contents,
    /// There is a new texture for a picture of this size.
    Texture(TextureView, [usize; 2]),
}

/// The screen of one machine
pub struct Screen {
    device: Device,
    queue: Queue,
    texture: Option<wgpu::Texture>,
    next: Option<Next>,
    /// Buffers come back when the card has read them.
    returned: Receiver<Buffer>,
    sender: Sender<Buffer>,
}

impl Screen {
    pub fn new(device: &Device, queue: &Queue) -> Self {
        let (sender, returned) = mpsc::channel();
        Self {
            device: device.clone(),
            queue: queue.clone(),
            texture: None,
            next: None,
            returned,
            sender,
        }
    }

    /// Takes over a new picture if there is one.
    pub fn update(&mut self, reader: &mut PictureReader) -> Change {
        if !reader.read(self) {
            return Change::None;
        }
        let Some(next) = self.next.take() else {
            self.texture = None;
            return Change::Off;
        };
        drop(next.view);
        next.buffer.unmap();
        let [width, height] = next.size;
        let size = Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let old = self.texture.take().filter(|old| old.size() == size);
        let is_new = old.is_none();
        let texture = old.unwrap_or_else(|| {
            self.device.create_texture(&TextureDescriptor {
                label: Some("screen"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Bgra8Unorm,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[],
            })
        });
        let source = TexelCopyBufferInfo {
            buffer: &next.buffer,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(next.row_bytes as u32),
                rows_per_image: None,
            },
        };
        let description = CommandEncoderDescriptor::default();
        let mut encoder = self.device.create_command_encoder(&description);
        encoder.copy_buffer_to_texture(source, texture.as_image_copy(), size);
        self.queue.submit([encoder.finish()]);
        let sender = self.sender.clone();
        let buffer = next.buffer.clone();
        next.buffer.map_async(MapMode::Write, .., move |result| {
            if result.is_ok() {
                _ = sender.send(buffer);
            }
        });
        let view = is_new.then(|| texture.create_view(&Default::default()));
        self.texture = Some(texture);
        match view {
            Some(view) => Change::Texture(view, [width as usize, height as usize]),
            None => Change::Contents,
        }
    }

    /// Memory for a picture. Buffers for other sizes go away.
    fn buffer(&self, bytes: u64) -> Buffer {
        let mut returned = self.returned.try_iter();
        returned
            .find(|buffer| buffer.size() == bytes)
            .unwrap_or_else(|| {
                self.device.create_buffer(&BufferDescriptor {
                    label: Some("screen"),
                    size: bytes,
                    usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                })
            })
    }
}

impl PictureTarget for Screen {
    fn begin(&mut self, width: usize, height: usize) {
        let most = self.device.limits().max_texture_dimension_2d as usize;
        if width == 0 || height == 0 || width.max(height) > most {
            self.next = None;
            return;
        }
        let size = [width as u32, height as u32];
        if let Some(next) = self.next.as_mut().filter(|next| next.size == size) {
            next.place = 0;
            return;
        }
        self.next = None;
        let row_bytes = (4 * width).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
        let buffer = self.buffer((row_bytes * height) as u64);
        // Fails only if the card is gone. Then nothing is shown any more, anyway.
        self.next = buffer.get_mapped_range_mut(..).ok().map(|view| Next {
            size,
            row_bytes,
            place: 0,
            view,
            buffer,
        });
    }

    fn row(&mut self, pixels: impl ExactSizeIterator<Item = u32>) {
        const OPAQUE: u32 = 0xff00_0000;
        let Some(next) = &mut self.next else {
            return;
        };
        let bytes = next.place..next.place + 4 * pixels.len();
        next.place += next.row_bytes;
        let (row, _) = next.view.slice(bytes).into_chunks::<4>();
        row.write_iter(pixels.map(|pixel| (pixel | OPAQUE).to_le_bytes()));
    }
}
