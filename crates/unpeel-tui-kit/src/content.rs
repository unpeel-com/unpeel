//! Read-only styled document content (diffs, file previews).
//!
//! `Content` deliberately stops short of an editor: the caller owns immutable
//! styled lines, the widget owns scrolling, and the only interaction is an
//! optional highlighted line range.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Widget, Wrap};

use crate::{ColorScheme, KitTheme, VerticalScrollbar};

/// Platform-appropriate typeface intent; this is not a free-form font API.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentFont {
    #[default]
    Body,
    Monospace,
}

/// Closed foreground vocabulary for styled runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentTone {
    #[default]
    Default,
    Muted,
    Accent,
    Info,
    Success,
    Warning,
    Danger,
}

/// Text weight for a content run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentEmphasis {
    #[default]
    Regular,
    Strong,
}

/// Whole-line role used for diff backgrounds and document section hierarchy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentLineTone {
    #[default]
    Default,
    Muted,
    Header,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ContentRun {
    pub text: String,
    pub tone: ContentTone,
    pub emphasis: ContentEmphasis,
}

impl ContentRun {
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            tone: ContentTone::Default,
            emphasis: ContentEmphasis::Regular,
        }
    }

    #[must_use]
    pub const fn tone(mut self, tone: ContentTone) -> Self {
        self.tone = tone;
        self
    }

    #[must_use]
    pub const fn emphasis(mut self, emphasis: ContentEmphasis) -> Self {
        self.emphasis = emphasis;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ContentLine {
    pub id: String,
    pub runs: Vec<ContentRun>,
    pub tone: ContentLineTone,
}

impl ContentLine {
    #[must_use]
    pub fn new(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            runs: vec![ContentRun::new(text)],
            tone: ContentLineTone::Default,
        }
    }

    #[must_use]
    pub fn styled(id: impl Into<String>, runs: Vec<ContentRun>) -> Self {
        Self {
            id: id.into(),
            runs,
            tone: ContentLineTone::Default,
        }
    }

    #[must_use]
    pub const fn tone(mut self, tone: ContentLineTone) -> Self {
        self.tone = tone;
        self
    }

    #[must_use]
    pub fn text(&self) -> String {
        self.runs.iter().map(|run| run.text.as_str()).collect()
    }
}

/// Inclusive keyed range. Keying by line id keeps selection stable when lines
/// are inserted before it and avoids cross-language integer-width ambiguity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ContentSelection {
    pub anchor_id: String,
    pub head_id: String,
}

impl ContentSelection {
    #[must_use]
    pub fn new(anchor_id: impl Into<String>, head_id: impl Into<String>) -> Self {
        Self {
            anchor_id: anchor_id.into(),
            head_id: head_id.into(),
        }
    }
}

/// Scrollable, selectable, read-only styled document content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub id: String,
    pub label: String,
    pub lines: Vec<ContentLine>,
    pub wrap: bool,
    pub font: ContentFont,
    pub empty_message: String,
    pub selection: Option<ContentSelection>,
}

impl Content {
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, lines: Vec<ContentLine>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            lines,
            wrap: true,
            font: ContentFont::Body,
            empty_message: String::new(),
            selection: None,
        }
    }

    #[must_use]
    pub const fn wrap(mut self, wrap: bool) -> Self {
        self.wrap = wrap;
        self
    }

    #[must_use]
    pub const fn font(mut self, font: ContentFont) -> Self {
        self.font = font;
        self
    }

    #[must_use]
    pub fn empty_message(mut self, message: impl Into<String>) -> Self {
        self.empty_message = message.into();
        self
    }

    #[must_use]
    pub fn widget<'a>(&'a self, state: &'a mut ContentState) -> ContentWidget<'a> {
        ContentWidget {
            content: self,
            state,
            theme: ContentTheme::default(),
        }
    }
}

/// Scroll state kept between frames.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentState {
    vertical_offset: u16,
    horizontal_offset: u16,
    viewport_rows: u16,
}

