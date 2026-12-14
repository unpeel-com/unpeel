//! A flat, filterable file list and its Ratatui view.
//!
//! Filesystem ownership stays with the caller: `TreeItem::id` is an opaque
//! key, never a path.

use crossterm::event::MouseEvent;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use crate::{
    FooterAction, FooterActions, InputField, InputFieldTheme, KitTheme, ListPageBehavior,
    RowBoundaryBehavior, RowNavigationState, SELECTABLE_LEFT_PADDING, SelectableRow,
    TerminalPointerPhase, TerminalPointerState, VerticalScrollbar,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeItemKind {
    Parent,
    Directory,
    File,
}

/// One row of a [`Tree`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeItem {
    pub id: String,
    pub label: String,
    pub kind: TreeItemKind,
    /// Muted secondary text after the label (a file's first heading, a size).
    pub detail: Option<String>,
    pub hidden: bool,
    pub symlink: bool,
}

impl TreeItem {
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, kind: TreeItemKind) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind,
            detail: None,
            hidden: false,
            symlink: false,
        }
    }

    /// Muted secondary text shown after the label.
    #[must_use]
    pub fn detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail.filter(|detail| !detail.is_empty());
        self
    }

    #[must_use]
    pub fn parent(id: impl Into<String>) -> Self {
        Self::new(id, "..", TreeItemKind::Parent)
    }

    #[must_use]
    pub fn directory(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new(id, label, TreeItemKind::Directory)
    }

    #[must_use]
    pub fn file(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self::new(id, label, TreeItemKind::File)
    }

    #[must_use]
    pub const fn hidden(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        self
    }

    #[must_use]
    pub const fn symlink(mut self, symlink: bool) -> Self {
        self.symlink = symlink;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeFilter {
    pub id: String,
    pub label: String,
    pub value: String,
    pub placeholder: String,
}

impl TreeFilter {
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            value: value.into(),
            placeholder: String::new(),
        }
    }

    #[must_use]
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }
}

/// A flat file navigator: optional filter, location title, rows, footer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree {
    pub label: String,
    pub location: String,
    pub filter: Option<TreeFilter>,
    pub items: Vec<TreeItem>,
    pub selected_id: Option<String>,
    pub empty_message: Option<String>,
    pub footer: FooterActions,
}

impl Tree {
    #[must_use]
    pub fn new(
        label: impl Into<String>,
        location: impl Into<String>,
        items: impl IntoIterator<Item = TreeItem>,
    ) -> Self {
        Self {
            label: label.into(),
            location: location.into(),
            filter: None,
            items: items.into_iter().collect(),
            selected_id: None,
            empty_message: None,
            footer: FooterActions::default(),
        }
    }

    #[must_use]
    pub fn filter(mut self, filter: TreeFilter) -> Self {
        self.filter = Some(filter);
        self
    }

    #[must_use]
    pub fn selected_id(mut self, selected_id: impl Into<String>) -> Self {
        self.selected_id = Some(selected_id.into());
        self
    }

    #[must_use]
    pub fn empty_message(mut self, message: impl Into<String>) -> Self {
        self.empty_message = Some(message.into());
        self
    }

    #[must_use]
    pub fn footer_actions(mut self, actions: impl IntoIterator<Item = FooterAction>) -> Self {
        self.footer = FooterActions::new(actions);
        self
    }

