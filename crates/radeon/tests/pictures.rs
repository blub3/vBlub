//! Pictures of the reference rasterizer

mod draws;
mod raster;
mod stream;

use draws::{picture_of, record, texture, textured};
use raster::Raster;
use stream::set;
use vblub_radeon::draw::Draw;
use vblub_radeon::r300::registers as r;

fn paint(raster: &mut Raster, draw: &Draw) {
    raster.draw(draw);
}

#[test]
fn missing_features_are_named() {
    // Only for large texels
    let mixed = set(r::TX_FILTER0, &[2 << 9 | 1 << 11]);
    let commands = [texture(0x1000, 2), mixed, textured([-1.0, -1.0, 1.0, 1.0])];
    let picture = picture_of(&record(&commands, &[]));
    assert!(picture.raster.missing.contains("filtered textures"));
}
