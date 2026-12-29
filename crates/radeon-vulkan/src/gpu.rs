//! Loading Vulkan, choosing a device, and running commands on it

use std::ffi::{CStr, OsStr, OsString};
use std::sync::{Arc, OnceLock};
use std::{env, fmt, path::PathBuf};

use ash::{Device, Entry, Instance, khr, vk};
use vblub_radeon::spirv::Host;

/// A library that replaces those that the system knows. macOS has none itself,
/// and MoltenVK works without a loader.
const LIBRARY: &str = "VBLUB_VULKAN";
#[cfg(target_os = "macos")]
const LIBRARIES: &[&str] = &["libvulkan.dylib", "libvulkan.1.dylib", "libMoltenVK.dylib"];
#[cfg(windows)]
const LIBRARIES: &[&str] = &["vulkan-1.dll"];
#[cfg(not(any(target_os = "macos", windows)))]
const LIBRARIES: &[&str] = &["libvulkan.so.1", "libvulkan.so"];

const SUBSET: &CStr = c"VK_KHR_portability_subset";

/// For commands that never end: 10 seconds
pub(crate) const PATIENCE: u64 = 10_000_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The library that the user chose cannot be used.
    Library {
        name: OsString,
        reason: String,
    },
    Vulkan(vk::Result),
    /// The device has no memory of a kind that Vulkan promises.
    NoMemory,
    /// More than a device can have in one image
    TooLarge {
        width: u32,
        height: u32,
    },
    /// So much memory that it is no sensible draw
    TooMuch,
    /// Something that this crate cannot draw
    Unsupported(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Library { name, reason } => {
                write!(f, "{LIBRARY}={}: {reason}", name.display())
            }
            Self::Vulkan(result) => write!(f, "Vulkan: {result}"),
            Self::NoMemory => f.write_str("Vulkan: no fitting kind of memory"),
            Self::TooMuch => f.write_str("a draw needs too much memory"),
            Self::Unsupported(what) => write!(f, "cannot draw {what}"),
            Self::TooLarge { width, height } => {
                write!(f, "Vulkan: no images with {width} times {height} pixels")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<vk::Result> for Error {
    fn from(result: vk::Result) -> Self {
        Self::Vulkan(result)
    }
}

/// What has to live as long as anything on the device
pub(crate) struct Shared {
    pub device: Device,
    pub memory: vk::PhysicalDeviceMemoryProperties,
    pub limits: vk::PhysicalDeviceLimits,
    pub host: Host,
    pub features: vk::PhysicalDeviceFeatures,
    pub depth: DepthFormats,
    /// Whether textures of 32-bit floats can be filtered, and targets of them
    /// blended
    pub filters_floats: bool,
    pub blends_floats: bool,
    /// Whether targets can have colors of 16 bits, and be blended. Not all devices with
    /// Metal can do that.
    pub packs_colors: bool,
    /// For pictures with several samples per pixel, if the device can do all that
    /// they need
    pub smooth: Option<Smooth>,
    /// No graphics card draws, but the processor of this computer.
    is_processor: bool,
    instance: Instance,
}

pub(crate) struct Smooth {
    /// Numbers of samples that all targets can have
    pub counts: vk::SampleCountFlags,
    /// For passes that reduce depth to one sample
    pub passes: khr::create_renderpass2::Device,
}

/// The format for the card's 24 bits of depth and 8 of stencil. Each device has
/// at least one of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DepthFormats {
    Integer24,
    Float32,
}

impl Shared {
    /// Memory for a buffer or an image, with these properties. It is best if the
    /// processor can read it fast, or not at all if it is `hidden`.
    pub fn allocate(
        &self,
        needs: vk::MemoryRequirements,
        wanted: vk::MemoryPropertyFlags,
        hidden: bool,
    ) -> Result<vk::DeviceMemory, Error> {
        let kinds = self.memory.memory_types_as_slice();
        let fits = |&n: &usize| {
            needs.memory_type_bits >> n & 1 != 0 && kinds[n].property_flags.contains(wanted)
        };
        // Processors read other memory slowly.
        let cached = vk::MemoryPropertyFlags::HOST_CACHED;
        let best = (0..kinds.len()).filter(fits).max_by_key(|&n| {
            let flags = kinds[n].property_flags;
            if hidden {
                !flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE)
            } else {
                flags.contains(cached)
            }
        });
        let kind = best.ok_or(Error::NoMemory)?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind as u32);
        // SAFETY: the kind exists.
        Ok(unsafe { self.device.allocate_memory(&info, None) }?)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: everything on the device holds a reference to this, so nothing
        // is left. `Gpu` has waited for all commands.
        unsafe {
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}

/// A device that draws. Commands run one after the other.
pub struct Gpu {
    pub(crate) queue: vk::Queue,
    pub(crate) family: u32,
    pool: vk::CommandPool,
    commands: vk::CommandBuffer,
    done: vk::Fence,
    name: String,
    // Last, as the fields before need it
    pub(crate) shared: Arc<Shared>,
}

impl Gpu {
    /// `None` if this computer has no Vulkan, or no device that can draw
    pub fn new() -> Result<Option<Self>, Error> {
        // It stays loaded: MoltenVK crashes when one thread unloads it while
        // another one starts to use it.
        static LIBRARY: OnceLock<Result<Option<Entry>, Error>> = OnceLock::new();
        let Some(entry) = LIBRARY.get_or_init(load).as_ref().map_err(Error::clone)? else {
            return Ok(None);
        };
        let Some(instance) = instance(entry)? else {
            return Ok(None);
        };
        let found = choose(&instance);
        let (physical, family) = match found {
            Ok(Some(found)) => found,
            other => {
                // SAFETY: nothing was made with it.
                unsafe { instance.destroy_instance(None) };
                return other.map(|_| None);
            }
        };
        let (device, host, features, smooth) = match device(&instance, physical, family) {
            Ok(made) => made,
            Err(error) => {
                // SAFETY: as above
                unsafe { instance.destroy_instance(None) };
                return Err(error);
            }
        };
        // SAFETY: `physical` is from this instance.
        let (memory, properties, [float, integer, packed, packed_opaque]) = unsafe {
            let of = |format| {
                let known = instance.get_physical_device_format_properties(physical, format);
                known.optimal_tiling_features
            };
            (
                instance.get_physical_device_memory_properties(physical),
                instance.get_physical_device_properties(physical),
                [
                    of(vk::Format::R32G32B32A32_SFLOAT),
                    of(vk::Format::D24_UNORM_S8_UINT),
                    of(vk::Format::A1R5G5B5_UNORM_PACK16),
                    of(vk::Format::R5G6B5_UNORM_PACK16),
                ],
            )
        };
        use vk::FormatFeatureFlags as Can;
        let shared = Arc::new(Shared {
            device,
            memory,
            limits: properties.limits,
            host,
            features,
            depth: match integer.contains(Can::DEPTH_STENCIL_ATTACHMENT) {
                true => DepthFormats::Integer24,
                false => DepthFormats::Float32,
            },
            filters_floats: float.contains(Can::SAMPLED_IMAGE_FILTER_LINEAR),
            blends_floats: float.contains(Can::COLOR_ATTACHMENT_BLEND),
            packs_colors: (packed & packed_opaque).contains(
                Can::COLOR_ATTACHMENT_BLEND
                    | Can::SAMPLED_IMAGE
                    | Can::TRANSFER_SRC
                    | Can::TRANSFER_DST,
            ),
            smooth: smooth.map(|passes| {
                let limits = &properties.limits;
                Smooth {
                    counts: limits.framebuffer_color_sample_counts
                        & limits.framebuffer_depth_sample_counts
                        & limits.framebuffer_stencil_sample_counts,
                    passes,
                }
            }),
            is_processor: properties.device_type == vk::PhysicalDeviceType::CPU,
            instance,
        });
        let name = properties.device_name_as_c_str();
        let name = name.unwrap_or(c"?").to_string_lossy().into_owned();
        Self::with(shared, family, name).map(Some)
    }

    fn with(shared: Arc<Shared>, family: u32, name: String) -> Result<Self, Error> {
        let device = &shared.device;
        // SAFETY: the device was made with one queue of this family.
        let queue = unsafe { device.get_device_queue(family, 0) };
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(family);
        // SAFETY: as above
        let pool = unsafe { device.create_command_pool(&info, None) }?;
        // From here on, `drop` cleans up. It ignores handles that are null.
        let mut gpu = Self {
            queue,
            family,
            pool,
            commands: vk::CommandBuffer::null(),
            done: vk::Fence::null(),
            name,
            shared,
        };
        let device = &gpu.shared.device;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool is from this device.
        let (commands, done) = unsafe {
            (
                device.allocate_command_buffers(&info)?[0],
                device.create_fence(&vk::FenceCreateInfo::default(), None)?,
            )
        };
        (gpu.commands, gpu.done) = (commands, done);
        Ok(gpu)
    }

    /// The name of the device, for people
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the processor of this computer draws instead of a graphics card
    pub fn is_processor(&self) -> bool {
        self.shared.is_processor
    }

    /// Whether pictures with 16 bits for each pixel can stay on the device from one draw
    /// to the next. If not, each draw takes them through the card's memory, which is
    /// very slow.
    pub fn packs_colors(&self) -> bool {
        self.shared.packs_colors
    }

    /// Runs commands and waits until they are done.
    ///
    /// # Safety
    ///
    /// `record` may only add valid commands. All they use must stay until this
    /// returns.
    pub(crate) unsafe fn run(
        &mut self,
        record: impl FnOnce(&Device, vk::CommandBuffer),
    ) -> Result<(), Error> {
        let device = &self.shared.device;
        let info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the commands before are done, as every call waits for them.
        unsafe {
            device.begin_command_buffer(self.commands, &info)?;
            record(device, self.commands);
            device.end_command_buffer(self.commands)?;
            let commands = [self.commands];
            let submit = vk::SubmitInfo::default().command_buffers(&commands);
            device.queue_submit(self.queue, &[submit], self.done)?;
            let waited = device.wait_for_fences(&[self.done], true, PATIENCE);
            if waited.is_err() {
                // What they use may be freed after this returns.
                let _ = device.device_wait_idle();
            }
            device.reset_fences(&[self.done])?;
            Ok(waited?)
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        let device = &self.shared.device;
        // SAFETY: nothing runs any more after waiting. The pool takes its
        // commands with it.
        unsafe {
            let _ = device.device_wait_idle();
            device.destroy_fence(self.done, None);
            device.destroy_command_pool(self.pool, None);
        }
    }
}

fn load() -> Result<Option<Entry>, Error> {
    // SAFETY: loading a library runs its code. The user or the system chose it.
    let load = |name: &OsStr| unsafe { Entry::load_from(name) };
    if let Some(name) = env::var_os(LIBRARY).filter(|name| !name.is_empty()) {
        return load(&name).map(Some).map_err(|error| Error::Library {
            name,
            reason: error.to_string(),
        });
    }
    Ok(places().iter().find_map(|name| load(name.as_ref()).ok()))
}

/// The files that could be loaded, if they are there. None if only the system
/// knows where they are.
pub fn libraries() -> Vec<PathBuf> {
    if let Some(name) = env::var_os(LIBRARY).filter(|name| !name.is_empty()) {
        return vec![name.into()];
    }
    let mut places = places();
    places.retain(|place| place.is_absolute());
    places
}

/// Complete paths, because macOS can also look for a bare name in the current
/// folder, where anybody may have put something.
#[cfg(target_os = "macos")]
fn places() -> Vec<PathBuf> {
    // A package has MoltenVK beside the program.
    let program = env::current_exe().ok();
    let own = program.map(|path| path.with_file_name("libMoltenVK.dylib"));
    let folders = ["/usr/local/lib", "/opt/homebrew/lib"].map(PathBuf::from);
    let others = folders
        .iter()
        .flat_map(|folder| LIBRARIES.iter().map(|name| folder.join(name)));
    own.into_iter().chain(others).collect()
}

/// The system knows where they are.
#[cfg(not(target_os = "macos"))]
fn places() -> Vec<PathBuf> {
    LIBRARIES.iter().map(PathBuf::from).collect()
}

/// `None` if there is a loader without any driver
fn instance(entry: &Entry) -> Result<Option<Instance>, Error> {
    // SAFETY: the library is loaded.
    let known = unsafe { entry.enumerate_instance_extension_properties(None) }?;
    // Loaders hide MoltenVK unless this is asked for. Without a loader the
    // extension does not exist.
    let portable = has(&known, khr::portability_enumeration::NAME);
    let mut names = Vec::new();
    let mut flags = vk::InstanceCreateFlags::empty();
    if portable {
        names.push(khr::portability_enumeration::NAME.as_ptr());
        flags |= vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR;
    }
    let application = vk::ApplicationInfo::default()
        .application_name(c"vBlub")
        .api_version(vk::API_VERSION_1_1);
    let info = vk::InstanceCreateInfo::default()
        .application_info(&application)
        .enabled_extension_names(&names)
        .flags(flags);
    // SAFETY: all names are of extensions that exist.
    match unsafe { entry.create_instance(&info, None) } {
        Ok(instance) => Ok(Some(instance)),
        Err(vk::Result::ERROR_INCOMPATIBLE_DRIVER) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn has(known: &[vk::ExtensionProperties], name: &CStr) -> bool {
    known
        .iter()
        .any(|extension| extension.extension_name_as_c_str() == Ok(name))
}

/// The best device that can draw, and which of its queues
fn choose(instance: &Instance) -> Result<Option<(vk::PhysicalDevice, u32)>, Error> {
    // SAFETY: the instance exists, and so do the devices it tells.
    let devices = unsafe { instance.enumerate_physical_devices() }?;
    let usable = devices.into_iter().filter_map(|device| {
        // SAFETY: as above
        let (properties, families) = unsafe {
            (
                instance.get_physical_device_properties(device),
                instance.get_physical_device_queue_family_properties(device),
            )
        };
        if properties.api_version < vk::API_VERSION_1_1 {
            return None;
        }
        let draws = |family: &vk::QueueFamilyProperties| {
            family.queue_flags.contains(vk::QueueFlags::GRAPHICS)
        };
        let family = families.iter().position(draws)? as u32;
        let rank = match properties.device_type {
            vk::PhysicalDeviceType::DISCRETE_GPU => 0,
            vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
            vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
            _ => 3,
        };
        Some((rank, (device, family)))
    });
    let best = usable.min_by_key(|(rank, _)| *rank);
    Ok(best.map(|(_, found)| found))
}

type Made = (
    Device,
    Host,
    vk::PhysicalDeviceFeatures,
    Option<khr::create_renderpass2::Device>,
);

fn device(instance: &Instance, physical: vk::PhysicalDevice, family: u32) -> Result<Made, Error> {
    // SAFETY: `physical` is from this instance.
    let known = unsafe { instance.enumerate_device_extension_properties(physical) }?;
    // Vulkan demands it wherever it is offered.
    let subset = has(&known, SUBSET).then_some(SUBSET.as_ptr());
    const FLOATS: &CStr = khr::shader_float_controls::NAME;
    let mut floats = vk::PhysicalDeviceFloatControlsProperties::default();
    let controls = has(&known, FLOATS).then(|| {
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut floats);
        // SAFETY: Vulkan 1.1 has this function, and the device this structure.
        unsafe { instance.get_physical_device_properties2(physical, &mut properties) };
        FLOATS.as_ptr()
    });
    let host = Host {
        keeps_nan: floats.shader_signed_zero_inf_nan_preserve_float32 != 0,
    };
    let passes = [
        khr::create_renderpass2::NAME,
        khr::depth_stencil_resolve::NAME,
    ];
    let has_passes = passes.iter().all(|name| has(&known, name));
    let passes = passes.iter().filter(|_| has_passes);
    let names = subset.into_iter().chain(controls);
    let names: Vec<_> = names.chain(passes.map(|name| name.as_ptr())).collect();
    // SAFETY: as above
    let can = unsafe { instance.get_physical_device_features(physical) };
    // Without them, some pictures are not quite right.
    let features = vk::PhysicalDeviceFeatures {
        depth_clamp: can.depth_clamp,
        fill_mode_non_solid: can.fill_mode_non_solid,
        logic_op: can.logic_op,
        occlusion_query_precise: can.occlusion_query_precise,
        sampler_anisotropy: can.sampler_anisotropy,
        shader_clip_distance: can.shader_clip_distance,
        wide_lines: can.wide_lines,
        ..Default::default()
    };
    let queues = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(family)
        .queue_priorities(&[1.0])];
    let info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_features(&features)
        .enabled_extension_names(&names);
    // SAFETY: the family and the extensions exist.
    let device = unsafe { instance.create_device(physical, &info, None) }?;
    let passes = has_passes.then(|| khr::create_renderpass2::Device::new(instance, &device));
    Ok((device, host, features, passes))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn libraries_never_come_from_the_current_folder() {
        let places = super::places();
        assert!(places.iter().all(|place| place.is_absolute()));
        assert_eq!(places.len(), 7);
    }
}