impl ContentState {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            vertical_offset: 0,
            horizontal_offset: 0,
            viewport_rows: 0,
        }
    }

    pub fn scroll_vertical(&mut self, delta: i32, line_count: usize) {
        let maximum = line_count.saturating_sub(usize::from(self.viewport_rows));
        self.vertical_offset = usize::from(self.vertical_offset)
            .saturating_add_signed(delta as isize)
            .min(maximum)
            .try_into()
            .unwrap_or(u16::MAX);
    }

    pub fn scroll_horizontal(&mut self, delta: i32) {
        self.horizontal_offset = usize::from(self.horizontal_offset)
            .saturating_add_signed(delta as isize)
            .try_into()
            .unwrap_or(u16::MAX);
    }

    /// Sets both scroll offsets. The next render clamps them against the
    /// current document and viewport.
    pub const fn set_offsets(&mut self, vertical: u16, horizontal: u16) {
        self.vertical_offset = vertical;
        self.horizontal_offset = horizontal;
    }

    #[must_use]
    pub const fn vertical_offset(&self) -> u16 {
        self.vertical_offset
    }

    #[must_use]
    pub const fn horizontal_offset(&self) -> u16 {
        self.horizontal_offset
    }

    #[must_use]
    pub const fn viewport_rows(&self) -> u16 {
        self.viewport_rows
    }

    #[must_use]
    pub fn max_vertical_offset(&self, line_count: usize) -> u16 {
        line_count
            .saturating_sub(usize::from(self.viewport_rows))
            .try_into()
            .unwrap_or(u16::MAX)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentTheme {
    pub default: Style,
    pub muted: Style,
    pub accent: Style,
    pub info: Style,
    pub success: Style,
    pub warning: Style,
    pub danger: Style,
    pub header: Style,
    pub added_line: Style,
    pub removed_line: Style,
    pub selected_line: Style,
    pub scrollbar_track: Style,
    pub scrollbar_thumb: Style,
}

impl ContentTheme {
    #[must_use]
    pub const fn for_theme(theme: KitTheme) -> Self {
        let (info, success, warning, added, removed) = match theme.scheme {
            ColorScheme::Dark => (
                Color::LightBlue,
                Color::LightGreen,
                Color::LightYellow,
                Color::Rgb(20, 54, 37),
                Color::Rgb(70, 28, 34),
            ),
            ColorScheme::Light => (
                Color::Blue,
                Color::Green,
                Color::Yellow,
                Color::Rgb(222, 247, 230),
                Color::Rgb(255, 226, 229),
            ),
        };
        Self {
            default: Style::new().fg(theme.text),
            muted: Style::new().fg(theme.muted),
            accent: Style::new().fg(theme.accent),
            info: Style::new().fg(info),
            success: Style::new().fg(success),
            warning: Style::new().fg(warning),
            danger: Style::new().fg(theme.danger),
            header: Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
            added_line: Style::new().bg(added),
            removed_line: Style::new().bg(removed),
            selected_line: theme.selected_row,
            scrollbar_track: theme.scrollbar_track,
            scrollbar_thumb: theme.scrollbar_thumb,
        }
    }

    fn run(self, run: &ContentRun) -> Style {
        let style = match run.tone {
            ContentTone::Default => self.default,
            ContentTone::Muted => self.muted,
            ContentTone::Accent => self.accent,
            ContentTone::Info => self.info,
            ContentTone::Success => self.success,
            ContentTone::Warning => self.warning,
            ContentTone::Danger => self.danger,
        };
        match run.emphasis {
            ContentEmphasis::Regular => style,
            ContentEmphasis::Strong => style.add_modifier(Modifier::BOLD),
        }
    }
}

impl Default for ContentTheme {
    fn default() -> Self {
        Self::for_theme(KitTheme::dark())
    }
}

pub struct ContentWidget<'a> {
    content: &'a Content,
    state: &'a mut ContentState,
    theme: ContentTheme,
}

impl ContentWidget<'_> {
    #[must_use]
    pub const fn theme(mut self, theme: ContentTheme) -> Self {
        self.theme = theme;
        self
    }
}

