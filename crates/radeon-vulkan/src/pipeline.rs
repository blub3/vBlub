//! Shaders and fixed state for a kind of draws

use std::collections::HashMap;
use std::sync::Arc;

use ash::vk;
use vblub_radeon::draw::{
    Blend, BlendFactor, BlendOperation, Fill, StencilFace, StencilOperation, Topology,
};
use vblub_radeon::shader::fragment::FragmentProgram;
use vblub_radeon::shader::vertex::VertexProgram;
use vblub_radeon::spirv::{
    self, Compare, FRAGMENT_BINDING, FragmentInterface, Host, TEXTURE_BINDING, TEXTURE_UNITS,
    VERTEX_BINDING, VertexInterface,
};

use crate::Error;
use crate::gpu::Shared;

/// Everything that a pipeline depends on
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct State {
    /// Numbers from [`Shaders`]
    pub shaders: [usize; 2],
    /// The locations of the vertex inputs, which are four floats each and follow
    /// each other in a vertex
    pub inputs: Vec<u32>,
    pub topology: Topology,
    pub fill: Fill,
    pub cull: vk::CullModeFlags,
    pub front_positive: bool,
    /// Limit the depth instead of cutting off what is outside.
    pub depth_clamp: bool,
    /// Locations and formats of the targets
    pub targets: Vec<(u32, vk::Format)>,
    pub color_mask: [bool; 4],
    pub blend: Option<Blend>,
    pub logic_operation: Option<u8>,
    pub depth: Option<vk::Format>,
    pub depth_compare: Compare,
    pub depth_write: bool,
    /// Front and back
    pub stencil: Option<[StencilFace; 2]>,
    pub samples: vk::SampleCountFlags,
}

/// All programs so far as modules, so that each is translated only once
#[derive(Default)]
pub(crate) struct Shaders {
    vertex: HashMap<(Arc<VertexProgram>, VertexInterface), usize>,
    fragment: HashMap<(Arc<FragmentProgram>, FragmentInterface), usize>,
    words: Vec<Vec<u32>>,
    recent_vertex: Recent<VertexProgram, VertexInterface>,
    recent_fragment: Recent<FragmentProgram, FragmentInterface>,
}

/// The modules of the last draws. Hashing a program takes much longer than seeing that
/// it is still the same one.
///
/// The addresses are those of decoded programs on the host, which never change. When the
/// driver writes other values, the card forgets its program and decodes a new one. That
/// cannot get the address of an old one that is still here, as this list keeps it alive.
struct Recent<P, I>(Vec<(Arc<P>, I, usize)>);

/// So many are compared one after the other.
const RECENT: usize = 8;

impl<P, I> Default for Recent<P, I> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<P, I: PartialEq> Recent<P, I> {
    fn find(&self, program: &Arc<P>, interface: &I) -> Option<usize> {
        let is_same = |(p, i, _): &&(Arc<P>, I, usize)| Arc::ptr_eq(p, program) && i == interface;
        self.0.iter().find(is_same).map(|(.., number)| *number)
    }

    fn add(&mut self, program: Arc<P>, interface: I, number: usize) {
        self.0.truncate(RECENT - 1);
        self.0.insert(0, (program, interface, number));
    }
}

impl Shaders {
    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn vertex(
        &mut self,
        program: &Arc<VertexProgram>,
        interface: &VertexInterface,
        host: Host,
    ) -> usize {
        if let Some(number) = self.recent_vertex.find(program, interface) {
            return number;
        }
        let key = (program.clone(), interface.clone());
        let number = *self.vertex.entry(key).or_insert_with(|| {
            self.words.push(spirv::vertex(program, interface, host));
            self.words.len() - 1
        });
        let (program, interface) = (program.clone(), interface.clone());
        self.recent_vertex.add(program, interface, number);
        number
    }

