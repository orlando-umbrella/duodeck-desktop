//! What each built-in does, in one plain sentence for the phone's action picker (`description` in `engine.info`). The
//! sentences are in `descriptions.txt`, one line each: the built-in's id, a space, the sentence. A new built-in needs a
//! line there; the test fails without one, and for a line that names no built-in.

const DESCRIPTIONS: &str = include_str!("descriptions.txt");

/// The sentence for built-in `id` (the part after `com.duodeck.computer.`), or "" for an unknown one.
pub fn describe(id: &str) -> &'static str {
    DESCRIPTIONS
        .lines()
        .find_map(|line| line.strip_prefix(id)?.strip_prefix(' '))
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_has_one_short_sentence_and_none_is_left_over() {
        for b in super::super::all() {
            let d = describe(b.id);
            assert!(!d.is_empty(), "{} has no description", b.id);
            assert!(d.len() <= 90 && d.ends_with('.'), "{}: {d}", b.id);
        }
        for line in DESCRIPTIONS.lines() {
            let id = line.split(' ').next().unwrap();
            assert!(super::super::get(id).is_some(), "{id} is not a built-in");
        }
        assert_eq!(DESCRIPTIONS.lines().count(), super::super::all().count());
    }
}
