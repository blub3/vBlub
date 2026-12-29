//! Hard disks in layers: an image that is linked to another one, which is only
//! read.
//!
//! The name of the other one stands in the image, where a guest or somebody else
//! may have written the name of any file. So only files from the command line
//! are opened, and the names have to agree with them.

use crate::open_image;
use std::{
    ffi::OsStr,
    io::{Error, Result},
    path::Path,
};
use vblub_disk::{Access, Base, BaseFormat, Opened, Qcow2, Raw};

/// Puts an image on top of `bases`, of which the lowest is the first.
pub fn link(image: Opened, bases: &[String]) -> Result<Qcow2> {
    let Some((path, below)) = bases.split_last() else {
        return Ok(image.without_base()?);
    };
    let base = image.base().ok_or(vblub_disk::Error::BaseUnexpected)?;
    if Path::new(path).file_name() != Some(OsStr::new(&base.name)) {
        let name = &base.name;
        return Err(Error::other(format!(
            "it is linked to {name:?}, not to {path}"
        )));
    }
    let base = open(path, &base.format, below)?;
    Ok(image.with_base(base)?)
}

fn open(path: &str, format: &BaseFormat, below: &[String]) -> Result<Box<dyn Base>> {
    let wrong = |error: Error| Error::new(error.kind(), format!("{path}: {error}"));
    // Several machines can read it at the same time.
    let file = open_image(path, false).map_err(Error::other)?;
    match format {
        BaseFormat::Qcow2 => {
            let image = Qcow2::open(file, Access::Read).map_err(|error| wrong(error.into()))?;
            Ok(Box::new(link(image, below).map_err(wrong)?))
        }
        BaseFormat::Raw if below.is_empty() => {
            let image = Raw::open(file, Access::Read).map_err(|error| wrong(error.into()))?;
            Ok(Box::new(image))
        }
        BaseFormat::Raw => Err(wrong(vblub_disk::Error::BaseUnexpected.into())),
        BaseFormat::Other(_) | BaseFormat::Missing => {
            Err(wrong(Error::other("the format of this base is not known")))
        }
    }
}
