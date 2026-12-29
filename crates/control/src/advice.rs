//! What a machine says after a problem if its sandbox can be the reason.
//!
//! Only the machine knows that, but not how people switch the sandbox off: each program has
//! its own way. So the machine ends its message with [`may_be_sandbox`], and whoever shows
//! the message puts its own way there with [`name_way`]. A program that does not know this
//! still shows a whole sentence.

const WHEN: &str = ". If this began with an update of your system, try it";
const WITHOUT: &str = " without the sandbox";

pub fn may_be_sandbox(problem: &str) -> String {
    format!("{problem}{WHEN}{WITHOUT}")
}

/// `way` continues "try it", like "with --no-sandbox". Without one, the advice is left out.
/// Other messages stay as they are.
pub fn name_way(message: &str, way: Option<&str>) -> String {
    let problem = message
        .strip_suffix(WITHOUT)
        .and_then(|message| message.strip_suffix(WHEN));
    match (problem, way) {
        (Some(problem), Some(way)) => format!("{problem}{WHEN} {way}"),
        (Some(problem), None) => problem.into(),
        (None, _) => message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_program_names_its_own_way() {
        let message = may_be_sandbox("no sound");
        assert_eq!(
            message,
            "no sound. If this began with an update of your system, try it without the sandbox"
        );
        assert_eq!(
            name_way(&message, Some("with --this")),
            "no sound. If this began with an update of your system, try it with --this"
        );
        assert_eq!(name_way(&message, None), "no sound");
        for other in ["no sound", "it runs without the sandbox", ""] {
            assert_eq!(name_way(other, Some("with --this")), other);
            assert_eq!(name_way(other, None), other);
        }
    }
}
