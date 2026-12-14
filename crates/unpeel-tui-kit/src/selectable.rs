//! Full-width painter for selectable rows.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::SELECTABLE_LEFT_PADDING;

/// Paints a full-width selected/hovered row and returns its content rectangle.
///
/// Rows richer than [`crate::ListItem`] can share the same visual language
/// without copying color or inset constants. Pass `selected ||
/// hovered` as `active`; inactive rows remain transparent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectableRow {
    active: bool,
    active_style: Style,
    inactive_style: Style,
    left_padding: u16,
    right_padding: u16,
}

impl SelectableRow {
    /// Uses an explicit active style.
    #[must_use]
    pub const fn new(active: bool, active_style: Style) -> Self {
        Self {
            active,
            active_style,
            inactive_style: Style::new(),
            left_padding: SELECTABLE_LEFT_PADDING,
            right_padding: 1,
        }
    }

    #[must_use]
    pub const fn inactive_style(mut self, style: Style) -> Self {
        self.inactive_style = style;
        self
    }

    /// Overrides the standard two-cell inset for a compatibility surface.
    /// New List rows should keep the default; Explorer uses its existing
    /// theme value while sharing this exact painter.
    #[must_use]
    pub const fn left_padding(mut self, columns: u16) -> Self {
        self.left_padding = columns;
        self
    }

    #[must_use]
    pub const fn right_padding(mut self, columns: u16) -> Self {
        self.right_padding = columns;
        self
    }

    /// Paints the complete row before returning the two-cell-inset content.
    pub fn paint(self, area: Rect, buffer: &mut Buffer) -> Rect {
        if area.is_empty() {
            return area;
        }
        buffer.set_style(
            area,
            if self.active {
                self.active_style
            } else {
                self.inactive_style
            },
        );
        let left = self.left_padding.min(area.width);
        let remaining = area.width.saturating_sub(left);
        let right = self.right_padding.min(remaining);
        Rect::new(
            area.x.saturating_add(left),
            area.y,
            remaining.saturating_sub(right),
            area.height,
        )
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;

    use super::*;

    #[test]
    fn active_rows_paint_full_width_and_return_the_inset_content() {
        let area = Rect::new(0, 0, 10, 1);
        let mut buffer = Buffer::empty(area);
        let content =
            SelectableRow::new(true, Style::new().bg(Color::Blue)).paint(area, &mut buffer);
        assert_eq!(
            content,
            Rect::new(
                SELECTABLE_LEFT_PADDING,
                0,
                10 - SELECTABLE_LEFT_PADDING - 1,
                1
            )
        );
        assert!((0..10).all(|x| buffer[(x, 0)].bg == Color::Blue));

        let mut buffer = Buffer::empty(area);
        SelectableRow::new(false, Style::new().bg(Color::Blue)).paint(area, &mut buffer);
        assert!((0..10).all(|x| buffer[(x, 0)].bg == Color::Reset));
    }
}