    pub fn fragment(
        &mut self,
        program: &Arc<FragmentProgram>,
        interface: &FragmentInterface,
        host: Host,
    ) -> usize {
        if let Some(number) = self.recent_fragment.find(program, interface) {
            return number;
        }
        let key = (program.clone(), interface.clone());
        let number = *self.fragment.entry(key).or_insert_with(|| {
            self.words.push(spirv::fragment(program, interface, host));
            self.words.len() - 1
        });
        let (program, interface) = (program.clone(), interface.clone());
        self.recent_fragment.add(program, interface, number);
        number
    }
}

/// The resources that all shaders have
pub(crate) struct Layout {
    pub set: vk::DescriptorSet,
    pub layout: vk::PipelineLayout,
    set_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    shared: Arc<Shared>,
}

pub(crate) const UNIFORM: vk::DescriptorType = vk::DescriptorType::UNIFORM_BUFFER;
pub(crate) const TEXTURE: vk::DescriptorType = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;

impl Layout {
    pub fn new(shared: &Arc<Shared>) -> Result<Self, Error> {
        let mut result = Self {
            set: vk::DescriptorSet::null(),
            layout: vk::PipelineLayout::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            pool: vk::DescriptorPool::null(),
            shared: shared.clone(),
        };
        let binding = |binding, kind, stage| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(kind)
                .descriptor_count(1)
                .stage_flags(stage)
        };
        let fragment = vk::ShaderStageFlags::FRAGMENT;
        let mut bindings = vec![
            binding(VERTEX_BINDING, UNIFORM, vk::ShaderStageFlags::VERTEX),
            binding(FRAGMENT_BINDING, UNIFORM, fragment),
        ];
        let units = 0..TEXTURE_UNITS as u32;
        bindings.extend(units.map(|n| binding(TEXTURE_BINDING + n, TEXTURE, fragment)));
        let device = &shared.device;
        // SAFETY: the bindings are valid.
        unsafe {
            let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
            result.set_layout = device.create_descriptor_set_layout(&info, None)?;
            let layouts = [result.set_layout];
            let info = vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts);
            result.layout = device.create_pipeline_layout(&info, None)?;
        }
        result.pool = Self::pool(device, 1)?;
        result.set = result.set_from(result.pool)?;
        Ok(result)
    }
}

impl Layout {
    /// Room for the descriptors of so many draws
    pub fn pool(device: &ash::Device, draws: u32) -> Result<vk::DescriptorPool, Error> {
        let sizes = [(UNIFORM, 2), (TEXTURE, TEXTURE_UNITS as u32)].map(|(ty, count)| {
            vk::DescriptorPoolSize {
                ty,
                descriptor_count: count * draws,
            }
        });
        let info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(draws)
            .pool_sizes(&sizes);
        // SAFETY: valid for any number
        Ok(unsafe { device.create_descriptor_pool(&info, None) }?)
    }

    /// Descriptors from a pool that has room for them
    pub fn set_from(&self, pool: vk::DescriptorPool) -> Result<vk::DescriptorSet, Error> {
        let layouts = [self.set_layout];
        let info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(&layouts);
        // SAFETY: both are from this device.
        Ok(unsafe { self.shared.device.allocate_descriptor_sets(&info) }?[0])
    }
}

/// Targets, and the depth, for a pass
pub(crate) struct Framebuffer {
    pub framebuffer: vk::Framebuffer,
    shared: Arc<Shared>,
}

impl Framebuffer {
    pub fn new(
        shared: &Arc<Shared>,
        pass: vk::RenderPass,
        views: &[vk::ImageView],
        [width, height]: [u32; 2],
    ) -> Result<Self, Error> {
        let info = vk::FramebufferCreateInfo::default()
            .render_pass(pass)
            .attachments(views)
            .width(width)
            .height(height)
            .layers(1);
        Ok(Self {
            // SAFETY: the images have at least this size and the formats of the
            // pass.
            framebuffer: unsafe { shared.device.create_framebuffer(&info, None) }?,
            shared: shared.clone(),
        })
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        let device = &self.shared.device;
        // SAFETY: the device is done with it.
        unsafe { device.destroy_framebuffer(self.framebuffer, None) };
    }
}