impl Widget for ContentWidget<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        self.state.viewport_rows = area.height;
        if area.is_empty() {
            return;
        }
        let maximum = self
            .content
            .lines
            .len()
            .saturating_sub(usize::from(area.height));
        self.state.vertical_offset = usize::from(self.state.vertical_offset)
            .min(maximum)
            .try_into()
            .unwrap_or(u16::MAX);
        let overflow = self.content.lines.len() > usize::from(area.height) && area.width > 1;
        let text_area = Rect {
            width: area.width.saturating_sub(u16::from(overflow)),
            ..area
        };
        let selection_range = self.content.selection.as_ref().and_then(|selection| {
            let anchor = self
                .content
                .lines
                .iter()
                .position(|line| line.id == selection.anchor_id)?;
            let head = self
                .content
                .lines
                .iter()
                .position(|line| line.id == selection.head_id)?;
            Some((anchor.min(head), anchor.max(head)))
        });
        let lines = if self.content.lines.is_empty() {
            vec![Line::styled(
                self.content.empty_message.as_str(),
                self.theme.muted,
            )]
        } else {
            self.content
                .lines
                .iter()
                .enumerate()
                .map(|(index, line)| {
                    let mut style = match line.tone {
                        ContentLineTone::Default => Style::new(),
                        ContentLineTone::Muted => self.theme.muted,
                        ContentLineTone::Header => self.theme.header,
                        ContentLineTone::Added => self.theme.added_line,
                        ContentLineTone::Removed => self.theme.removed_line,
                    };
                    if selection_range.is_some_and(|(start, end)| index >= start && index <= end) {
                        style = style.patch(self.theme.selected_line);
                    }
                    Line::from(
                        line.runs
                            .iter()
                            .map(|run| Span::styled(run.text.clone(), self.theme.run(run)))
                            .collect::<Vec<_>>(),
                    )
                    .style(style)
                })
                .collect()
        };
        // Paragraph applies each Line's style only to its text cells. Paint
        // the visible row backgrounds first so diff/selection tints also
        // cover empty space, including lines scrolled past their last glyph.
        if !self.content.wrap {
            for (row, line) in lines
                .iter()
                .skip(usize::from(self.state.vertical_offset))
                .take(usize::from(text_area.height))
                .enumerate()
            {
                if let Some(background) = line.style.bg {
                    buffer.set_style(
                        Rect::new(text_area.x, text_area.y + row as u16, text_area.width, 1),
                        Style::new().bg(background),
                    );
                }
            }
        }
        let mut paragraph = Paragraph::new(Text::from(lines)).scroll((
            self.state.vertical_offset,
            if self.content.wrap {
                0
            } else {
                self.state.horizontal_offset
            },
        ));
        if self.content.wrap {
            paragraph = paragraph.wrap(Wrap { trim: false });
        }
        paragraph.render(text_area, buffer);
        if overflow {
            VerticalScrollbar::new(
                self.content.lines.len(),
                usize::from(area.height),
                usize::from(self.state.vertical_offset),
            )
            .track_style(self.theme.scrollbar_track)
            .thumb_style(self.theme.scrollbar_thumb)
            .render(
                Rect::new(area.right().saturating_sub(1), area.y, 1, area.height),
                buffer,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_renders_styled_selection_and_scrollbar() {
        let content = Content::new(
            "patch",
            "Patch",
            vec![
                ContentLine::new("l0", "@@ header").tone(ContentLineTone::Header),
                ContentLine::new("l1", "+added").tone(ContentLineTone::Added),
                ContentLine::new("l2", "-removed").tone(ContentLineTone::Removed),
            ],
        )
        .wrap(false)
        .font(ContentFont::Monospace);
        let mut content = content;
        content.selection = Some(ContentSelection::new("l1", "l2"));
        let mut state = ContentState::new();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 2));
        content.widget(&mut state).render(buffer.area, &mut buffer);
        assert_eq!(buffer[(0, 0)].symbol(), "@");
        assert_ne!(buffer[(0, 1)].bg, Color::Reset);
        assert_ne!(buffer[(19, 0)].symbol(), " ");

        let theme = ContentTheme::default();
        for selection in [None, content.selection.clone()] {
            let mut content = content.clone();
            content.selection = selection;
            for horizontal_offset in [0, 30] {
                state.set_offsets(1, horizontal_offset);
                let mut buffer = Buffer::empty(Rect::new(3, 4, 20, 2));
                content.widget(&mut state).render(buffer.area, &mut buffer);
                for (row, tint) in [(4, theme.added_line), (5, theme.removed_line)] {
                    let background = if content.selection.is_some() {
                        theme.selected_line.bg
                    } else {
                        tint.bg
                    }
                    .unwrap();
                    assert!(
                        (3..22).all(|x| buffer[(x, row)].bg == background),
                        "diff and selection backgrounds must reach the scrollbar, even after horizontal scrolling"
                    );
                }
            }
        }
    }
}
