//! The same pictures as with the reference rasterizer, but from a real device

mod device;
#[path = "../../radeon/tests/draws/mod.rs"]
mod draws;
#[path = "../../radeon/tests/raster/mod.rs"]
mod raster;
#[path = "../../radeon/tests/stream/mod.rs"]
mod stream;

use std::cell::RefCell;

use device::{Contents, gpu};
use raster::Raster;
use vblub_radeon::draw::{ColorFormat, Draw};
use vblub_radeon_vulkan::{Error, Renderer};

/// Without a device, the rasterizer draws, and `gpu` says so.
fn paint(raster: &mut Raster, draw: &Draw) {
    thread_local! {
        static RENDERER: RefCell<Option<Renderer>> =
            RefCell::new(gpu().map(|gpu| Renderer::new(gpu).unwrap()));
    }
    RENDERER.with_borrow_mut(|renderer| match renderer {
        Some(renderer) => {
            renderer
                .draw(draw, &mut Contents(&mut raster.memory))
                .unwrap();
            let missing = renderer.missing().iter();
            raster.missing.extend(missing);
        }
        None => raster.draw(draw),
    });
}

/// The draw with a triangle over 4096 by 4096 pixels
fn everywhere(mut draw: Draw) -> Draw {
    (draw.viewport.scale, draw.viewport.offset) = ([2048.0, 2048.0, 1.0], [2048.0, 2048.0, 0.0]);
    draw.inputs[0].values = vec![
        [-1.0, -1.0, 0.5, 1.0],
        [3.0, -1.0, 0.5, 1.0],
        [-1.0, 3.0, 0.5, 1.0],
    ];
    draw
}

/// The guest chooses all sizes, and must not fill the memory of the host.
#[test]
fn too_large_draws_are_refused() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = Renderer::new(gpu).unwrap();
    let mut memory = raster::Memory::default();
    let mut result = |draw: &Draw| renderer.draw(draw, &mut Contents(&mut memory));
    let textured = [
        stream::setup(),
        draws::texture(0x1000, 2),
        stream::embedded(stream::TRIANGLES, 3),
    ];
    let good = stream::run(&textured.concat()).draw();
    assert_eq!(result(&good), Ok(()));

    let good = everywhere(good);
    // Four targets with 4096 by 4096 pixels of 16 bytes
    let mut draw = good.clone();
    let mut target = draw.targets[0];
    (target.format, target.float) = (ColorFormat::Argb32323232, true);
    target.pitch = 4096;
    draw.targets = vec![target; 4];
    draw.areas[0].right = 4096;
    draw.areas[0].bottom = 4096;
    assert_eq!(result(&draw), Err(Error::TooMuch));
    // A few pixels in long lines
    let mut draw = good.clone();
    draw.targets[0].pitch = 1 << 20;
    draw.areas[0].right = 1;
    assert_eq!(result(&draw), Err(Error::TooMuch));
    // A texture, and too many small ones
    let mut draw = good.clone();
    (draw.textures[0].width, draw.textures[0].height) = (1 << 14, 1 << 14);
    assert_eq!(result(&draw), Err(Error::TooMuch));
    draw.textures[0].width = 1 << 10;
    assert_eq!(result(&draw), Ok(()));
    draw.textures = vec![draw.textures[0]; 5];
    assert_eq!(result(&draw), Err(Error::TooMuch));
    // The largest one for which the registers of a Radeon 9000 have room
    let mut draw = good.clone();
    let texture = &mut draw.textures[0];
    (texture.width, texture.height, texture.levels) = (1 << 15, 1 << 15, 16);
    assert_eq!(result(&draw), Err(Error::TooMuch));
    // It has few bytes as a single line. Some devices have such images.
    let texture = &mut draw.textures[0];
    (texture.height, texture.levels) = (1, 1);
    let (width, height) = (1 << 15, 1);
    let line = result(&draw);
    assert!(
        line.is_ok() || line == Err(Error::TooLarge { width, height }),
        "{line:?}"
    );
    // Vertices
    let mut draw = good.clone();
    draw.vertex_count = 1 << 24;
    assert_eq!(result(&draw), Err(Error::TooMuch));
    assert_eq!(result(&good), Ok(()));
}

/// Images of targets in ever new sizes do not add up.
#[test]
fn many_large_targets_one_after_the_other() {
    let Some(gpu) = gpu() else { return };
    let mut renderer = Renderer::new(gpu).unwrap();
    let mut memory = raster::Memory::default();
    let commands = [stream::setup(), stream::embedded(stream::TRIANGLES, 3)];
    let mut draw = everywhere(stream::run(&commands.concat()).draw());
    draw.targets[0].pitch = 4096;
    draw.areas[0].right = 4096;
    for bottom in 3000..3020 {
        draw.areas[0].bottom = bottom;
        let result = renderer.draw(&draw, &mut Contents(&mut memory));
        assert_eq!(result, Ok(()));
        // The images before the last one stay below the limit.
        assert!(renderer.image_bytes() <= (256 << 20) + 2 * 4096 * 4 * 3020);
    }
}