impl Drop for Layout {
    fn drop(&mut self) {
        let device = &self.shared.device;
        // SAFETY: the device is done with them. The set goes with its pool.
        unsafe {
            device.destroy_descriptor_pool(self.pool, None);
            device.destroy_pipeline_layout(self.layout, None);
            device.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

/// `drop` ignores handles that are still null.
pub(crate) struct Pipeline {
    pub pipeline: vk::Pipeline,
    /// Its attachments are the targets, and then the depth. It keeps what is in
    /// them.
    pub pass: vk::RenderPass,
    modules: [vk::ShaderModule; 2],
    shared: Arc<Shared>,
}

impl Pipeline {
    pub fn new(
        shared: &Arc<Shared>,
        layout: &Layout,
        shaders: &Shaders,
        state: &State,
    ) -> Result<Self, Error> {
        let mut result = Self {
            pipeline: vk::Pipeline::null(),
            pass: vk::RenderPass::null(),
            modules: [vk::ShaderModule::null(); 2],
            shared: shared.clone(),
        };
        for (module, &number) in result.modules.iter_mut().zip(&state.shaders) {
            let info = vk::ShaderModuleCreateInfo::default().code(&shaders.words[number]);
            // SAFETY: `spirv` makes valid modules from any program.
            *module = unsafe { shared.device.create_shader_module(&info, None) }?;
        }
        result.pass(state)?;
        result.pipeline(layout, state)?;
        Ok(result)
    }

    fn pass(&mut self, state: &State) -> Result<(), Error> {
        let general = vk::ImageLayout::GENERAL;
        let formats = state.targets.iter().map(|(_, format)| *format);
        let attachments: Vec<_> = formats
            .chain(state.depth)
            .map(|format| {
                vk::AttachmentDescription::default()
                    .format(format)
                    .samples(state.samples)
                    .load_op(vk::AttachmentLoadOp::LOAD)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .stencil_load_op(vk::AttachmentLoadOp::LOAD)
                    .stencil_store_op(vk::AttachmentStoreOp::STORE)
                    .initial_layout(general)
                    .final_layout(general)
            })
            .collect();
        let mut colors = vec![
            vk::AttachmentReference {
                attachment: vk::ATTACHMENT_UNUSED,
                layout: general,
            };
            color_count(state)
        ];
        for (n, (location, _)) in state.targets.iter().enumerate() {
            colors[*location as usize].attachment = n as u32;
        }
        let depth = vk::AttachmentReference {
            attachment: state.targets.len() as u32,
            layout: general,
        };
        let mut subpass = vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&colors);
        if state.depth.is_some() {
            subpass = subpass.depth_stencil_attachment(&depth);
        }
        let subpasses = [subpass];
        let info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpasses);
        // SAFETY: all references are to attachments that exist.
        self.pass = unsafe { self.shared.device.create_render_pass(&info, None) }?;
        Ok(())
    }

    fn pipeline(&mut self, layout: &Layout, state: &State) -> Result<(), Error> {
        let kinds = [vk::ShaderStageFlags::VERTEX, vk::ShaderStageFlags::FRAGMENT];
        let stages = [0, 1].map(|n| {
            vk::PipelineShaderStageCreateInfo::default()
                .stage(kinds[n])
                .module(self.modules[n])
                .name(c"main")
        });

        const VECTOR: u32 = 16;
        let locations = state.inputs.iter().zip(0..);
        let attributes: Vec<_> = locations
            .map(|(&location, n)| vk::VertexInputAttributeDescription {
                location,
                binding: 0,
                format: vk::Format::R32G32B32A32_SFLOAT,
                offset: n * VECTOR,
            })
            .collect();
        let bindings = [vk::VertexInputBindingDescription {
            binding: 0,
            stride: state.inputs.len() as u32 * VECTOR,
            input_rate: vk::VertexInputRate::VERTEX,
        }];
        let mut input = vk::PipelineVertexInputStateCreateInfo::default();
        if !attributes.is_empty() {
            input = input
                .vertex_binding_descriptions(&bindings)
                .vertex_attribute_descriptions(&attributes);
        }
        let assembly =
            vk::PipelineInputAssemblyStateCreateInfo::default().topology(match state.topology {
                Topology::Lines => vk::PrimitiveTopology::LINE_LIST,
                Topology::Points | Topology::Triangles => vk::PrimitiveTopology::TRIANGLE_LIST,
            });
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .depth_clamp_enable(state.depth_clamp)
            .polygon_mode(match state.fill {
                Fill::Points => vk::PolygonMode::POINT,
                Fill::Lines => vk::PolygonMode::LINE,
                Fill::Solid => vk::PolygonMode::FILL,
            })
            .cull_mode(state.cull)
            // Vulkan's formula for the area has the other sign.
            .front_face(match state.front_positive {
                true => vk::FrontFace::CLOCKWISE,
                false => vk::FrontFace::COUNTER_CLOCKWISE,
            })
            .depth_bias_enable(true)
            .line_width(1.0);
        let samples =
            vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(state.samples);

        let [front, back] = state
            .stencil
            .map_or([vk::StencilOpState::default(); 2], |faces| {
                faces.map(stencil)
            });
        let depth = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(true)
            .depth_write_enable(state.depth_write)
            .depth_compare_op(compare(state.depth_compare))
            .stencil_test_enable(state.stencil.is_some())
            .front(front)
            .back(back);

        let channels = [
            vk::ColorComponentFlags::R,
            vk::ColorComponentFlags::G,
            vk::ColorComponentFlags::B,
            vk::ColorComponentFlags::A,
        ];
        let mut mask = vk::ColorComponentFlags::empty();
        for (channel, written) in channels.into_iter().zip(state.color_mask) {
            if written {
                mask |= channel;
            }
        }
        let mut attachment =
            vk::PipelineColorBlendAttachmentState::default().color_write_mask(mask);
        if let Some(Blend { color, alpha }) = &state.blend {
            attachment = attachment
                .blend_enable(true)
                .src_color_blend_factor(factor(color.source))
                .dst_color_blend_factor(factor(color.destination))
                .color_blend_op(operation(color.operation))
                .src_alpha_blend_factor(factor(alpha.source))
                .dst_alpha_blend_factor(factor(alpha.destination))
                .alpha_blend_op(operation(alpha.operation));
        }
        let attachments = vec![attachment; color_count(state)];
        let mut blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
        if let Some(code) = state.logic_operation {
            blend = blend.logic_op_enable(true).logic_op(logic(code));
        }
        let changing = [
            vk::DynamicState::VIEWPORT,
            vk::DynamicState::SCISSOR,
            vk::DynamicState::DEPTH_BIAS,
            vk::DynamicState::BLEND_CONSTANTS,
            vk::DynamicState::STENCIL_COMPARE_MASK,
            vk::DynamicState::STENCIL_WRITE_MASK,
            vk::DynamicState::STENCIL_REFERENCE,
            vk::DynamicState::LINE_WIDTH,
        ];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&changing);
        let mut info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout.layout)
            .render_pass(self.pass);
        if state.depth.is_some() {
            info = info.depth_stencil_state(&depth);
        }
        // SAFETY: the renderer only asks for features that are on, and for
        // programs that fit each other.
        let made = unsafe {
            let cache = vk::PipelineCache::null();
            let device = &self.shared.device;
            device.create_graphics_pipelines(cache, &[info], None)
        };
        self.pipeline = made.map_err(|(_, error)| error)?[0];
        Ok(())
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        let device = &self.shared.device;
        // SAFETY: the device is done with them.
        unsafe {
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_render_pass(self.pass, None);
            for module in self.modules {
                device.destroy_shader_module(module, None);
            }
        }
    }
}

