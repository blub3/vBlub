//! What the pages say about real disks, where it depends on the system of this computer.

use vblub_manager::{ACCEPT_ADVICE, real_disk_advice};

const IS_LINUX: bool = cfg!(target_os = "linux");

/// In the middle of a sentence
pub const COMPUTER: &str = if IS_LINUX {
    "this computer"
} else {
    "this Mac"
};

/// At the start of one
pub const THIS_COMPUTER: &str = if IS_LINUX {
    "This computer"
} else {
    "This Mac"
};

/// vBlub does it before the start. On Linux, "eject" would be more than that: the disk
/// would be gone until somebody plugs it in again.
pub const EJECT: &str = if IS_LINUX { "unmount" } else { "eject" };

pub const EJECT_AND_START: &str = if IS_LINUX {
    "Unmount and start"
} else {
    "Eject from this Mac and start"
};

/// For a machine that stands still, because this computer mounted the disk when it came
/// back. On Linux, the desktop is usually faster than vBlub. On macOS, vBlub keeps the
/// system from that, so the way through the Finder is enough.
pub const EJECT_AND_GO_ON: Option<&str> = if IS_LINUX {
    Some("Unmount and go on")
} else {
    None
};

pub const EJECTING: &str = if IS_LINUX { "Unmounting" } else { "Ejecting" };

/// What somebody does while the machine stands still
pub const EJECT_BY_HAND: &str = if IS_LINUX {
    "Unmount the disk here or in the file manager, but leave it plugged in"
} else {
    "Eject the disk in the Finder but leave it plugged in"
};

/// How far to trust it
pub const TRIED: &str = if IS_LINUX {
    "This is new. It was tried with one USB stick so far, and with no hard disk."
} else {
    "Nobody has tried this with a real disk yet, only with images of disks."
};

/// It follows on "Each start needs this disk, and".
pub const ASKS: &str = if IS_LINUX {
    "Linux can ask for the password of an administrator"
} else {
    "macOS asks for the password of an administrator"
};

pub const MAY_ASK: &str = if IS_LINUX {
    "Linux may ask for the password of an administrator"
} else {
    "macOS may ask for the password of an administrator"
};

/// What happens after the machine is off. Linux only mounts disks that were just plugged
/// in, and vBlub does not do it, because that writes to most disks.
pub const AFTERWARDS: &str = if IS_LINUX {
    " When the machine is off, the disk is not back in the file manager by itself: click on it \
     there."
} else {
    ""
};

/// Puts what helps in this window in the place of what helps on the command line.
pub fn for_window(text: &str) -> String {
    let unmount = format!(
        "with \"{EJECT_AND_START}\", which this window offers when you start the machine here"
    );
    text.replace(real_disk_advice::UNMOUNT, &unmount)
        .replace(
            real_disk_advice::WHY_NOT,
            "\"Choose disk…\" in its settings shows those that it may get",
        )
        .replace(
            real_disk_advice::WITHOUT,
            "press \"Do not use this disk\" in its settings, and save them",
        )
        .replace(
            real_disk_advice::DISCARD,
            "only \"Discard saved state\" helps",
        )
        .replace(
            ACCEPT_ADVICE,
            "The page of the machine asks whether it gets these things",
        )
}

/// Whether vBlub can stop waiting for the password. On macOS, only the person can end
/// the question.
pub const CAN_GIVE_UP: bool = IS_LINUX;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_names_no_commands() {
        use real_disk_advice::{DISCARD, UNMOUNT, WHY_NOT, WITHOUT};
        for advice in [WHY_NOT, UNMOUNT, WITHOUT, DISCARD, ACCEPT_ADVICE] {
            assert!(advice.contains("vblub-manager"));
            let text = for_window(&format!("Before, {advice}. After"));
            assert!(
                !text.contains("vblub-manager") && !text.contains('`'),
                "{text}"
            );
            assert!(text.starts_with("Before, ") && text.ends_with(". After"));
        }
        assert_eq!(for_window("Something else"), "Something else");
    }
}
