//! Shared braille activity spinner used by busy rows and footers.

/// The ten-frame braille cycle every busy component animates with.
pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// The spinner glyph for any frame counter, wrapping around the cycle.
#[must_use]
pub const fn spinner_glyph(frame: usize) -> &'static str {
    SPINNER_FRAMES[frame % SPINNER_FRAMES.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_cycles_through_the_braille_frames() {
        assert_eq!(spinner_glyph(0), "⠋");
        assert_eq!(spinner_glyph(1), "⠙");
        assert_eq!(spinner_glyph(10), "⠋");
        assert_eq!(spinner_glyph(23), "⠸");
    }
}