/// One more than the highest location
fn color_count(state: &State) -> usize {
    let locations = state.targets.iter().map(|(location, _)| *location as usize);
    locations.max().map_or(0, |last| last + 1)
}

fn compare(compare: Compare) -> vk::CompareOp {
    match compare {
        Compare::Never => vk::CompareOp::NEVER,
        Compare::Less => vk::CompareOp::LESS,
        Compare::Equal => vk::CompareOp::EQUAL,
        Compare::LessOrEqual => vk::CompareOp::LESS_OR_EQUAL,
        Compare::Greater => vk::CompareOp::GREATER,
        Compare::NotEqual => vk::CompareOp::NOT_EQUAL,
        Compare::GreaterOrEqual => vk::CompareOp::GREATER_OR_EQUAL,
        Compare::Always => vk::CompareOp::ALWAYS,
    }
}

fn stencil(face: StencilFace) -> vk::StencilOpState {
    let operation = |operation| match operation {
        StencilOperation::Keep => vk::StencilOp::KEEP,
        StencilOperation::Zero => vk::StencilOp::ZERO,
        StencilOperation::Replace => vk::StencilOp::REPLACE,
        StencilOperation::IncrementClamp => vk::StencilOp::INCREMENT_AND_CLAMP,
        StencilOperation::DecrementClamp => vk::StencilOp::DECREMENT_AND_CLAMP,
        StencilOperation::Invert => vk::StencilOp::INVERT,
        StencilOperation::IncrementWrap => vk::StencilOp::INCREMENT_AND_WRAP,
        StencilOperation::DecrementWrap => vk::StencilOp::DECREMENT_AND_WRAP,
    };
    vk::StencilOpState {
        fail_op: operation(face.fail),
        pass_op: operation(face.depth_pass),
        depth_fail_op: operation(face.depth_fail),
        compare_op: compare(face.compare),
        ..Default::default()
    }
}