    /// The Tree widget, borrowing the filter's editing state (cursor and
    /// selection) that persists between frames.
    #[must_use]
    pub fn widget_with_filter<'a>(
        &'a self,
        state: &'a mut TreeState,
        filter_input: &'a mut InputField,
    ) -> TreeWidget<'a> {
        TreeWidget {
            tree: self,
            state,
            filter_input: Some(filter_input),
            theme: TreeTheme::default(),
            filter_theme: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeTheme {
    pub style: Style,
    pub location: Style,
    pub filter: Style,
    pub item: Style,
    pub directory: Style,
    pub parent: Style,
    pub symlink: Style,
    pub selected: Style,
    /// Pointer hover on an unselected row; distinct from `selected`.
    pub hovered: Style,
    pub empty: Style,
    pub scrollbar_track: Style,
    pub scrollbar_thumb: Style,
    pub left_padding: u16,
}

impl TreeTheme {
    #[must_use]
    pub const fn for_theme(theme: KitTheme) -> Self {
        Self {
            style: Style::new(),
            location: Style::new().fg(theme.text).bold(),
            filter: Style::new().fg(theme.muted),
            item: Style::new().fg(theme.muted),
            directory: Style::new().fg(theme.text),
            parent: Style::new().fg(theme.text),
            symlink: Style::new(),
            selected: theme.selected_row,
            hovered: theme.hovered_row,
            empty: Style::new().fg(theme.subtle),
            scrollbar_track: theme.scrollbar_track,
            scrollbar_thumb: theme.scrollbar_thumb,
            left_padding: SELECTABLE_LEFT_PADDING,
        }
    }

    /// Input styling for the Tree's named filter slot, derived from the same
    /// palette and horizontal rhythm as its rows.
    #[must_use]
    pub const fn input_theme(self) -> InputFieldTheme {
        InputFieldTheme {
            style: self.style,
            text: self.filter,
            focused: self.directory.bold(),
            placeholder: self.empty,
            prompt: self.filter,
            selection: self.selected,
            left_padding: self.left_padding,
        }
    }
}

impl Default for TreeTheme {
    fn default() -> Self {
        Self::for_theme(KitTheme::dark())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeState {
    navigation: RowNavigationState,
    rows_area: Rect,
    footer_area: Rect,
    visible_ids: Vec<String>,
}

impl Default for TreeState {
    fn default() -> Self {
        let mut navigation = RowNavigationState::default();
        navigation.set_boundary_behavior(RowBoundaryBehavior::Clamp);
        navigation.set_navigation(1, 0, ListPageBehavior::Selection);
        Self {
            navigation,
            rows_area: Rect::default(),
            footer_area: Rect::default(),
            visible_ids: Vec::new(),
        }
    }
}

impl TreeState {
    #[must_use]
    pub fn item_id_at(&self, position: ratatui::layout::Position) -> Option<&str> {
        self.navigation
            .item_at(position, self.visible_ids.len())
            .and_then(|index| self.visible_ids.get(index))
            .map(String::as_str)
    }

    #[must_use]
    pub fn footer_action_at<'a>(
        &self,
        tree: &'a Tree,
        position: ratatui::layout::Position,
    ) -> Option<&'a FooterAction> {
        tree.footer.action_at(position, self.footer_area)
    }

    #[must_use]
    pub const fn rows_area(&self) -> Rect {
        self.rows_area
    }

    #[must_use]
    pub const fn pointer(&self) -> TerminalPointerState {
        self.navigation.pointer()
    }

    pub fn track_mouse(&mut self, event: &MouseEvent) -> bool {
        self.navigation.track_mouse(event)
    }
}

pub struct TreeWidget<'a> {
    tree: &'a Tree,
    state: &'a mut TreeState,
    filter_input: Option<&'a mut InputField>,
    theme: TreeTheme,
    filter_theme: Option<InputFieldTheme>,
}

impl TreeWidget<'_> {
    #[must_use]
    pub const fn theme(mut self, theme: TreeTheme) -> Self {
        self.theme = theme;
        self
    }
}

