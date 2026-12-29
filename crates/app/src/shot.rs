//! Saves the screen of a machine as a picture for people.

use std::{
    env,
    fs::{self, File},
    io::{BufWriter, ErrorKind},
    path::{Path, PathBuf},
};

/// Where people keep their pictures. It need not exist.
pub fn folder() -> Option<PathBuf> {
    let home = env::home_dir().filter(|home| home.is_absolute())?;
    let own = if cfg!(target_os = "linux") {
        // It has another name in other languages.
        let settings = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let settings = settings.unwrap_or_else(|| home.join(".config"));
        let text = fs::read_to_string(settings.join("user-dirs.dirs")).ok();
        text.and_then(|text| find_pictures(&text, &home))
    } else {
        None
    };
    Some(own.unwrap_or_else(|| home.join("Pictures")))
}

/// In the file of the desktops for Linux
fn find_pictures(text: &str, home: &Path) -> Option<PathBuf> {
    let mut lines = text.lines().map(str::trim);
    let value = lines.find_map(|line| line.strip_prefix("XDG_PICTURES_DIR="))?;
    let value = value.trim_matches('"');
    let path = match value.strip_prefix("$HOME/") {
        Some(rest) => home.join(rest),
        None => value.into(),
    };
    path.is_absolute().then_some(path)
}

/// A name of a machine as a part of a file name on every system
fn safe(name: &str) -> String {
    let change = |one: char| {
        let is_special = "/\\:*?\"<>|".contains(one) || one.is_control();
        if is_special { '-' } else { one }
    };
    let name: String = name.chars().map(change).take(80).collect();
    let name = name.trim_matches(['.', ' ']);
    if name.is_empty() { "vBlub" } else { name }.into()
}

/// Width, height, and red, green and blue of each pixel
fn read_ppm(data: &[u8]) -> Option<(u32, u32, &[u8])> {
    let mut rest = data.strip_prefix(b"P6")?;
    let mut number = || {
        rest = rest.trim_ascii_start();
        let end = rest.iter().position(|one| !one.is_ascii_digit())?;
        let (digits, others) = rest.split_at(end);
        rest = others;
        str::from_utf8(digits).ok()?.parse::<u32>().ok()
    };
    let [width, height, most] = [number()?, number()?, number()?];
    let pixels = rest.get(1..)?;
    let bytes = u64::from(width) * u64::from(height) * 3;
    (most == 255 && bytes > 0 && pixels.len() as u64 == bytes).then_some((width, height, pixels))
}

/// Turns the picture in the file `raw`, which has the format PPM, into a PNG in
/// `folder`. Never replaces a file. Returns where it is.
pub fn save(folder: &Path, name: &str, time: &str, raw: &Path) -> Result<PathBuf, String> {
    let problem = |error: String| format!("cannot save the picture: {error}");
    let data = fs::read(raw).map_err(|error| problem(error.to_string()))?;
    let (width, height, pixels) =
        read_ppm(&data).ok_or_else(|| problem("the machine sent a damaged one".into()))?;
    fs::create_dir_all(folder).map_err(|error| problem(error.to_string()))?;
    let name = format!("{} {time}", safe(name));
    for number in 1.. {
        let suffix = if number == 1 {
            String::new()
        } else {
            format!(" {number}")
        };
        let path = folder.join(format!("{name}{suffix}.png"));
        let file = match File::create_new(&path) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            file => file.map_err(|error| problem(error.to_string()))?,
        };
        let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let written = encoder.write_header().and_then(|mut writer| {
            writer.write_image_data(pixels)?;
            writer.finish()
        });
        if let Err(error) = written {
            _ = fs::remove_file(&path);
            return Err(problem(error.to_string()));
        }
        return Ok(path);
    }
    unreachable!("there are always more numbers")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_saved_and_never_replaced() {
        let place = env::temp_dir().join(format!("vblub-shot-{}", std::process::id()));
        // It is made for the first picture.
        let folder = place.join("Pictures");
        fs::create_dir_all(&place).unwrap();
        let raw = place.join("raw");
        let write = |data: &[u8]| fs::write(&raw, data).unwrap();
        write(b"P6\n2 1\n255\n\x01\x02\x03\n\x05\x06");
        let save = |name| save(&folder, name, "2026-12-26 14.32.05", &raw);
        let first = save("Mac OS 9/1").unwrap();
        assert_eq!(first, folder.join("Mac OS 9-1 2026-12-26 14.32.05.png"));
        let second = save("Mac OS 9/1").unwrap();
        assert_eq!(second, folder.join("Mac OS 9-1 2026-12-26 14.32.05 2.png"));
        let file = std::io::BufReader::new(File::open(&second).unwrap());
        let mut reader = png::Decoder::new(file).read_info().unwrap();
        let mut pixels = [0; 6];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        // A line end can also be a colour.
        assert_eq!(pixels, [1, 2, 3, 10, 5, 6]);

        for damaged in [&b"P6 9 9 255 "[..], b"P6 0 0 255 ", b"P5", b""] {
            write(damaged);
            assert!(save("One").is_err());
        }
        // Nothing else is left.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
        fs::remove_dir_all(&place).unwrap();
    }

    #[test]
    fn folder_for_pictures_can_have_another_name() {
        let home = env::temp_dir();
        let find = |text| find_pictures(text, &home);
        let text = "# Comment\nXDG_MUSIC_DIR=\"$HOME/Musik\"\nXDG_PICTURES_DIR=\"$HOME/Bilder\"\n";
        assert_eq!(find(text), Some(home.join("Bilder")));
        assert_eq!(find("XDG_PICTURES_DIR=\"Bilder\""), None);
        assert_eq!(find(""), None);
        assert_eq!(safe("../a:b"), "-a-b");
        assert_eq!(safe(" .. "), "vBlub");
    }
}