fn operation(operation: BlendOperation) -> vk::BlendOp {
    match operation {
        BlendOperation::Add => vk::BlendOp::ADD,
        BlendOperation::Subtract => vk::BlendOp::SUBTRACT,
        BlendOperation::ReverseSubtract => vk::BlendOp::REVERSE_SUBTRACT,
        BlendOperation::Minimum => vk::BlendOp::MIN,
        BlendOperation::Maximum => vk::BlendOp::MAX,
    }
}

fn factor(factor: BlendFactor) -> vk::BlendFactor {
    use BlendFactor as F;
    match factor {
        F::Zero => vk::BlendFactor::ZERO,
        F::One => vk::BlendFactor::ONE,
        F::SourceColor => vk::BlendFactor::SRC_COLOR,
        F::OneMinusSourceColor => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
        F::DestinationColor => vk::BlendFactor::DST_COLOR,
        F::OneMinusDestinationColor => vk::BlendFactor::ONE_MINUS_DST_COLOR,
        F::SourceAlpha => vk::BlendFactor::SRC_ALPHA,
        F::OneMinusSourceAlpha => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        F::DestinationAlpha => vk::BlendFactor::DST_ALPHA,
        F::OneMinusDestinationAlpha => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
        F::SourceAlphaSaturate => vk::BlendFactor::SRC_ALPHA_SATURATE,
        F::ConstantColor => vk::BlendFactor::CONSTANT_COLOR,
        F::OneMinusConstantColor => vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR,
        F::ConstantAlpha => vk::BlendFactor::CONSTANT_ALPHA,
        F::OneMinusConstantAlpha => vk::BlendFactor::ONE_MINUS_CONSTANT_ALPHA,
    }
}

/// Bit n of GDI's codes is the result for n = 2 * source + destination.
fn logic(code: u8) -> vk::LogicOp {
    const CODES: [vk::LogicOp; 16] = [
        vk::LogicOp::CLEAR,
        vk::LogicOp::NOR,
        vk::LogicOp::AND_INVERTED,
        vk::LogicOp::COPY_INVERTED,
        vk::LogicOp::AND_REVERSE,
        vk::LogicOp::INVERT,
        vk::LogicOp::XOR,
        vk::LogicOp::NAND,
        vk::LogicOp::AND,
        vk::LogicOp::EQUIVALENT,
        vk::LogicOp::NO_OP,
        vk::LogicOp::OR_INVERTED,
        vk::LogicOp::COPY,
        vk::LogicOp::OR_REVERSE,
        vk::LogicOp::OR,
        vk::LogicOp::SET,
    ];
    CODES[usize::from(code) % 16]
}
