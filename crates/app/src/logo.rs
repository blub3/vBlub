//! The logo, in the sizes that the window needs

use egui::{ColorImage, Image, TextureHandle, TextureOptions, Ui, Vec2, load::SizedTexture};
use std::io::Cursor;

/// By their width, the smallest first
const FILES: [(usize, &[u8]); 6] = [
    (48, include_bytes!("../../../assets/logo-48.png")),
    (64, include_bytes!("../../../assets/logo-64.png")),
    (96, include_bytes!("../../../assets/logo-96.png")),
    (128, include_bytes!("../../../assets/logo-128.png")),
    (256, include_bytes!("../../../assets/logo-256.png")),
    (512, include_bytes!("../../../assets/logo-512.png")),
];

/// Width, height and RGBA. The files are part of the program, and a test reads all.
fn decode(file: &[u8]) -> Result<(usize, usize, Vec<u8>), png::DecodingError> {
    let mut reader = png::Decoder::new(Cursor::new(file)).read_info()?;
    let mut pixels = vec![0; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut pixels)?;
    Ok((info.width as usize, info.height as usize, pixels))
}

/// For the system, which makes it smaller itself
pub fn icon() -> Option<winit::window::Icon> {
    let (width, height, pixels) = decode(FILES[1].1).ok()?;
    winit::window::Icon::from_rgba(pixels, width as u32, height as u32).ok()
}

/// `width` is in points. `text` is for screen readers; an empty one means that the
/// logo only decorates.
pub fn show(ui: &mut Ui, width: f32, text: &str) {
    let needed = width * ui.pixels_per_point();
    let (_, file) = FILES
        .into_iter()
        .find(|(width, _)| *width as f32 >= needed)
        .unwrap_or(FILES[FILES.len() - 1]);
    let id = egui::Id::unique(("logo", file.len()));
    let known = ui.data(|data| data.get_temp::<TextureHandle>(id));
    let texture = known.or_else(|| {
        let (width, height, pixels) = decode(file).ok()?;
        let image = ColorImage::from_rgba_unmultiplied([width, height], &pixels);
        let texture = ui.ctx().load_texture("logo", image, TextureOptions::LINEAR);
        ui.data_mut(|data| data.insert_temp(id, texture.clone()));
        Some(texture)
    });
    let Some(texture) = texture else {
        return;
    };
    let sized = SizedTexture::new(texture.id(), Vec2::splat(width));
    ui.add(Image::from_texture(sized).alt_text(text));
}

#[test]
fn files_are_logos() {
    for (size, file) in FILES {
        let (width, height, pixels) = decode(file).unwrap();
        assert_eq!((width, height, pixels.len()), (size, size, 4 * size * size));
        // The corner is transparent, the middle is not.
        assert_eq!(pixels[3], 0);
        assert_eq!(pixels[4 * (size / 2 * size + size / 2) + 3], 255);
    }
    assert!(icon().is_some());
}
