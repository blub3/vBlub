//! Lets the Radeon draw with Vulkan.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::ops::Range;

use vblub_machine::{CardCells, CardMemory, Draw, Painter, PixelCopy};
use vblub_radeon_vulkan::{Cells, Error, Gpu, Memory, Renderer};

pub struct VulkanPainter {
    renderer: Renderer,
    /// The kinds of problems that the user knows already. The guest causes them,
    /// so there must not be endless ones.
    said: BTreeSet<&'static str>,
}

struct Card<'a, 'b, 'c>(&'a mut CardMemory<'b, 'c>);

impl Memory for Card<'_, '_, '_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.0.read(address, to);
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.0.write(address, from);
    }

    fn card(&self) -> Option<&dyn Cells> {
        Some(self.0.card())
    }

    fn version(&self) -> Option<u64> {
        Some(self.0.card().contents_version())
    }
}

impl VulkanPainter {
    /// None if there is no Vulkan library, or no device for it.
    pub fn new() -> Result<Option<Self>, Error> {
        let Some(gpu) = Gpu::new()? else {
            return Ok(None);
        };
        let renderer = Renderer::new(gpu)?;
        Ok(Some(Self {
            renderer,
            said: BTreeSet::new(),
        }))
    }

    /// The name of the device
    pub fn device(&self) -> &str {
        self.renderer.gpu().name()
    }

    /// Whether the processor of this computer draws, which is slow
    pub fn is_processor(&self) -> bool {
        self.renderer.gpu().is_processor()
    }

    fn say(&mut self, kind: &'static str, message: impl Display) {
        if self.said.insert(kind) {
            eprintln!("[Radeon: {message}]");
        }
    }
}

/// Whether the sandbox can be the reason that there is no painter. The other errors are
/// about what the device is able to do.
pub fn can_be_sandbox(error: &Error) -> bool {
    matches!(error, Error::Library { .. } | Error::Vulkan(_))
}

impl Painter for VulkanPainter {
    fn draw(&mut self, draw: &Draw, memory: &mut CardMemory) -> bool {
        let known = self.renderer.missing().len();
        let result = self.renderer.draw(draw, &mut Card(memory));
        if self.renderer.missing().len() > known {
            let missing = self.renderer.missing().clone();
            for what in missing {
                self.say(what, format_args!("not drawn as it should be: {what}"));
            }
        }
        self.go_on(result)
    }

    fn settle(&mut self, places: Range<u32>, write: bool, memory: &CardCells) -> bool {
        let result = self.renderer.settle(places, write, memory);
        self.go_on(result)
    }

    fn copy(&mut self, copy: &PixelCopy, memory: &CardCells) -> Option<bool> {
        let result = self.renderer.copy_pixels(copy, memory);
        let is_done = *result.as_ref().unwrap_or(&false);
        self.go_on(result.map(|_| ())).then_some(is_done)
    }

    fn count_pixels(&mut self) {
        self.renderer.count_pixels();
    }

    fn counted(&mut self) -> Option<Option<u32>> {
        let result = self.renderer.counted();
        let count = result.as_ref().ok().copied().flatten();
        let count = count.map(|count| count.try_into().unwrap_or(u32::MAX));
        self.go_on(result.map(|_| ())).then_some(count)
    }

    fn refused(&mut self, name: &'static str, reason: &dyn Display) {
        self.say(name, format_args!("not drawn: {reason}"));
    }

    fn forget(&mut self) {
        self.renderer.forget();
    }
}

impl VulkanPainter {
    /// Tells the user about an error, and returns whether it can still draw.
    fn go_on(&mut self, result: Result<(), Error>) -> bool {
        match result {
            Ok(()) => true,
            // Others can still work.
            Err(error @ (Error::TooLarge { .. } | Error::TooMuch | Error::Unsupported(_))) => {
                let kind = match error {
                    Error::TooLarge { .. } => "large",
                    Error::Unsupported(what) => what,
                    _ => "much",
                };
                self.say(kind, error);
                true
            }
            Err(error) => {
                let end = "it draws no 3D pictures any more";
                self.say(end, format_args!("{error}; {end}"));
                false
            }
        }
    }
}
