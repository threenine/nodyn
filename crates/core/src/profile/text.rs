//! Cleans up text other people wrote, so it cannot break the layout or disguise itself.

use unicode_normalization::char::{canonical_combining_class, is_combining_mark};

/// The longest texts to show, in characters.
const NAME: usize = 100;
const NIP05: usize = 255;
const LONG: usize = 2000;

/// The most marks above, below or through one letter. More are drawn over the text around it.
const MAX_STACKED: usize = 2;
/// The most marks of any kind on one letter. Some scripts write vowels as marks beside the
/// letter: Burmese can need four.
const MAX_MARKS: usize = 5;

const ZERO_WIDTH_NON_JOINER: char = '\u{200c}';
const ZERO_WIDTH_JOINER: char = '\u{200d}';
const BLACK_FLAG: char = '\u{1f3f4}';

/// A name, on one line. `None` if there is nothing to see.
pub(super) fn name(text: &str) -> Option<String> {
    clean(text, Lines::One, NAME)
}

/// A NIP-05 identifier, on one line. `None` if there is nothing to see.
pub(super) fn nip05(text: &str) -> Option<String> {
    clean(text, Lines::One, NIP05)
}

/// A description, with its line breaks. `None` if there is nothing to see.
pub(super) fn description(text: &str) -> Option<String> {
    clean(text, Lines::Many, LONG)
}

/// The text of a note, cleaned up for showing, with its line breaks. Empty if there is
/// nothing to see.
#[must_use]
pub fn note_text(content: &str) -> String {
    clean(content, Lines::Many, LONG).unwrap_or_default()
}

/// The whole text of a note, cleaned up in the same way but never shortened.
pub(crate) fn whole_text(content: &str) -> String {
    clean(content, Lines::Many, usize::MAX).unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lines {
    One,
    Many,
}

/// Removes what cannot be seen or changes the text around it, tidies the spaces, and shortens
/// it to `limit` characters, ending with "…" if that cut anything off.
fn clean(text: &str, lines: Lines, limit: usize) -> Option<String> {
    let mut cleaned = String::new();
    let mut length = 0;
    let mut visible = false;
    // Added only once something follows it, so none are left at the end.
    let mut gap = Gap::default();
    let mut marks: Vec<char> = Vec::new();
    // Whether tag characters here belong to a flag, such as the one for Wales.
    let mut in_flag = false;

    for c in text.chars() {
        // Includes line breaks. Windows ones are "\r\n", where only the "\n" counts as one.
        if c.is_whitespace() {
            gap.add(c, lines);
            marks.clear();
            in_flag = false;
            continue;
        }
        let is_tag = matches!(c, '\u{e0020}'..='\u{e007f}');
        if is_tag && !in_flag || !is_tag && is_removed(c) {
            continue;
        }
        if is_combining_mark(c) {
            if !fits(c, &marks) {
                continue;
            }
            marks.push(c);
        } else if !is_joiner(c) && !is_tag {
            // A joiner does not start a new letter, or it could be used to stack more marks.
            marks.clear();
        }
        if !is_joiner(c) {
            in_flag = is_tag || c == BLACK_FLAG;
        }

        let space = if cleaned.is_empty() { "" } else { gap.text() };
        gap = Gap::default();
        length += space.len() + 1;
        if length > limit {
            shorten(&mut cleaned, limit);
            break;
        }
        cleaned.push_str(space);
        cleaned.push(c);
        visible |= is_visible(c);
    }
    visible.then_some(cleaned)
}

/// The space and line breaks between two words.
#[derive(Default)]
struct Gap {
    breaks: usize,
    spaces: bool,
}

impl Gap {
    fn add(&mut self, c: char, lines: Lines) {
        self.spaces = true;
        if lines == Lines::Many && is_line_break(c) {
            self.breaks += 1;
        }
    }

    /// At most one blank line.
    fn text(&self) -> &'static str {
        match self.breaks {
            0 if self.spaces => " ",
            0 => "",
            1 => "\n",
            _ => "\n\n",
        }
    }
}

/// Makes room for "…" within `limit` characters, and adds it. `limit` is at least 1.
pub(crate) fn shorten(text: &mut String, limit: usize) {
    if let Some((end, _)) = text.char_indices().nth(limit - 1) {
        text.truncate(end);
    }
    let end = text
        .trim_end_matches(|c: char| c.is_whitespace() || is_joiner(c))
        .len();
    text.truncate(end);
    text.push('…');
}

fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\u{2028}' | '\u{2029}')
}

/// Needed by emoji such as families, and by Persian and many Indian scripts.
fn is_joiner(c: char) -> bool {
    matches!(c, ZERO_WIDTH_JOINER | ZERO_WIDTH_NON_JOINER)
}

/// Control characters, and invisible ones that change the direction of the text around them
/// or could hide a difference between two names.
fn is_removed(c: char) -> bool {
    c.is_control()
        || matches!(c,
            // Direction marks, embeddings, overrides and isolates.
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            // Invisible spaces, hyphens and operators.
            | '\u{00ad}' | '\u{034f}' | '\u{180e}' | '\u{200b}' | '\u{2060}'..='\u{2065}'
            | '\u{206a}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}'
            // Unused, apart from tags in flags and the variation selectors in some Japanese names.
            | '\u{e0000}'..='\u{e00ff}' | '\u{e01f0}'..='\u{e0fff}')
}

/// Whether a letter that has `marks` can take one more.
fn fits(mark: char, marks: &[char]) -> bool {
    let stacks = |c: &char| canonical_combining_class(*c) != 0;
    marks.len() < MAX_MARKS
        && !marks.contains(&mark)
        && (!stacks(&mark) || marks.iter().filter(|c| stacks(c)).count() < MAX_STACKED)
}

/// Whether `c` can be seen without anything beside it.
fn is_visible(c: char) -> bool {
    !is_combining_mark(c)
        && !is_joiner(c)
        // Letters and symbols that are drawn as an empty space.
        && !matches!(c, '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}')
}