impl Widget for TreeWidget<'_> {
    fn render(mut self, area: Rect, buffer: &mut Buffer) {
        buffer.set_style(area, self.theme.style);
        if area.is_empty() {
            self.state.rows_area = Rect::default();
            self.state.footer_area = Rect::default();
            self.state.visible_ids.clear();
            return;
        }
        let filter_height = u16::from(self.tree.filter.is_some() && area.height > 0);
        if let Some(filter) = &self.tree.filter {
            let row = Rect::new(area.x, area.y, area.width, filter_height);
            if let Some(input) = self.filter_input.as_mut() {
                if input.text() != filter.value {
                    input.set_text(filter.value.clone());
                }
                input.set_placeholder(filter.placeholder.clone());
                input.set_prompt(format!("{}: ", filter.label));
                let mut theme = self
                    .filter_theme
                    .unwrap_or_else(|| self.theme.input_theme());
                if input.focused() {
                    // Focused filter rows take the shared selection background.
                    theme.style = self.theme.style.patch(self.theme.selected);
                }
                input.set_theme(theme);
                input.widget().render(row, buffer);
            } else {
                let value = if filter.value.is_empty() {
                    filter.placeholder.as_str()
                } else {
                    filter.value.as_str()
                };
                Line::styled(
                    format!(
                        "{}{}: {}",
                        " ".repeat(usize::from(self.theme.left_padding)),
                        filter.label,
                        value
                    ),
                    self.theme.filter,
                )
                .render(row, buffer);
            }
        }
        // A visible location title gets its padding row. An empty location
        // occupies no space, so rows begin directly beneath the filter.
        let location_height = if self.tree.location.is_empty() {
            0
        } else {
            area.height.saturating_sub(filter_height).min(2)
        };
        let location_area = Rect::new(
            area.x,
            area.y.saturating_add(filter_height),
            area.width,
            location_height.min(1),
        );
        Line::styled(
            format!(
                "{}{}",
                " ".repeat(usize::from(self.theme.left_padding)),
                self.tree.location
            ),
            self.theme.location,
        )
        .render(location_area, buffer);

        let visible = &self.tree.items;
        self.state.visible_ids = visible.iter().map(|item| item.id.clone()).collect();
        let rows_y = area
            .y
            .saturating_add(filter_height)
            .saturating_add(location_height);
        let footer_height = u16::from(!self.tree.footer.is_empty());
        let rows_height = area
            .height
            .saturating_sub(filter_height + location_height + footer_height);
        let overflow = visible.len() > usize::from(rows_height);
        self.state.rows_area = Rect::new(
            area.x,
            rows_y,
            area.width.saturating_sub(u16::from(overflow)),
            rows_height,
        );
        self.state
            .navigation
            .prepare(self.state.rows_area, visible.len());
        let selected = self
            .tree
            .selected_id
            .as_deref()
            .and_then(|id| visible.iter().position(|item| item.id == id));
        self.state.navigation.select(selected, visible.len());

        self.state.footer_area = if footer_height > 0 {
            let footer_area = Rect::new(
                area.x,
                area.bottom().saturating_sub(footer_height),
                area.width,
                footer_height,
            );
            self.tree
                .footer
                .widget()
                .styles(
                    self.theme.style,
                    self.theme.directory.bold(),
                    self.theme.filter,
                    Style::new().fg(Color::Red),
                    self.theme.empty,
                )
                .pointer(self.state.pointer())
                .interaction_styles(
                    self.theme.hovered,
                    self.theme
                        .selected
                        .add_modifier(ratatui::style::Modifier::BOLD),
                )
                .render(footer_area, buffer);
            footer_area
        } else {
            Rect::default()
        };

        if visible.is_empty() {
            if let Some(message) = &self.tree.empty_message {
                Line::styled(
                    format!(
                        "{}{}",
                        " ".repeat(usize::from(self.theme.left_padding)),
                        message
                    ),
                    self.theme.empty,
                )
                .render(self.state.rows_area, buffer);
            }
            return;
        }

        for (slot, index) in (self.state.navigation.offset()..visible.len())
            .take(usize::from(rows_height))
            .enumerate()
        {
            let item = &visible[index];
            let row = Rect::new(
                self.state.rows_area.x,
                self.state.rows_area.y.saturating_add(slot as u16),
                self.state.rows_area.width,
                1,
            );
            let selected = self.state.navigation.selected() == Some(index);
            let pointer_phase = self.state.navigation.pointer_phase_at(index);
            let highlighted = selected || pointer_phase != TerminalPointerPhase::Idle;
            let mut inactive = match item.kind {
                TreeItemKind::Parent => self.theme.parent,
                TreeItemKind::Directory => self.theme.directory,
                TreeItemKind::File => self.theme.item,
            };
            if item.symlink {
                inactive = inactive.patch(self.theme.symlink);
            }
            let active = inactive.patch(match pointer_phase {
                TerminalPointerPhase::Idle | TerminalPointerPhase::Hovered if selected => {
                    self.theme.selected
                }
                TerminalPointerPhase::Idle => self.theme.selected,
                TerminalPointerPhase::Hovered => self.theme.hovered,
                TerminalPointerPhase::Pressed => self
                    .theme
                    .selected
                    .add_modifier(ratatui::style::Modifier::BOLD),
            });
            let content = SelectableRow::new(highlighted, active)
                .inactive_style(inactive)
                .left_padding(self.theme.left_padding)
                .right_padding(0)
                .paint(row, buffer);
            let label = match item.kind {
                TreeItemKind::Parent => "../".to_owned(),
                TreeItemKind::Directory => format!("{}/", item.label.trim_end_matches('/')),
                TreeItemKind::File => item.label.clone(),
            };
            let label_style = if highlighted { active } else { inactive };
            let mut spans = vec![Span::styled(label.clone(), label_style)];
            if let Some(detail) = &item.detail {
                let remaining = usize::from(content.width)
                    .saturating_sub(UnicodeWidthStr::width(label.as_str()))
                    .saturating_sub(2);
                if remaining > 0 {
                    let detail_style = if highlighted {
                        active.add_modifier(ratatui::style::Modifier::DIM)
                    } else {
                        self.theme.style.patch(self.theme.filter)
                    };
                    let clipped = detail
                        .chars()
                        .scan(0usize, |used, character| {
                            *used +=
                                UnicodeWidthStr::width(character.encode_utf8(&mut [0; 4]) as &str);
                            (*used <= remaining).then_some(character)
                        })
                        .collect::<String>();
                    spans.push(Span::styled(format!("  {clipped}"), detail_style));
                }
            }
            Line::from(spans).render(content, buffer);
        }
        if overflow {
            VerticalScrollbar::new(
                visible.len(),
                usize::from(rows_height),
                self.state.navigation.offset(),
            )
            .track_style(self.theme.scrollbar_track)
            .thumb_style(self.theme.scrollbar_thumb)
            .render(
                Rect::new(area.right().saturating_sub(1), rows_y, 1, rows_height),
                buffer,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;

    use super::*;

    fn row_text(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn tree_renders_filter_location_rows_and_footer_with_hit_testing() {
        let tree = Tree::new(
            "Files",
            "project",
            [
                TreeItem::directory("d", "src"),
                TreeItem::file("f", "main.rs").detail(Some("1 KB".into())),
            ],
        )
        .filter(TreeFilter::new("filter", "Filter", "").placeholder("type to filter"))
        .selected_id("f")
        .footer_actions([FooterAction::new("refresh", "refresh", "refresh").accelerator("r")]);
        let mut state = TreeState::default();
        let mut input = InputField::new("");
        let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    tree.widget_with_filter(&mut state, &mut input),
                    frame.area(),
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert!(row_text(buffer, 0).contains("type to filter"));
        assert_eq!(row_text(buffer, 1), "  project");
        assert_eq!(state.rows_area().y, 3);
        assert_eq!(row_text(buffer, 3), "  src/");
        assert_eq!(row_text(buffer, 4), "  main.rs  1 KB");
        assert_eq!(
            buffer[(29, 4)].bg,
            KitTheme::dark().selected_row.bg.unwrap()
        );
        assert!(row_text(buffer, 7).contains("r refresh"));
        assert_eq!(state.item_id_at(Position::new(5, 3)), Some("d"));
        assert_eq!(state.item_id_at(Position::new(5, 6)), None);
        assert_eq!(
            state
                .footer_action_at(&tree, Position::new(4, 7))
                .map(|action| action.id.as_str()),
            Some("refresh")
        );
    }

    #[test]
    fn empty_trees_show_their_message() {
        let tree = Tree::new("Files", "", []).empty_message("Nothing here");
        let mut state = TreeState::default();
        let mut input = InputField::new("");
        let mut terminal = Terminal::new(TestBackend::new(20, 3)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    tree.widget_with_filter(&mut state, &mut input),
                    frame.area(),
                );
            })
            .unwrap();
        assert_eq!(row_text(terminal.backend().buffer(), 0), "  Nothing here");
    }
}
