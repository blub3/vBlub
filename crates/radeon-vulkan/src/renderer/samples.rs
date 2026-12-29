//! Pictures with several samples per pixel.
//!
//! Draws go to an image with all samples, and [`Kept::image`] gets one value for
//! each pixel only when somebody needs it. The card's memory has room for the
//! samples, but nobody reads them there. So they get lost when the processor
//! writes to the picture, or the machine is saved: then all samples of a pixel
//! are the same until the guest draws again.

use std::sync::Arc;

use ash::vk;
use vblub_radeon::draw::{Draw, Spread, StencilFace, StencilOperation, spread};
use vblub_radeon::spirv::Compare;

use super::{Known, ONE_SAMPLE, Pass, Prepared, Renderer, describe};
use crate::gpu::Shared;
use crate::image::{Image, Shape, aspects};
use crate::kept::{Kind, Samples};
use crate::pipeline::Framebuffer;
use crate::surface::Rectangle;
use crate::{Error, Memory};

/// A pass that only makes one sample of several, for depth and stencil. For
/// colors there is a command.
pub(super) struct FirstSample {
    format: vk::Format,
    count: vk::SampleCountFlags,
    pass: vk::RenderPass,
    shared: Arc<Shared>,
}

impl FirstSample {
    /// `None` if the device cannot do it
    fn new(
        shared: &Arc<Shared>,
        format: vk::Format,
        count: vk::SampleCountFlags,
    ) -> Result<Option<Self>, Error> {
        let Some(smooth) = &shared.smooth else {
            return Ok(None);
        };
        let general = vk::ImageLayout::GENERAL;
        let attachments = [count, ONE_SAMPLE].map(|samples| {
            vk::AttachmentDescription2::default()
                .format(format)
                .samples(samples)
                .load_op(vk::AttachmentLoadOp::LOAD)
                .store_op(vk::AttachmentStoreOp::STORE)
                .stencil_load_op(vk::AttachmentLoadOp::LOAD)
                .stencil_store_op(vk::AttachmentStoreOp::STORE)
                .initial_layout(general)
                .final_layout(general)
        });
        let reference = |attachment| {
            vk::AttachmentReference2::default()
                .attachment(attachment)
                .layout(general)
                .aspect_mask(aspects(format))
        };
        let (from, to) = (reference(0), reference(1));
        // Every device can take the first sample.
        let mut resolve = vk::SubpassDescriptionDepthStencilResolve::default()
            .depth_resolve_mode(vk::ResolveModeFlags::SAMPLE_ZERO)
            .stencil_resolve_mode(vk::ResolveModeFlags::SAMPLE_ZERO)
            .depth_stencil_resolve_attachment(&to);
        let subpasses = [vk::SubpassDescription2::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .depth_stencil_attachment(&from)
            .push_next(&mut resolve)];
        let info = vk::RenderPassCreateInfo2::default()
            .attachments(&attachments)
            .subpasses(&subpasses);
        // SAFETY: all references are to attachments that exist, and the device was
        // made with the two extensions.
        let pass = unsafe { smooth.passes.create_render_pass2(&info, None) }?;
        Ok(Some(Self {
            format,
            count,
            pass,
            shared: shared.clone(),
        }))
    }
}

impl Drop for FirstSample {
    fn drop(&mut self) {
        // SAFETY: the renderer waits for the device before this goes.
        unsafe { self.shared.device.destroy_render_pass(self.pass, None) };
    }
}

impl Renderer {
    /// How many samples to draw with: as many as on the card, or the next larger
    /// number that the device has
    pub(super) fn samples(&self, draw: &Draw) -> vk::SampleCountFlags {
        let known = self.gpu.shared.smooth.as_ref().filter(|_| self.is_smooth);
        let known = known.map_or(ONE_SAMPLE, |smooth| smooth.counts);
        let mut counts = [2, 4, 8].into_iter();
        let fits = |count: &u32| *count >= draw.samples.into() && known.as_raw() & count != 0;
        match counts.find(|count| draw.samples > 1 && fits(count)) {
            Some(count) => vk::SampleCountFlags::from_raw(count),
            None => ONE_SAMPLE,
        }
    }

    /// Says so if a draw depends on stencils that `spread` did not know. Programs
    /// often begin with what somebody else left there, and fill it first.
    pub(super) fn doubt(&mut self, draw: &Draw, area: Rectangle, n: usize) {
        use StencilOperation::{Keep, Replace, Zero};
        let (Some(samples), Some(stencil)) = (&mut self.kept[n].samples, &draw.stencil) else {
            return;
        };
        if !samples.is_wrong_in(area) {
            return;
        }
        let faces = [stencil.front, stencil.back];
        let sets = |operation| [Replace, Zero].contains(&operation);
        if faces.iter().all(|face| face.compare == Compare::Always) {
            // Guess: a draw from the first corner fills its whole area. Programs fill
            // what they show, but the lines in the card's memory are often longer.
            let fills = faces.iter().all(|face| sets(face.depth_pass));
            let passes = draw
                .depth
                .is_none_or(|depth| depth.compare == Compare::Always);
            if fills && passes && stencil.write_mask == !0 && area[..2] == [0; 2] {
                samples.set_stencils([area[2], area[3]]);
                return;
            }
            let keeps = |face: &StencilFace| {
                let all = [face.depth_pass, face.depth_fail];
                all.into_iter()
                    .all(|operation| operation == Keep || sets(operation))
            };
            if faces.iter().all(keeps) {
                return;
            }
        }
        let what = "different stencils from the card's memory, with several samples";
        self.missing.insert(what);
    }

