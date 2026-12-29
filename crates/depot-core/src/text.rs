//! Sanitization for untrusted text supplied by external processes over D-Bus.

/// Makes text from another process safe to display in UI dialogs and config
/// comments: collapses to one line, strips control and bidi/zero-width
/// formatting characters, and truncates to at most `max` Unicode scalar values.
pub fn clean(text: &str, max: usize) -> String {
    let hidden = |c: &char| {
        matches!(
            c,
            '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
        )
    };
    let spaced: String = text
        .chars()
        .filter(|c| !hidden(c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_strips_control_and_bidi_chars_and_truncates() {
        assert_eq!(
            clean("Run\n\n\n\nPassword:\u{202e}x\u{0}", 99),
            "Run Password:x"
        );
        assert_eq!(clean("abcdef", 3), "abc...");
        assert_eq!(clean("\u{e9}\u{e9}", 2), "\u{e9}\u{e9}");
        assert_eq!(clean("\u{2066}hidden\u{2069}\t\r\nok", 40), "hidden ok");
    }
}
