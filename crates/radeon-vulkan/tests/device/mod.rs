//! A device for the tests, if there is one

#![allow(dead_code, reason = "each test file uses other parts of this module")]

use std::cell::RefCell;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard, Once, PoisonError};
use std::{env, fs, io};

use vblub_radeon_vulkan::{Gpu, Memory};

use crate::raster;

/// Set where tests must not pass without a device, such as in CI
const REQUIRED: &str = "VBLUB_VULKAN_REQUIRED";

/// Without a device, the tests end and say so. From here to its end, a test is the only
/// one with devices: NVIDIA's driver for Linux (620.73) can wait forever in
/// `vkDestroyDevice` while another thread uses a device of its own.
pub fn gpu() -> Option<Gpu> {
    static TURN: Mutex<()> = Mutex::new(());
    thread_local! {
        // A test may open several devices, and has a thread of its own.
        static MINE: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) };
    }
    MINE.with_borrow_mut(|mine| {
        // A test that failed leaves nothing that the next one could find.
        mine.get_or_insert_with(|| TURN.lock().unwrap_or_else(PoisonError::into_inner));
    });
    static ONCE: Once = Once::new();
    let gpu = Gpu::new().expect("Vulkan is there, but does not work");
    assert!(
        gpu.is_some() || env::var_os(REQUIRED).is_none(),
        "{REQUIRED} is set, but there is no Vulkan device"
    );
    ONCE.call_once(|| {
        let text = match &gpu {
            Some(gpu) => format!("Vulkan device: {}", gpu.name()),
            None => "SKIPPED: no Vulkan device, nothing is tested here".to_owned(),
        };
        // Not `eprintln`, whose text the test program hides
        let _ = writeln!(io::stderr(), "\n{text}");
    });
    gpu
}

/// For draws that could stop a graphics card, and with it the desktop of whoever runs
/// the tests. The test with this name starts again in a process of its own, where Vulkan
/// only has Mesa's lavapipe, which is the processor. Returns true there, and false in the
/// first process, for which nothing is left to do.
///
/// Vulkan's validation layer watches it if it is installed and `watched` says so: then
/// each of its messages is a failure. The layer itself needs much memory.
pub fn is_alone_with_lavapipe(test: &str, watched: bool) -> bool {
    const ALONE: &str = "VBLUB_TEST_ALONE";
    if env::var_os(ALONE).is_some() {
        assert!(gpu().is_some_and(|gpu| gpu.is_processor()));
        return true;
    }
    let drivers = fs::read_dir("/usr/share/vulkan/icd.d")
        .into_iter()
        .flatten();
    let is_lavapipe = |name: &str| name.starts_with("lvp_icd") && name.ends_with(".json");
    let mut drivers = drivers.filter_map(|file| Some(file.ok()?.path()));
    let Some(driver) = drivers.find(|path| {
        path.file_name()
            .is_some_and(|name| is_lavapipe(&name.to_string_lossy()))
    }) else {
        let _ = writeln!(io::stderr(), "\nSKIPPED: {test} needs Mesa's lavapipe");
        return false;
    };
    let mut command = Command::new(env::current_exe().unwrap());
    let layer = "/usr/share/vulkan/explicit_layer.d/VkLayer_khronos_validation.json";
    if watched && Path::new(layer).exists() {
        command.env("VK_INSTANCE_LAYERS", "VK_LAYER_KHRONOS_validation");
    }
    let result = command
        .args([test, "--exact", "--include-ignored", "--nocapture"])
        .env(ALONE, "1")
        .env("VK_DRIVER_FILES", driver)
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let (out, errors) = (text(&result.stdout), text(&result.stderr));
    assert!(
        result.status.success()
            && out.contains("1 passed")
            // Not all of them have the number of a rule.
            && ![&out, &errors].iter().any(|text| text.contains("Validation Error")),
        "{}\n{out}\n{errors}",
        result.status
    );
    false
}

/// The memory of the reference rasterizer
pub struct Contents<'a>(pub &'a mut raster::Memory);

impl Memory for Contents<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.0.read_all(address, to);
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.0.write_all(address, from);
    }

    fn is_on_card(&self, address: u32) -> bool {
        raster::CARD.contains(&address)
    }
}