    /// Lets everybody see what was drawn with several samples.
    pub(super) fn average(&mut self, n: usize) -> Result<(), Error> {
        let kept = &mut self.kept[n];
        let Some(samples) = kept.samples.as_mut().filter(|samples| samples.is_newer) else {
            return Ok(());
        };
        let shared = self.gpu.shared.clone();
        let device = &shared.device;
        let commands = self.batches.commands()?;
        let (from, to) = (&samples.image, &kept.image);
        // SAFETY: commands are being recorded, and both images stay until they
        // are done.
        unsafe {
            from.wait(device, commands);
            to.wait(device, commands);
        }
        if let Kind::Color(_) = kept.kind {
            let layers = vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: 0,
                layer_count: 1,
            };
            let part = vk::ImageResolve::default()
                .src_subresource(layers)
                .dst_subresource(layers)
                .extent(vk::Extent3D {
                    width: kept.width,
                    height: kept.height,
                    depth: 1,
                });
            let general = vk::ImageLayout::GENERAL;
            // SAFETY: they have the same size and format.
            unsafe {
                let (from, to) = (from.image, to.image);
                device.cmd_resolve_image(commands, from, general, to, general, &[part]);
            }
        } else {
            let (format, count) = (kept.format, samples.count);
            let is_known = |pass: &FirstSample| (pass.format, pass.count) == (format, count);
            if !self.first_samples.iter().any(is_known) {
                let new = FirstSample::new(&shared, format, count)?;
                self.first_samples.extend(new);
            }
            if let Some(FirstSample { pass, .. }) =
                self.first_samples.iter().find(|pass| is_known(pass))
            {
                let size = [kept.width, kept.height];
                let framebuffer = Framebuffer::new(&shared, *pass, &[from.view, to.view], size)?;
                let begin = vk::RenderPassBeginInfo::default()
                    .render_pass(*pass)
                    .framebuffer(framebuffer.framebuffer)
                    .render_area(super::rectangle([0, 0, size[0], size[1]]));
                // SAFETY: the images are those that the pass expects.
                unsafe {
                    device.cmd_begin_render_pass(commands, &begin, vk::SubpassContents::INLINE);
                    device.cmd_end_render_pass(commands);
                }
                self.batches.keep_framebuffer(framebuffer);
            }
        }
        samples.is_newer = false;
        Ok(())
    }

    /// Makes a picture ready for draws with so many samples.
    pub(super) fn spread(
        &mut self,
        n: usize,
        count: vk::SampleCountFlags,
        memory: &mut dyn Memory,
    ) -> Result<(), Error> {
        let shared = self.gpu.shared.clone();
        let has = |samples: &Samples| samples.count == count;
        if !self.kept[n].samples.as_ref().is_some_and(has) {
            self.average(n)?;
            let kept = &mut self.kept[n];
            let shape = Shape {
                samples: count,
                ..Shape::target(kept.format, kept.width, kept.height)
            };
            let new = Samples {
                image: Image::new(&shared, shape)?,
                count,
                is_newer: false,
                old: 0..kept.height,
                wrong: Vec::new(),
            };
            let old = kept.samples.replace(new);
            self.batches.keep(old.map(|samples| samples.image));
        }
        let kept = &mut self.kept[n];
        let size = [kept.width, kept.height];
        let lines = match &mut kept.samples {
            Some(samples) if !samples.old.is_empty() => std::mem::take(&mut samples.old),
            _ => return Ok(()),
        };
        let mut depth_format = None;
        let to = match kept.kind {
            Kind::Color(target) => Spread::Color(target),
            Kind::Depth(depth) => {
                depth_format = Some(kept.format);
                let guess = kept.guess_stencil(&lines);
                if let (Some(samples), Some((_, wrong))) = (&mut kept.samples, &guess) {
                    samples.wrong.resize(kept.height as usize, 0..0);
                    let known = &mut samples.wrong[lines.start as usize..lines.end as usize];
                    known.clone_from_slice(wrong);
                }
                let stencil = guess.map(|(stencil, _)| stencil);
                Spread::Depth(depth, stencil)
            }
        };
        let draw = spread(to, size, lines.clone(), count.as_raw() as u8);
        let at = self.copy(n, size)?;
        let known = Known {
            origin: [0, 0],
            views: &[(0, self.kept[n].copies[at].image.view)],
            samples: count,
            old: &[],
            size,
        };
        let mut data = Vec::new();
        let indices = &draw.indices;
        let prepared = self.prepare(&draw, indices, depth_format, known, memory, &mut data)?;
        let Prepared { units, blocks, .. } = &prepared;
        let (buffer, start) = self.batches.add(&data)?;
        let set = self.batches.set(&self.layout)?;
        describe(&shared, set, buffer, start, *blocks, units);
        let pipeline = &self.pipelines[&prepared.state];
        let image = self.kept[n].target(count);
        let framebuffer = Framebuffer::new(&shared, pipeline.pass, &[image.view], size)?;
        let pass = Pass {
            draw: &draw,
            shared: &shared,
            layout: self.layout.layout,
            set,
            pipeline,
            area: [0, lines.start, size[0], lines.end - lines.start],
            origin: [0, 0],
            buffer,
            vertices: start + prepared.vertices,
            indices: start + prepared.indices,
            count: indices.len(),
            depth_format,
            query: None,
        };
        let commands = self.batches.commands()?;
        // SAFETY: as for the draws of the guest
        unsafe {
            image.wait(&shared.device, commands);
            pass.begin(&framebuffer, &shared.device, commands);
            pass.record(&shared.device, commands);
            shared.device.cmd_end_render_pass(commands);
        }
        self.batches.keep_framebuffer(framebuffer);
        self.batches.count_draw()
    }
}
