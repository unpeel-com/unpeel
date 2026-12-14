use base64::Engine as _;

/// OSC 52 sequence that asks the terminal to place `text` on the system
/// clipboard. Terminals that do not support OSC 52 ignore it.
#[must_use]
pub fn clipboard_sequence(text: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{encoded}\x07")
}

#[cfg(test)]
mod tests {
    #[test]
    fn clipboard_sequence_is_osc_52_base64() {
        assert_eq!(super::clipboard_sequence("hi"), "\x1b]52;c;aGk=\x07");
    }
}
