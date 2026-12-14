use ratatui::style::{Color, Style};

/// Standard content inset for full-width selectable rows.
pub const SELECTABLE_LEFT_PADDING: u16 = 2;

/// Terminal color scheme used to choose a kit palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorScheme {
    #[default]
    Dark,
    Light,
}

impl ColorScheme {
    /// Detects a scheme from the common `COLORFGBG` terminal hint, falling
    /// back to dark when the terminal does not say.
    #[must_use]
    pub fn detect() -> Self {
        std::env::var("COLORFGBG")
            .ok()
            .as_deref()
            .and_then(parse_colorfgbg)
            .unwrap_or_default()
    }
}

/// Small shared palette for the terminal tools.
///
/// Backgrounds remain transparent except for selected rows. This keeps tools
/// native to the surrounding terminal while ensuring selection contrast in
/// both dark and light terminals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KitTheme {
    pub scheme: ColorScheme,
    pub text: Color,
    pub muted: Color,
    pub subtle: Color,
    pub accent: Color,
    pub surface: Color,
    pub danger: Color,
    pub selected_row: Style,
    /// Pointer hover on a selectable row: lighter than the selection so the
    /// two never read as the same state.
    pub hovered_row: Style,
    pub scrollbar_track: Style,
    pub scrollbar_thumb: Style,
}

impl KitTheme {
    #[must_use]
    pub const fn dark() -> Self {
        Self {
            scheme: ColorScheme::Dark,
            text: Color::White,
            muted: Color::Gray,
            subtle: Color::DarkGray,
            accent: Color::LightBlue,
            surface: Color::Rgb(39, 39, 42),
            danger: Color::LightRed,
            selected_row: Style::new().fg(Color::White).bg(Color::Rgb(63, 63, 70)),
            hovered_row: Style::new().fg(Color::White).bg(Color::Rgb(46, 46, 52)),
            scrollbar_track: Style::new().fg(Color::Rgb(65, 65, 65)),
            scrollbar_thumb: Style::new().fg(Color::Rgb(145, 145, 145)),
        }
    }

    #[must_use]
    pub const fn light() -> Self {
        Self {
            scheme: ColorScheme::Light,
            text: Color::Black,
            muted: Color::DarkGray,
            subtle: Color::Gray,
            accent: Color::Blue,
            surface: Color::Rgb(238, 238, 240),
            danger: Color::Red,
            selected_row: Style::new().fg(Color::Black).bg(Color::Rgb(216, 216, 220)),
            hovered_row: Style::new().fg(Color::Black).bg(Color::Rgb(236, 236, 240)),
            scrollbar_track: Style::new().fg(Color::Rgb(200, 200, 200)),
            scrollbar_thumb: Style::new().fg(Color::Rgb(100, 100, 100)),
        }
    }

    #[must_use]
    pub const fn for_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Dark => Self::dark(),
            ColorScheme::Light => Self::light(),
        }
    }

    #[must_use]
    pub fn detected() -> Self {
        Self::for_scheme(ColorScheme::detect())
    }
}

impl Default for KitTheme {
    fn default() -> Self {
        Self::dark()
    }
}

fn parse_colorfgbg(value: &str) -> Option<ColorScheme> {
    let background = value
        .split([';', ':'])
        .next_back()?
        .trim()
        .parse::<u8>()
        .ok()?;
    Some(if matches!(background, 0..=6 | 8) {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_colorfgbg_values_map_to_expected_scheme() {
        assert_eq!(parse_colorfgbg("15;0"), Some(ColorScheme::Dark));
        assert_eq!(parse_colorfgbg("0;15"), Some(ColorScheme::Light));
        assert_eq!(parse_colorfgbg("0:7"), Some(ColorScheme::Light));
        assert_eq!(parse_colorfgbg("unknown"), None);
    }

    #[test]
    fn selected_rows_have_contrasting_full_palette_defaults() {
        assert_eq!(KitTheme::dark().selected_row.fg, Some(Color::White));
        assert_eq!(KitTheme::light().selected_row.fg, Some(Color::Black));
        assert_ne!(
            KitTheme::dark().selected_row.bg,
            KitTheme::light().selected_row.bg
        );
    }

    #[test]
    fn explorers_use_neutral_folders_and_muted_files_with_any_accent() {
        for mut palette in [KitTheme::dark(), KitTheme::light()] {
            palette.accent = Color::Rgb(177, 102, 232);
            let explorer = crate::ExplorerTheme::for_theme(palette);
            let tree = crate::TreeTheme::for_theme(palette);
            for (directory, parent, file, symlink) in [
                (
                    explorer.directory,
                    explorer.parent,
                    explorer.item,
                    explorer.symlink,
                ),
                (tree.directory, tree.parent, tree.item, tree.symlink),
            ] {
                assert_eq!(directory.fg, Some(palette.text));
                assert_eq!(parent.fg, Some(palette.text));
                assert_eq!(file.fg, Some(palette.muted));
                assert_eq!(symlink.fg, None, "links inherit their target kind's color");
            }
        }
    }
}
