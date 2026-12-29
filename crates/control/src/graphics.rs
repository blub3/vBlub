//! What a machine with a Radeon says if it finds no graphics card on this computer.
//!
//! It sends these texts in an [`Event::Error`](crate::Event::Error). The window knows them
//! again and keeps them on the page of the machine, because games stay slow until it ends.

/// Vulkan has only a driver that draws with the processor.
pub const SLOW: &str = "Games and other 3D pictures are slow, because vBlub finds no graphics \
     card and the processor of this computer draws them. If the driver of the card was just \
     updated, restart this computer.";

/// Vulkan has nothing that could draw, or is not there.
pub const MISSING: &str = "Games and other 3D pictures are missing, because vBlub finds no \
     graphics card or no driver for it. If the driver of the card was just updated, restart \
     this computer.";

/// How the message begins if Vulkan finds a card, but fails with it. The reason follows.
pub const BROKEN: &str = "the Radeon draws no 3D pictures: ";

/// Which of [`SLOW`] and [`MISSING`] it is, if any
pub fn known(message: &str) -> Option<&'static str> {
    [SLOW, MISSING].into_iter().find(|text| *text == message)
}
